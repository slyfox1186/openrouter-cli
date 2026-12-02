//! One explicitly requested, provider-restricted synthetic Chat Completion.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::account::parse_json;
use crate::ask::cost_log_for;
use crate::config::Config;
use crate::costlog::{
    CostLog, GenerationInfo, ResultInfo, generation_record, new_call_id, probe_pending_record,
    result_record,
};
use crate::error::{Error, Exit, Result};
use crate::http::{HealthResponse, Http, http_success};
use crate::models::{Endpoint, ModelInfo};
use crate::request::probe_request;
use crate::signals::interrupt_requested;
use crate::sse::record_usage;
use crate::types::{Privacy, Usage, valid_generation_id};

#[derive(Clone, Copy)]
struct Verdict {
    state: &'static str,
    reason: &'static str,
    exit: Exit,
}

fn verdict(state: &'static str, reason: &'static str, exit: Exit) -> Verdict {
    Verdict {
        state,
        reason,
        exit,
    }
}

fn rejected(code: Option<u16>, error: &Value, provider_matches: bool) -> Verdict {
    let meta = &error["metadata"];
    let named_provider = provider_matches
        && meta["provider_name"]
            .as_str()
            .is_some_and(|s| !s.is_empty());
    let typed = meta["error_type"].as_str();
    if matches!(typed, Some("content_policy_violation" | "refusal")) {
        return verdict("error", "policy_denied", Exit::Api);
    }
    if matches!(
        typed,
        Some("context_length_exceeded" | "max_tokens_exceeded" | "token_limit_exceeded")
    ) {
        return verdict("error", "token_limit", Exit::Api);
    }
    if named_provider && matches!(code, Some(429 | 500..=599)) {
        let reason = match (code, typed) {
            (Some(429), _) => "provider_rate_limited",
            (_, Some("provider_overloaded")) => "provider_overloaded",
            (_, Some("timeout")) => "provider_timeout",
            _ => "provider_error",
        };
        return verdict("error", reason, Exit::Api);
    }
    let reason = match code {
        Some(400 | 422) => "invalid_request",
        Some(401) => "authentication_failed",
        Some(402) => "insufficient_credits",
        Some(403 | 451) => "policy_denied",
        Some(404) => "route_not_found",
        Some(413) => "payload_too_large",
        Some(408 | 504) => "request_timeout",
        Some(429) => "rate_limited",
        Some(503) => "unavailable",
        Some(500..=599) => "gateway_error",
        _ => "api_error",
    };
    verdict("error", reason, Exit::Api)
}

#[derive(Default)]
struct Attribution<'a> {
    provider: Option<&'a str>,
    conflict: bool,
}

impl<'a> Attribution<'a> {
    fn observe(&mut self, value: &Value, endpoint: &'a Endpoint) {
        if value.is_null() {
            return;
        }
        let Some(name) = value.as_str() else {
            self.conflict = true;
            return;
        };
        let base = endpoint.tag.split('/').next().unwrap_or_default();
        if !name.is_empty() && name.eq_ignore_ascii_case(&endpoint.tag) {
            self.provider = Some(&endpoint.tag);
        } else if !name.is_empty() && name.eq_ignore_ascii_case(&endpoint.provider_name) {
            self.provider = Some(&endpoint.provider_name);
        } else if !name.is_empty() && name.eq_ignore_ascii_case(base) {
            self.provider = Some(base);
        } else {
            self.conflict = true;
        }
    }

    fn description(&self) -> &'static str {
        if self.conflict {
            "conflict"
        } else if self.provider.is_some() {
            "provider_reported"
        } else {
            "request_only"
        }
    }
}

fn attribution<'a>(body: &Value, endpoint: &'a Endpoint) -> Attribution<'a> {
    let mut result = Attribution::default();
    result.observe(&body["provider"], endpoint);
    result.observe(
        &completion_error(body)["metadata"]["provider_name"],
        endpoint,
    );
    if let Some(rows) = body
        .pointer("/openrouter_metadata/endpoints/available")
        .and_then(Value::as_array)
    {
        for row in rows.iter().filter(|row| row["selected"] == true) {
            result.observe(&row["provider"], endpoint);
        }
    }
    result
}

fn normalized_tier(tier: &str) -> &str {
    match tier {
        "fast" => "priority",
        other => other,
    }
}

