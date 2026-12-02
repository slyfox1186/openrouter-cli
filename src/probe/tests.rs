use super::*;
use crate::costlog::{SpendQuery, fold_log, parse_generation, resolved_record};
use crate::signals::set_interrupt_for_test;

fn endpoint() -> Endpoint {
    Endpoint {
        tag: "mock/fp8".into(),
        provider_name: "Mock Cloud".into(),
        ..Default::default()
    }
}

fn answer() -> Value {
    json!({
        "model": "test/model", "provider": "Mock Cloud",
        "choices": [{"message": {"role": "assistant", "content": "OK"}, "finish_reason": "stop"}]
    })
}

fn exchange() -> HealthResponse {
    HealthResponse {
        status: Some(200),
        ..Default::default()
    }
}

#[test]
fn successful_probe_requires_a_complete_uncached_assistant_answer() {
    let response = exchange();
    assert_eq!(
        classify(&response, &answer(), true, true).state,
        "responsive"
    );
    for (pointer, value) in [
        ("/choices/0/message/content", json!(" \n")),
        ("/choices/0/finish_reason", json!("length")),
        ("/choices/0/message/content", Value::Null),
    ] {
        let mut body = answer();
        *body.pointer_mut(pointer).unwrap() = value;
        assert_eq!(
            classify(&response, &body, true, true).exit,
            Exit::Incomplete
        );
    }
    let mut wrong_role = answer();
    wrong_role["choices"][0]["message"]["role"] = json!("user");
    assert_eq!(classify(&response, &wrong_role, true, true).exit, Exit::Api);
    for cache in ["HIT", "UNKNOWN"] {
        let response = HealthResponse {
            cache_status: Some(cache.into()),
            ..exchange()
        };
        assert_eq!(
            classify(&response, &answer(), true, true).state,
            "inconclusive"
        );
    }
    let mut body = answer();
    body["usage"] = json!({"prompt_tokens_details":{"cached_tokens": 8}});
    assert_eq!(classify(&response, &body, true, true).exit, Exit::Ok);
    assert_eq!(
        classify(&response, &body, false, true).reason,
        "model_unconfirmed"
    );
    assert_eq!(
        classify(&response, &body, true, false).reason,
        "provider_mismatch"
    );
}

#[test]
fn errors_are_classified_without_repeating_remote_messages() {
    for (code, expected) in [
        (401, "authentication_failed"),
        (402, "insufficient_credits"),
        (403, "policy_denied"),
        (413, "payload_too_large"),
        (429, "rate_limited"),
        (502, "gateway_error"),
        (503, "unavailable"),
        (504, "request_timeout"),
    ] {
        let response = HealthResponse {
            status: Some(code),
            ..exchange()
        };
        assert_eq!(
            classify(&response, &Value::Null, false, false).reason,
            expected
        );
        let mut body = answer();
        body["choices"][0]["error"] = json!({"code": code, "message": "sensitive remote message"});
        assert_eq!(classify(&exchange(), &body, true, true).reason, expected);
    }
    let body = json!({"error":{"code":429,"metadata":{"provider_name":"Mock Cloud"}}});
    let scope = endpoint();
    assert_eq!(
        attribution(&body, &scope).description(),
        "provider_reported"
    );
    assert_eq!(
        classify(&exchange(), &body, false, true).reason,
        "provider_rate_limited"
    );
    let body = json!({"model":"test/model","choices":[]});
    assert_eq!(
        classify(&exchange(), &body, true, true).reason,
        "invalid_response"
    );
    let mut body = answer();
    body["choices"][0]["finish_reason"] = json!("content_filter");
    assert_eq!(
        classify(&exchange(), &body, true, true).reason,
        "policy_denied"
    );
    let response = HealthResponse {
        timed_out: true,
        ..exchange()
    };
    assert_eq!(
        classify(&response, &answer(), true, true).reason,
        "deadline_expired"
    );
}

