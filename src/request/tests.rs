use serde_json::{Value, json};

use super::*;
use crate::error::{Error, Exit};
use crate::models::{EffortSupport, ModelInfo};
use crate::types::{Message, Privacy, Usage};

const BUDGET: i64 = 64_000;
const SMALL_MODEL_LIMIT: i64 = 32_000;
const LARGE_MODEL_LIMIT: i64 = 128_000;

fn plain_model() -> ModelInfo {
    ModelInfo {
        id: "openai/plain-model".to_owned(),
        ..ModelInfo::default()
    }
}

fn reasoning_model(support: EffortSupport) -> ModelInfo {
    ModelInfo {
        id: "google/reasoning-model".to_owned(),
        has_reasoning: true,
        effort_support: support,
        ..ModelInfo::default()
    }
}

fn input_for<'a>(model: &'a ModelInfo, effort: &str) -> RequestInput<'a> {
    RequestInput {
        model: Some(model),
        messages: vec![
            Message {
                role: "system".to_owned(),
                content: "system text".to_owned(),
            },
            Message {
                role: "user".to_owned(),
                content: "user text".to_owned(),
            },
        ],
        effort: effort.to_owned(),
        max_output_tokens: BUDGET,
        ..RequestInput::default()
    }
}

fn build_ok(input: &RequestInput<'_>) -> BuiltRequest {
    build_request(input).expect("the request builds")
}

fn build_error(input: &RequestInput<'_>) -> Error {
    build_request(input).expect_err("the request is refused")
}

fn reasoning_with(effort: &str) -> Value {
    json!({"effort": effort, "exclude": false})
}

#[test]
fn core_fields() {
    let model = plain_model();
    let built = build_ok(&input_for(&model, "high"));
    assert_eq!(built.body["model"], json!(model.id));
    assert_eq!(built.body["stream"], json!(true));
    assert_eq!(
        built.body["messages"],
        json!([
            {"role": "system", "content": "system text"},
            {"role": "user", "content": "user text"},
        ])
    );
}

#[test]
fn model_without_reasoning_gets_no_reasoning_object() {
    let model = plain_model();
    let built = build_ok(&input_for(&model, "high"));
    assert!(built.body.get("reasoning").is_none());
    assert_eq!(built.effort_sent, None);
}

#[test]
fn effort_support_none_sends_exclude_only() {
    let model = reasoning_model(EffortSupport::None);
    let built = build_ok(&input_for(&model, "high"));
    assert_eq!(built.body["reasoning"], json!({"exclude": false}));
    assert_eq!(built.effort_sent, None);
}

#[test]
fn effort_support_any_sends_the_requested_effort() {
    let model = reasoning_model(EffortSupport::Any);
    let built = build_ok(&input_for(&model, "xhigh"));
    assert_eq!(built.body["reasoning"], reasoning_with("xhigh"));
    assert_eq!(built.effort_sent.as_deref(), Some("xhigh"));
}

#[test]
fn listed_effort_that_the_model_supports() {
    let mut model = reasoning_model(EffortSupport::Listed);
    model.supported_efforts = vec!["low".to_owned(), "high".to_owned()];
    let built = build_ok(&input_for(&model, "high"));
    assert_eq!(built.body["reasoning"], reasoning_with("high"));
    assert_eq!(built.effort_sent.as_deref(), Some("high"));
}

#[test]
fn listed_effort_that_the_model_lacks_is_left_for_openrouter_to_map() {
    let mut model = reasoning_model(EffortSupport::Listed);
    model.supported_efforts = vec!["low".to_owned(), "high".to_owned()];
    let built = build_ok(&input_for(&model, "max"));
    assert_eq!(built.body["reasoning"], reasoning_with("max"));
    assert_eq!(built.effort_sent.as_deref(), Some("max"));
}

#[test]
fn none_is_sent_when_reasoning_is_optional() {
    let mut model = reasoning_model(EffortSupport::Listed);
    model.supported_efforts = vec!["none".to_owned(), "low".to_owned(), "high".to_owned()];
    let built = build_ok(&input_for(&model, "none"));
    assert_eq!(built.body["reasoning"], reasoning_with("none"));
}

#[test]
fn none_on_a_model_whose_reasoning_is_mandatory_is_a_usage_error() {
    let mut model = reasoning_model(EffortSupport::Listed);
    model.supported_efforts = vec!["low".to_owned(), "high".to_owned()];
    model.reasoning_mandatory = true;
    let error = build_error(&input_for(&model, "none"));
    assert_eq!(error.code, Exit::Usage);
    assert!(error.message.contains(&model.id));

    model.effort_support = EffortSupport::Any;
    assert_eq!(build_error(&input_for(&model, "none")).code, Exit::Usage);

    let built = build_ok(&input_for(&model, "low"));
    assert_eq!(built.effort_sent.as_deref(), Some("low"));
}

