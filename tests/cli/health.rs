use serde_json::{Value, json};

use crate::harness::{ALPHA, Sandbox, bearer, inference_key};
use crate::mock::{MockServer, Reply};

const ROUTES: &str = "/models/test/alpha-1/endpoints";

fn reply(server: &MockServer, path: &str, status: u16, body: Value) {
    server.set_route(path, move |_| Reply {
        status,
        body: body.to_string(),
    });
}

fn routes(server: &MockServer, uptime: f64) {
    reply(
        server,
        ROUTES,
        200,
        json!({"data":{"endpoints":[
            {"tag":"vendor/us","provider_name":"Vendor","status":0,"uptime_last_5m":uptime},
            {"tag":"vendor/eu","provider_name":"Vendor","status":0,"uptime_last_5m":0}
        ]}}),
    );
    reply(
        server,
        "/endpoints/zdr",
        200,
        json!({"data":[
            {"model_id":ALPHA,"tag":"vendor/us","safety_retention":false},
            {"model_id":ALPHA,"tag":"vendor/eu","safety_retention":false}
        ]}),
    );
}

#[test]
fn passive_listing_and_invalid_options_never_send_a_completion() {
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    routes(&server, 99.5);
    let listing = sandbox.run(["models", "health", ALPHA, "-p", "vendor", "--json"]);
    assert_eq!(listing.code, 0, "{}", listing.err);
    let doc: Value = serde_json::from_str(&listing.out).unwrap();
    assert_eq!(doc["model"], ALPHA);
    assert_eq!(doc["endpoints"].as_array().unwrap().len(), 2);
    assert!(server.requests().iter().all(|r| r.authorization.is_empty()));
    for args in [
        vec!["health", ALPHA, "--probe"],
        vec![
            "health",
            ALPHA,
            "--probe",
            "-p",
            "vendor/us",
            "-p",
            "vendor/eu",
        ],
        vec![
            "health",
            ALPHA,
            "-p",
            "vendor/us",
            "--probe",
            "--timeout",
            "121",
        ],
        vec!["health", ALPHA, "--timeout", "1"],
        vec!["--preflight-strict", "q"],
        vec!["-g", "test", "--preflight", "q"],
        vec!["--preflight", "health", ALPHA],
    ] {
        assert_eq!(sandbox.run(args).code, 2);
    }
    sandbox.store_api_key();
    assert_ne!(
        sandbox
            .run(["health", ALPHA, "-p", "vendor", "--probe"])
            .code,
        0
    );
    assert_eq!(server.post_count(), 0);
}

#[test]
fn preflight_preserves_privacy_and_blocks_before_question_artifacts() {
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    routes(&server, 0.0);
    let args = ["-m", ALPHA, "-p", "vendor", "--preflight", "question"];
    assert_eq!(sandbox.run(args).code, 5);
    assert_eq!(server.post_count(), 0);
    assert!(sandbox.answer_files().is_empty());
    assert!(sandbox.records().is_empty());

    routes(&server, 99.5);
    let strict = sandbox.run([
        "-m",
        ALPHA,
        "-p",
        "vendor/eu",
        "-p",
        "vendor/us",
        "--preflight",
        "--preflight-strict",
        "question",
    ]);
    assert_eq!(strict.code, 0, "{}", strict.err);
    let body = server.last_post();
    assert_eq!(body["provider"]["only"], json!(["vendor/us"]));
    assert_eq!(body["provider"]["zdr"], true);
    assert_eq!(body["provider"]["data_collection"], "deny");
    assert_eq!(body["provider"]["require_parameters"], true);
    assert!(body["provider"]["allow_fallbacks"].is_null());

    reply(
        &server,
        ROUTES,
        503,
        json!({"error":"private upstream message"}),
    );
    let fail_closed = sandbox.run(["-m", ALPHA, "--preflight", "--preflight-strict", "question"]);
    assert_eq!(fail_closed.code, 5);
    assert!(!fail_closed.err.contains("private upstream message"));
    assert_eq!(server.post_count(), 1);
    let fail_open = sandbox.run([
        "-m",
        ALPHA,
        "-p",
        "vendor",
        "-p",
        "vendor",
        "--preflight",
        "question",
    ]);
    assert_eq!(fail_open.code, 0, "{}", fail_open.err);
    assert!(
        fail_open
            .err
            .contains("requested providers vendor (from -p)"),
        "{}",
        fail_open.err
    );
    assert_eq!(server.last_post()["provider"]["only"], json!(["vendor"]));
    assert_eq!(server.post_count(), 2);
}

#[test]
fn probe_sends_one_private_synthetic_request_and_logs_the_charge() {
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    routes(&server, 99.0);
    reply(
        &server,
        "/chat/completions",
        200,
        json!({
            "model":ALPHA,"provider":"Vendor","id":"gen-health-1",
            "choices":[{"message":{"role":"assistant","content":"synthetic reply"},"finish_reason":"stop"}],
            "usage":{"cost":0.0003,"prompt_tokens":5,"completion_tokens":2}
        }),
    );
    let result = sandbox.run(["health", ALPHA, "-p", "vendor/us", "--probe", "--json"]);
    assert_eq!(result.code, 0, "{} {}", result.out, result.err);
    let doc: Value = serde_json::from_str(&result.out).unwrap();
    assert_eq!(doc["result"]["state"], "responsive");
    assert_eq!(server.post_count(), 1);
    let request = server.requests_to("/chat/completions").pop().unwrap();
    assert_eq!(request.authorization, bearer(&inference_key()));
    let body = server.last_post();
    assert_eq!(
        body["messages"],
        json!([{"role":"user","content":"Reply with OK."}])
    );
    assert_eq!(body["provider"]["allow_fallbacks"], false);
    assert_eq!(body["provider"]["only"], json!(["vendor/us"]));
    assert_eq!(body["stream"], false);
    assert_eq!(body["max_tokens"], 64);
    assert!(sandbox.answer_files().is_empty());
    assert_eq!(sandbox.records_of("pending")[0]["purpose"], "health_probe");
    assert!(
        sandbox.records_of("pending")[0]
            .get("answer_path")
            .is_none()
    );
    assert!(
        !sandbox
            .records()
            .iter()
            .any(|r| r.to_string().contains("synthetic reply"))
    );
    assert!(sandbox.run(["spend"]).out.contains("0.0003"));
}