fn served_model<'a>(body: &Value, model: &'a ModelInfo) -> Option<&'a str> {
    let served = body["model"].as_str()?;
    [&model.id, &model.canonical_slug]
        .into_iter()
        .find(|expected| !expected.is_empty() && served == expected.as_str())
        .map(String::as_str)
}

fn completion_error(body: &Value) -> &Value {
    let choice = &body["choices"][0];
    [
        &body["error"],
        &choice["error"],
        &choice["message"]["error"],
    ]
    .into_iter()
    .find(|error| !error.is_null())
    .unwrap_or(&Value::Null)
}

fn embedded_code(error: &Value) -> Option<u16> {
    error["code"].as_u64().and_then(|n| u16::try_from(n).ok())
}

fn classify(
    response: &HealthResponse,
    body: &Value,
    model_matches: bool,
    provider_matches: bool,
) -> Verdict {
    if response
        .error
        .as_ref()
        .is_some_and(|e| e.code == Exit::Interrupted)
        || interrupt_requested()
    {
        return verdict("interrupted", "interrupted", Exit::Interrupted);
    }
    if response.timed_out {
        return verdict("inconclusive", "deadline_expired", Exit::Api);
    }
    let error = completion_error(body);
    if let Some(status) = response.status.filter(|code| !http_success(*code)) {
        return rejected(Some(status), error, provider_matches);
    }
    if response.error.is_some() || response.status.is_none() {
        return verdict("inconclusive", "transport_error", Exit::Api);
    }
    if !body.is_object() {
        return verdict("inconclusive", "invalid_response", Exit::Api);
    }
    let choice = &body["choices"][0];
    if !error.is_null() {
        return rejected(embedded_code(error), error, provider_matches);
    }
    if !body["choices"]
        .as_array()
        .is_some_and(|choices| choices.len() == 1)
        || !choice.is_object()
        || body
            .get("object")
            .is_some_and(|kind| kind != "chat.completion")
        || choice
            .get("index")
            .is_some_and(|index| index.as_u64() != Some(0))
    {
        return verdict("inconclusive", "invalid_response", Exit::Api);
    }
    if choice["finish_reason"] == "error" {
        return rejected(None, error, provider_matches);
    }
    if choice["finish_reason"] == "content_filter" || !choice["message"]["refusal"].is_null() {
        return verdict("error", "policy_denied", Exit::Api);
    }
    if response.cache_status.as_deref() == Some("HIT") {
        return verdict("inconclusive", "cached_response", Exit::Api);
    }
    if response
        .cache_status
        .as_deref()
        .is_some_and(|s| s != "MISS")
    {
        return verdict("inconclusive", "unknown_cache_status", Exit::Api);
    }
    if !model_matches {
        return verdict("inconclusive", "model_unconfirmed", Exit::Api);
    }
    if !provider_matches {
        return verdict("inconclusive", "provider_mismatch", Exit::Api);
    }
    match choice["finish_reason"].as_str() {
        Some("stop") => {}
        Some("length" | "tool_calls") => {
            return verdict("inconclusive", "incomplete_completion", Exit::Incomplete);
        }
        _ => return verdict("inconclusive", "invalid_response", Exit::Api),
    }
    let message = &choice["message"];
    if message["role"] != "assistant" || !message.is_object() {
        return verdict("inconclusive", "invalid_response", Exit::Api);
    }
    if message["content"]
        .as_str()
        .is_none_or(|s| s.trim().is_empty())
        || !message["function_call"].is_null()
        || (!message["tool_calls"].is_null()
            && !message["tool_calls"].as_array().is_some_and(Vec::is_empty))
    {
        return verdict("inconclusive", "missing_assistant_answer", Exit::Incomplete);
    }
    verdict("responsive", "assistant_completion", Exit::Ok)
}

fn save_result(log: &CostLog, info: &ResultInfo, generation_id: Option<&str>) -> Result<()> {
    // An interrupt must still leave a recoverable charge. Bound cleanup even if a lock is held.
    let deadline = Some(Instant::now() + Duration::from_secs(2));
    let generation = generation_id.map_or(Ok(()), |id| {
        log.append(
            &generation_record(&GenerationInfo {
                call_id: &info.call_id,
                generation_id: id,
            }),
            deadline,
        )
    });
    let result = log.append(&result_record(info), deadline);
    generation.and(result).map_err(|_| {
        Error::new(
            Exit::Persist,
            "could not save provider probe accounting after dispatch; do not retry automatically",
        )
    })
}