#[test]
fn unknown_effort_name_is_a_usage_error() {
    let model = reasoning_model(EffortSupport::Any);
    let error = build_error(&input_for(&model, "extreme"));
    assert_eq!(error.code, Exit::Usage);
    assert_eq!(
        error.message,
        "unknown effort \"extreme\"; use one of: max, xhigh, high, medium, low, minimal, none"
    );

    let no_reasoning = plain_model();
    assert_eq!(build_error(&input_for(&no_reasoning, "")).code, Exit::Usage);
}

#[test]
fn every_documented_effort_name_is_accepted() {
    let model = reasoning_model(EffortSupport::Any);
    for effort in ["max", "xhigh", "high", "medium", "low", "minimal", "none"] {
        assert!(
            build_request(&input_for(&model, effort)).is_ok(),
            "{effort}"
        );
    }
}

#[test]
fn output_budget_is_clamped_to_the_model_limit() {
    let mut model = plain_model();

    let unlimited = build_ok(&input_for(&model, "high"));
    assert_eq!(unlimited.max_tokens, BUDGET);
    assert_eq!(unlimited.body["max_tokens"], json!(BUDGET));

    model.max_completion_tokens = Some(SMALL_MODEL_LIMIT);
    let clamped = build_ok(&input_for(&model, "high"));
    assert_eq!(clamped.max_tokens, SMALL_MODEL_LIMIT);
    assert_eq!(clamped.body["max_tokens"], json!(SMALL_MODEL_LIMIT));

    model.max_completion_tokens = Some(LARGE_MODEL_LIMIT);
    assert_eq!(build_ok(&input_for(&model, "high")).max_tokens, BUDGET);
}

#[test]
fn output_budget_below_one_is_a_usage_error() {
    let mut model = plain_model();
    let mut input = input_for(&model, "high");
    input.max_output_tokens = 0;
    assert_eq!(build_error(&input).code, Exit::Usage);

    model.max_completion_tokens = Some(0);
    let error = build_error(&input_for(&model, "high"));
    assert_eq!(error.code, Exit::Usage);
    assert_eq!(
        error.message,
        "output token budget for openai/plain-model is 0; it must be at least 1"
    );
}

#[test]
fn missing_model_is_a_usage_error() {
    let model = plain_model();
    let mut input = input_for(&model, "high");
    input.model = None;
    assert_eq!(build_error(&input).code, Exit::Usage);
}

#[test]
fn no_sampling_or_max_completion_tokens_fields() {
    let model = reasoning_model(EffortSupport::Any);
    let mut input = input_for(&model, "high");
    input.session_id = Some("session-1".to_owned());
    let built = build_ok(&input);
    for field in ["temperature", "top_p", "top_k", "max_completion_tokens"] {
        assert!(built.body.get(field).is_none(), "{field}");
    }
}

#[test]
fn privacy_levels() {
    let model = plain_model();
    let mut input = input_for(&model, "high");

    input.privacy = Privacy::Zdr;
    assert_eq!(
        build_ok(&input).body["provider"],
        json!({"data_collection": "deny", "require_parameters": true, "zdr": true})
    );

    input.privacy = Privacy::NoTraining;
    assert_eq!(
        build_ok(&input).body["provider"],
        json!({"data_collection": "deny", "require_parameters": true})
    );
}

#[test]
fn provider_restriction() {
    let model = plain_model();
    let mut input = input_for(&model, "high");

    assert!(build_ok(&input).body["provider"].get("only").is_none());

    input.providers = vec!["google-vertex".to_owned(), "anthropic".to_owned()];
    let two = build_ok(&input);
    assert_eq!(
        two.body["provider"]["only"],
        json!(["google-vertex", "anthropic"])
    );
    assert_eq!(two.body["provider"]["data_collection"], json!("deny"));
    assert_eq!(two.body["provider"]["require_parameters"], json!(true));
    assert_eq!(two.body["provider"]["zdr"], json!(true));

    input.providers = vec![
        "anthropic".to_owned(),
        "google-vertex".to_owned(),
        "anthropic".to_owned(),
    ];
    assert_eq!(
        build_ok(&input).body["provider"]["only"],
        json!(["anthropic", "google-vertex"])
    );
}

#[test]
fn web_and_context_compression_plugins_are_disabled() {
    let model = plain_model();
    let built = build_ok(&input_for(&model, "high"));
    assert_eq!(
        built.body["plugins"],
        json!([
            {"id": "web", "enabled": false},
            {"id": "context-compression", "enabled": false},
        ])
    );
}