#[test]
fn reported_provider_does_not_independently_identify_a_variant() {
    let scope = endpoint();
    assert_eq!(
        attribution(&Value::Null, &scope).description(),
        "request_only"
    );
    let mut body = answer();
    assert_eq!(
        attribution(&body, &scope).description(),
        "provider_reported"
    );
    body["openrouter_metadata"] =
        json!({"endpoints":{"available":[{"selected":true,"provider":"mock/fp8"}]}});
    assert_eq!(
        attribution(&body, &scope).description(),
        "provider_reported"
    );
    body["provider"] = json!("another provider");
    assert_eq!(attribution(&body, &scope).description(), "conflict");
    body["provider"] = json!("mock");
    body["openrouter_metadata"]["endpoints"]["available"][0]["provider"] = json!("mock/fp4");
    assert_eq!(attribution(&body, &scope).description(), "conflict");
}

#[test]
fn pinned_synthetic_request_bounds_tokens_and_inherits_privacy_and_plugins() {
    let model = ModelInfo {
        id: "test/model".into(),
        ..Default::default()
    };
    for (privacy, endpoint_max, expected) in
        [(Privacy::Zdr, None, 64), (Privacy::NoTraining, Some(9), 9)]
    {
        let endpoint = Endpoint {
            max_completion_tokens: endpoint_max,
            ..endpoint()
        };
        let body = probe_request(&model, &endpoint, privacy).unwrap();
        assert_eq!(body["model"], model.id);
        assert_eq!(body["provider"]["only"], json!(["mock/fp8"]));
        assert_eq!(body["provider"]["allow_fallbacks"], false);
        assert_eq!(body["provider"]["data_collection"], "deny");
        assert_eq!(
            body["provider"]["zdr"].as_bool(),
            (privacy == Privacy::Zdr).then_some(true)
        );
        assert_eq!(body["stream"], false);
        assert_eq!(body["max_tokens"], expected);
        assert_eq!(body["messages"].as_array().unwrap().len(), 1);
        assert_eq!(body["plugins"].as_array().unwrap().len(), 2);
        assert!(
            body["plugins"]
                .as_array()
                .unwrap()
                .iter()
                .all(|p| p["enabled"] == false)
        );
        assert!(body.get("session_id").is_none());
    }
}

#[test]
fn interrupted_probe_keeps_its_generation_for_spend_resolution() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config {
        cost_log: dir.path().join("private/costs.jsonl"),
        ..Default::default()
    };
    let log = cost_log_for(&cfg);
    let pending = probe_pending_record("c1", "test/model", "mock/fp8", "zdr");
    assert_eq!(pending["purpose"], "health_probe");
    assert!(pending.get("answer_path").is_none());
    log.try_append(&pending).unwrap();
    set_interrupt_for_test(true);
    let decision = classify(&exchange(), &answer(), true, true);
    let result = ResultInfo {
        call_id: "c1".into(),
        outcome: decision.state.into(),
        ..Default::default()
    };
    let saved = save_result(&log, &result, Some("gen-test-1"));
    set_interrupt_for_test(false);
    assert_eq!(decision.exit, Exit::Interrupted);
    saved.unwrap();
    let snapshot = log.read_snapshot().unwrap();
    let report = fold_log(&SpendQuery {
        contents: &snapshot,
        since_iso: "",
    });
    assert!(report.corrupt_lines.is_empty());
    assert_eq!(report.unresolved[0].cost, None);
    assert_eq!(
        report.unresolved[0].generation_id.as_deref(),
        Some("gen-test-1")
    );
    let resolved = parse_generation(br#"{"data":{"total_cost":0.005}}"#).unwrap();
    log.try_append(&resolved_record("c1", &resolved)).unwrap();
    let snapshot = log.read_snapshot().unwrap();
    let report = fold_log(&SpendQuery {
        contents: &snapshot,
        since_iso: "",
    });
    assert!(report.unresolved.is_empty());
    assert_eq!(report.calls.len(), 1);
    assert_eq!(report.known_total, 0.005);
}

#[test]
fn failure_to_save_after_dispatch_is_exit_nine() {
    let dir = tempfile::tempdir().unwrap();
    let log = CostLog::new(dir.path().to_owned(), dir.path().join("lock"));
    let error = save_result(&log, &ResultInfo::default(), Some("gen-test")).unwrap_err();
    assert_eq!(error.code, Exit::Persist);
}