pub fn probe(
    config: &Config,
    http: &Http<'_>,
    model: &ModelInfo,
    endpoint: &Endpoint,
    privacy: Privacy,
    timeout: u64,
) -> Result<(Value, i32)> {
    let request = probe_request(model, endpoint, privacy)?.to_string();
    let log = cost_log_for(config);
    let call_id = new_call_id();
    log.try_append(&probe_pending_record(
        &call_id,
        &model.id,
        &endpoint.tag,
        privacy.as_str(),
    ))
    .map_err(|error| {
        if error.code == Exit::Refused {
            Error::new(Exit::Config, "cost log is busy; probe was not sent")
        } else {
            error
        }
    })?;
    let start = Instant::now();
    let seconds = timeout
        .min(u64::from(config.total_timeout_seconds))
        .min(u64::from(config.idle_timeout_seconds));
    let deadline = start + Duration::from_secs(seconds);
    let response = match http.health_post(request, deadline) {
        Ok(response) => response,
        Err(error) => {
            let info = ResultInfo {
                call_id,
                outcome: if error.code == Exit::Interrupted {
                    "interrupted"
                } else {
                    "error"
                }
                .into(),
                error_type: Some("not_sent".into()),
                usage: Usage {
                    cost: Some(0.0),
                    ..Usage::default()
                },
                ..ResultInfo::default()
            };
            log.append(
                &result_record(&info),
                Some(Instant::now() + Duration::from_secs(2)),
            )?;
            return Err(error);
        }
    };
    let latency_ms = i64::try_from(start.elapsed().as_millis()).unwrap_or(i64::MAX);
    let body = parse_json(&response.body).unwrap_or(Value::Null);
    let served = served_model(&body, model);
    let route = attribution(&body, endpoint);
    let mut decision = classify(&response, &body, served.is_some(), !route.conflict);
    if decision.exit == Exit::Ok
        && let (Some(expected), Some(actual)) = (
            endpoint.service_tier.as_deref(),
            body["service_tier"].as_str(),
        )
        && normalized_tier(expected) != normalized_tier(actual)
    {
        decision = verdict("inconclusive", "service_tier_mismatch", Exit::Api);
    }
    let mut usage = Usage::default();
    record_usage(&body["usage"], &mut usage);
    let generation_id = response
        .generation_id
        .as_deref()
        .or_else(|| body["id"].as_str().filter(|id| valid_generation_id(id)));
    let finish_reason = body
        .pointer("/choices/0/finish_reason")
        .and_then(Value::as_str)
        .filter(|reason| {
            matches!(
                *reason,
                "stop" | "length" | "content_filter" | "tool_calls" | "error"
            )
        });
    let outcome = match decision.exit {
        Exit::Ok => "complete",
        Exit::Interrupted => "interrupted",
        Exit::Incomplete => "incomplete",
        _ => "error",
    };
    let info = ResultInfo {
        call_id,
        outcome: outcome.into(),
        served_model: served.map(str::to_owned),
        provider: route
            .provider
            .filter(|_| !route.conflict)
            .map(str::to_owned),
        service_tier: body["service_tier"].as_str().map(str::to_owned),
        usage,
        finish_reason: finish_reason.map(str::to_owned),
        error_type: (decision.exit != Exit::Ok).then(|| decision.reason.into()),
        latency_ms,
    };
    let accounting = save_result(&log, &info, generation_id);
    let mut report = json!({
        "evidence": "active_probe", "state": decision.state, "reason": decision.reason,
        "call_id": info.call_id, "duration_ms": latency_ms, "http_status": response.status,
        "retry_after_seconds": response.retry_after, "requested_provider": endpoint.tag,
        "reported_provider": info.provider, "attribution": route.description(), "served_model": served,
        "cache_status": response.cache_status, "generation_id": generation_id, "cost": usage.cost,
        "finish_reason": finish_reason, "usage": {
            "prompt_tokens": usage.prompt_tokens, "completion_tokens": usage.completion_tokens,
            "cached_tokens": usage.cached_tokens, "cache_write_tokens": usage.cache_write_tokens,
            "reasoning_tokens": usage.reasoning_tokens
        }
    });
    if let Err(error) = accounting {
        crate::term::diagnostic(&format!("openrouter-cli: {error}"));
        report["accounting"] = "persistence_failed".into();
        return Ok((report, error.code.code()));
    }
    Ok((report, decision.exit.code()))
}

#[cfg(test)]
mod tests;