#[test]
fn session_id_appears_only_for_sessions_and_no_model_gets_vendor_fields() {
    for model_id in ["anthropic/claude-model", "test/plain-model"] {
        let model = ModelInfo {
            id: model_id.to_owned(),
            ..ModelInfo::default()
        };

        let one_shot = build_ok(&input_for(&model, "high"));
        assert!(one_shot.body.get("session_id").is_none());
        assert!(one_shot.body.get("cache_control").is_none());

        let mut input = input_for(&model, "high");
        input.session_id = Some("review-42".to_owned());
        let session = build_ok(&input);
        assert_eq!(session.body["session_id"], json!("review-42"));
        assert!(session.body.get("cache_control").is_none());
    }
}

#[test]
fn the_body_serializes_compactly_with_sorted_keys() {
    let model = reasoning_model(EffortSupport::Any);
    let mut input = input_for(&model, "low");
    input.hide_reasoning = true;
    input.messages = vec![Message {
        role: "user".to_owned(),
        content: "a\u{1}\"b\u{fffd}".to_owned(),
    }];
    input.session_id = Some("s".to_owned());
    let text = serde_json::to_string(&build_ok(&input).body).expect("serializes");
    assert_eq!(
        text,
        "{\"max_tokens\":64000,\"messages\":[{\"content\":\"a\\u0001\\\"b\u{fffd}\",\"role\":\
         \"user\"}],\"model\":\"google/reasoning-model\",\"plugins\":[{\"enabled\":false,\"id\":\
         \"web\"},{\"enabled\":false,\"id\":\"context-compression\"}],\"provider\":{\
         \"data_collection\":\"deny\",\"require_parameters\":true,\"zdr\":true},\"reasoning\":{\
         \"effort\":\"low\",\"exclude\":true},\"session_id\":\"s\",\"stream\":true}"
    );
}

#[test]
fn review_prompt_states_the_verdicts_and_uses_no_dashes() {
    let prompt = system_prompt(Role::Review);
    for verdict in ["`APPROVE`", "`APPROVE WITH CHANGES`", "`RETHINK`"] {
        assert!(prompt.contains(verdict), "{verdict}");
    }
    assert!(prompt.contains("`path:line`"));
    assert!(!prompt.contains('\u{2014}'));
    assert!(!prompt.contains('\u{2013}'));
    assert!(prompt.starts_with("You are a peer reviewer. A coding agent working for a software\n"));
    assert!(prompt.ends_with("parentheses or separate sentences instead.\n"));
    assert!(system_prompt(Role::Plain).is_empty());
}

#[test]
fn user_message_appends_packed_files_after_a_blank_line() {
    assert_eq!(user_message("check this", ""), "check this");
    assert_eq!(
        user_message("check this", "## a.cpp\n```\n1 | x\n```\n"),
        "check this\n\n## a.cpp\n```\n1 | x\n```\n"
    );
}

const INCIDENT_BUDGET: i64 = 24_000;
const INCIDENT_REASONING: i64 = 17_465;
const BELOW_BUDGET_COMPLETION: i64 = 9_000;
const BELOW_BUDGET_REASONING: i64 = 8_465;
const REPORTED_COMPLETION: i64 = 14_998;
const REPORTED_REASONING: i64 = 15_806;
const LOWEST: i64 = i64::MIN;
const HIGHEST: i64 = i64::MAX;

fn usage_of(completion: Option<i64>, reasoning: Option<i64>) -> Usage {
    Usage {
        completion_tokens: completion,
        reasoning_tokens: reasoning,
        ..Usage::default()
    }
}

fn stop_reason(sent: i64, completion: Option<i64>, reasoning: Option<i64>) -> String {
    length_stop_reason(sent, None, &usage_of(completion, reasoning))
}

fn stop_reason_with_limit(
    sent: i64,
    model_limit: i64,
    completion: Option<i64>,
    reasoning: Option<i64>,
) -> String {
    length_stop_reason(sent, Some(model_limit), &usage_of(completion, reasoning))
}

#[test]
fn length_stop_the_whole_sent_budget_used_reports_reasoning_and_answer_tokens() {
    assert_eq!(
        stop_reason(
            INCIDENT_BUDGET,
            Some(INCIDENT_BUDGET),
            Some(INCIDENT_REASONING)
        ),
        "the answer used the whole 24000 token output budget after 17465 reasoning tokens, \
         with 6535 answer tokens; retry with a higher --max-output-tokens or a lower --effort"
    );
    assert_eq!(
        stop_reason(
            INCIDENT_BUDGET,
            Some(INCIDENT_BUDGET + 2),
            Some(INCIDENT_REASONING)
        ),
        "the answer used the whole 24000 token output budget after 17465 reasoning tokens, \
         with 6537 answer tokens; retry with a higher --max-output-tokens or a lower --effort"
    );
    assert_eq!(
        stop_reason(
            INCIDENT_BUDGET,
            Some(INCIDENT_BUDGET),
            Some(INCIDENT_BUDGET)
        ),
        "the answer used the whole 24000 token output budget after 24000 reasoning tokens, \
         with 0 answer tokens; retry with a higher --max-output-tokens or a lower --effort"
    );
    assert_eq!(
        stop_reason(INCIDENT_BUDGET, Some(INCIDENT_BUDGET), None),
        "the answer used the whole 24000 token output budget; retry with a higher \
         --max-output-tokens or a lower --effort"
    );
}