#[test]
fn incomplete_probe_cost_is_unknown_until_spend_resolves_it() {
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    routes(&server, 100.0);
    reply(
        &server,
        "/chat/completions",
        200,
        json!({
            "id":"gen-test-1","model":ALPHA,"choices":[{
                "finish_reason":"length","message":{"role":"assistant","content":"","reasoning":"private reasoning"}
            }]
        }),
    );
    let probe = sandbox.run(["health", ALPHA, "-p", "vendor/us", "--probe", "--json"]);
    assert_eq!(probe.code, 6, "{} {}", probe.out, probe.err);
    let doc: Value = serde_json::from_str(&probe.out).unwrap();
    assert!(doc["result"]["cost"].is_null());
    assert_eq!(doc["result"]["generation_id"], "gen-test-1");
    let resolved = sandbox.run(["spend", "--resolve"]);
    assert_eq!(resolved.code, 0, "{}", resolved.err);
    assert_eq!(sandbox.records_of("resolved").len(), 1);
    assert!(sandbox.run(["spend"]).out.contains("0.0123"));
    assert_eq!(server.post_count(), 1);
}

#[test]
fn interrupt_during_probe_preserves_unknown_cost_without_replay() {
    use crate::harness::{Launch, wait_until};
    use nix::sys::signal::Signal;
    use std::sync::Mutex;
    use std::sync::mpsc;
    use std::time::Duration;
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    routes(&server, 100.0);
    let (release, wait) = mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    server.set_route("/chat/completions", move |_| {
        let _ = wait.lock().unwrap().recv_timeout(Duration::from_secs(4));
        Reply {
            status: 200,
            body: "{}".into(),
        }
    });
    let mut child = sandbox.spawn(Launch::new([
        "health",
        ALPHA,
        "-p",
        "vendor/us",
        "--probe",
        "--json",
    ]));
    assert!(wait_until(|| server.post_count() == 1));
    child.signal(Signal::SIGINT);
    let exit = child.wait();
    let _ = release.send(());
    assert_eq!(exit, 8, "{}", child.err());
    assert_eq!(sandbox.records_of("result")[0]["outcome"], "interrupted");
    assert!(sandbox.records_of("result")[0]["cost"].is_null());
    assert!(sandbox.answer_files().is_empty());
    assert_eq!(server.post_count(), 1);
}

#[test]
fn probe_reports_the_generation_even_if_the_ledger_becomes_unwritable() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    routes(&server, 100.0);
    let ledger = sandbox.cost_log();
    server.set_route("/chat/completions", move |_| {
        fs::set_permissions(&ledger, fs::Permissions::from_mode(0o400)).unwrap();
        Reply {
            status: 200,
            body: json!({"model":ALPHA, "id":"gen-health-recovery",
            "choices":[{"message":{"role":"assistant","content":"OK"},"finish_reason":"stop"}],
            "usage":{"cost":0.003}})
            .to_string(),
        }
    });
    let probe = sandbox.run(["health", ALPHA, "-p", "vendor/us", "--probe", "--json"]);
    assert_eq!(probe.code, 9, "{}", probe.err);
    let doc: Value = serde_json::from_str(&probe.out).unwrap();
    assert_eq!(doc["result"]["generation_id"], "gen-health-recovery");
    assert_eq!(doc["result"]["cost"], 0.003);
    assert_eq!(doc["result"]["accounting"], "persistence_failed");
    assert_eq!(server.post_count(), 1);
}

#[test]
fn a_probe_downgraded_to_standard_capacity_reports_the_charge_and_tier_mismatch() {
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    reply(
        &server,
        ROUTES,
        200,
        json!({"data":{"endpoints":[{
            "tag":"vendor/fast", "provider_name":"Vendor", "service_tier":"priority"
        }]}}),
    );
    reply(
        &server,
        "/chat/completions",
        200,
        json!({
            "model":ALPHA,"provider":"Vendor","service_tier":"default",
            "choices":[{"message":{"role":"assistant","content":"OK"},"finish_reason":"stop"}],
            "usage":{"cost":0.0002}
        }),
    );
    let probe = sandbox.run([
        "health",
        ALPHA,
        "-p",
        "vendor/fast",
        "--privacy",
        "no-training",
        "--probe",
        "--json",
    ]);
    assert_eq!(probe.code, 5);
    let doc: Value = serde_json::from_str(&probe.out).unwrap();
    assert_eq!(doc["result"]["reason"], "service_tier_mismatch");
    assert_eq!(doc["result"]["cost"], 0.0002);
    assert_eq!(server.post_count(), 1);
}