#[test]
fn length_stop_below_the_sent_budget_says_a_higher_budget_will_not_help() {
    assert_eq!(
        stop_reason(
            BUDGET,
            Some(BELOW_BUDGET_COMPLETION),
            Some(BELOW_BUDGET_REASONING)
        ),
        "the answer stopped at 9000 output tokens, below the 64000 token budget, at a provider \
         or context limit after 8465 reasoning tokens, with 535 answer tokens; a higher \
         --max-output-tokens will not help; retry with a lower --effort or less input"
    );
    assert_eq!(
        stop_reason(BUDGET, Some(REPORTED_COMPLETION), Some(REPORTED_REASONING)),
        "the answer stopped at 14998 output tokens, below the 64000 token budget, at a \
         provider or context limit after 15806 reasoning tokens; a higher --max-output-tokens \
         will not help; retry with a lower --effort or less input"
    );
}

#[test]
fn length_stop_unknown_completion_gives_the_general_advice() {
    assert_eq!(
        stop_reason(INCIDENT_BUDGET, None, None),
        "the answer stopped at an output limit (budget 24000 tokens); retry with a lower \
         --effort or a higher --max-output-tokens"
    );
    assert_eq!(
        stop_reason(INCIDENT_BUDGET, None, Some(INCIDENT_REASONING)),
        "the answer stopped at an output limit (budget 24000 tokens) after 17465 reasoning \
         tokens; retry with a lower --effort or a higher --max-output-tokens"
    );
    assert_eq!(
        stop_reason(INCIDENT_BUDGET, Some(LOWEST), Some(INCIDENT_REASONING)),
        "the answer stopped at an output limit (budget 24000 tokens) after 17465 reasoning \
         tokens; retry with a lower --effort or a higher --max-output-tokens"
    );
}

#[test]
fn length_stop_negative_and_extreme_counts_never_reach_the_subtraction() {
    assert_eq!(
        stop_reason(INCIDENT_BUDGET, Some(INCIDENT_BUDGET), Some(-1)),
        "the answer used the whole 24000 token output budget; retry with a higher \
         --max-output-tokens or a lower --effort"
    );
    assert_eq!(
        stop_reason(INCIDENT_BUDGET, Some(INCIDENT_BUDGET), Some(LOWEST)),
        "the answer used the whole 24000 token output budget; retry with a higher \
         --max-output-tokens or a lower --effort"
    );
    assert_eq!(
        stop_reason(INCIDENT_BUDGET, Some(HIGHEST), Some(0)),
        format!(
            "the answer used the whole 24000 token output budget after 0 reasoning tokens, \
             with {HIGHEST} answer tokens; retry with a higher --max-output-tokens or a lower \
             --effort"
        )
    );
}

#[test]
fn length_stop_a_budget_at_the_models_listed_maximum_is_not_advised_to_grow() {
    assert_eq!(
        stop_reason_with_limit(
            INCIDENT_BUDGET,
            INCIDENT_BUDGET,
            Some(INCIDENT_BUDGET),
            Some(INCIDENT_REASONING)
        ),
        "the answer used the whole 24000 token output budget (the model's listed maximum) \
         after 17465 reasoning tokens, with 6535 answer tokens; retry with a lower --effort or \
         less input"
    );
    assert_eq!(
        stop_reason_with_limit(INCIDENT_BUDGET, INCIDENT_BUDGET, None, None),
        "the answer stopped at an output limit (budget 24000 tokens, the model's listed \
         maximum); retry with a lower --effort or less input"
    );
    assert_eq!(
        stop_reason_with_limit(
            INCIDENT_BUDGET,
            BUDGET,
            Some(INCIDENT_BUDGET),
            Some(INCIDENT_REASONING)
        ),
        stop_reason(
            INCIDENT_BUDGET,
            Some(INCIDENT_BUDGET),
            Some(INCIDENT_REASONING)
        )
    );
    assert_eq!(
        stop_reason_with_limit(INCIDENT_BUDGET, BUDGET, None, None),
        stop_reason(INCIDENT_BUDGET, None, None)
    );
    assert_eq!(
        stop_reason_with_limit(
            BUDGET,
            BUDGET,
            Some(BELOW_BUDGET_COMPLETION),
            Some(BELOW_BUDGET_REASONING)
        ),
        stop_reason(
            BUDGET,
            Some(BELOW_BUDGET_COMPLETION),
            Some(BELOW_BUDGET_REASONING)
        )
    );
}
