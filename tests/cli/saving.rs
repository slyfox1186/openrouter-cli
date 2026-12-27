//! Calls that finish but cannot be saved, and reading and pricing the cost log with `spend`.

use std::fs;
use std::io::Read;
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::thread;

use crate::harness::{
    ALPHA, ANSWER_FILE_LIMIT, Checks, EXIT_API, EXIT_NOT_SAVED, EXIT_OK, HTTP_NOT_FOUND, HTTP_OK,
    HTTP_UNAUTHORIZED, Launch, Sandbox, ask, at, bearer, check, check_eq, inference_key,
    log_unpriced_call, read_text, result_outcome, text_at, write_text,
};
use crate::mock::{LARGE_ANSWER_BYTES, MockServer, RecordedRequest, Reply, Scenario};

const HTTP_BAD_REQUEST: u16 = 400;

/// The default tolerance of a doctest-style `Approx`: relative to the larger value plus one.
fn approx_eq(left: f64, right: f64) -> bool {
    let epsilon = f64::from(f32::EPSILON) * 100.0;
    (left - right).abs() < epsilon * (1.0 + left.abs().max(right.abs()))
}

#[test]
fn a_closed_stdout_still_leaves_a_complete_answer_file() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let result = sandbox.run_with(Launch {
        args: ask("question"),
        closed_stdout: true,
        ..Launch::default()
    });

    check_eq!(result.code, EXIT_OK, "{}", result.err);
    check_eq!(sandbox.only_answer(), "Hello world");
    check_eq!(result_outcome(&sandbox), "complete");
    check_eq!(server.post_count(), 1);
}

#[test]
fn an_answer_file_that_cannot_be_written_after_a_completed_call_exits_9() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    // Keep catalog publication outside the file-size fault being injected into response writes.
    assert_eq!(sandbox.run(["models", "find", "alpha"]).code, EXIT_OK);
    server.set_scenario(Scenario::Large);

    // A pipe isolates stdout from RLIMIT_FSIZE; drain concurrently without assuming its capacity.
    let (mut reader, writer) = std::io::pipe().expect("pipe");
    let max_capture_bytes = LARGE_ANSWER_BYTES + 1;
    let collector = thread::spawn(move || {
        let mut captured = Vec::with_capacity(max_capture_bytes);
        let mut buffer = [0_u8; 4096];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => return Some(captured),
                Ok(count) if count > max_capture_bytes - captured.len() => return None,
                Ok(count) => captured.extend_from_slice(&buffer[..count]),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
    });
    let mut child = sandbox.spawn(Launch {
        args: ask("question"),
        stdout_descriptor: Some(OwnedFd::from(writer)),
        file_size_limit: Some(ANSWER_FILE_LIMIT),
        ..Launch::default()
    });
    let code = child.wait();
    let captured = collector.join().expect("the stdout collector finishes");
    let err = child.err();
    let captured = captured.unwrap_or_else(|| panic!("stdout capture failed ({code}): {err}"));
    let out = String::from_utf8_lossy(&captured).into_owned();

    check_eq!(code, EXIT_NOT_SAVED, "{err}");
    check!(err.contains("the answer file"), "{err}");
    check_eq!(out, format!("{}\n", "x".repeat(LARGE_ANSWER_BYTES)));
    let retained = "x".repeat(usize::try_from(ANSWER_FILE_LIMIT).expect("the limit fits"));
    check_eq!(sandbox.only_answer(), retained);
    let results = sandbox.records_of("result");
    assert_eq!(results.len(), 1, "result records: {results:?}");
    check_eq!(text_at(&results[0], "outcome"), "complete");
    let cost = at(&results[0], "cost").as_f64().expect("cost is a number");
    check!(approx_eq(cost, 0.0042), "{cost}");
    check_eq!(server.generation_count(), 0);
    check_eq!(server.post_count(), 1);
}

#[test]
fn a_result_record_that_cannot_be_written_after_a_completed_call_exits_9() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_scenario(Scenario::Gated);
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let mut child = sandbox.spawn(Launch::new(ask("question")));
    assert!(child.wait_for_output("Hello"), "{}", child.err());
    fs::set_permissions(sandbox.cost_log(), fs::Permissions::from_mode(0o400))
        .expect("make the cost log read-only");
    server.release_gate();
    let code = child.wait();

    check_eq!(code, EXIT_NOT_SAVED, "{}", child.err());
    check_eq!(child.out(), "Hello world\n");
    check_eq!(sandbox.only_answer(), "Hello world");
    check!(sandbox.records_of("result").is_empty());
    check_eq!(server.post_count(), 1);
}

#[test]
fn a_session_that_cannot_be_saved_after_a_completed_call_exits_9() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_scenario(Scenario::Gated);
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let mut child = sandbox.spawn(Launch::new(["--session", "s9", "-m", ALPHA, "question"]));
    assert!(child.wait_for_output("Hello"), "{}", child.err());
    let session_file = sandbox.state_dir().join("sessions").join("s9.json");
    let _ = fs::remove_file(&session_file);
    fs::create_dir_all(session_file.join("blocker")).expect("block the session file");
    server.release_gate();
    let code = child.wait();

    check_eq!(code, EXIT_NOT_SAVED, "{}", child.err());
    check_eq!(child.out(), "Hello world\n");
    check!(child.err().contains("session"), "{}", child.err());
    check_eq!(result_outcome(&sandbox), "complete");
    check_eq!(server.post_count(), 1);
}

#[test]
fn spend_reads_empty_logs_and_records_across_read_buffer_boundaries() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    let call_id = "c".repeat(32);
    log_unpriced_call(&sandbox, &call_id, "gen-unpriced");
    let records = read_text(&sandbox.cost_log());
    let baseline = sandbox.run(["spend"]);
    assert_eq!(baseline.code, EXIT_OK, "{}", baseline.err);
    assert!(baseline.out.contains(&call_id), "{}", baseline.out);

    const CHUNK_BYTES: usize = 65536;
    for bytes in [
        CHUNK_BYTES - 1,
        CHUNK_BYTES,
        CHUNK_BYTES + 1,
        CHUNK_BYTES * 2,
    ] {
        assert!(records.len() < bytes, "{bytes}");
        let contents = format!("{}{records}", "\n".repeat(bytes - records.len()));
        write_text(&sandbox.cost_log(), &contents);
        let result = sandbox.run(["spend"]);
        check_eq!(result.code, EXIT_OK, "{bytes}: {}", result.err);
        check_eq!(result.out, baseline.out, "{bytes}");
    }

    write_text(&sandbox.cost_log(), "");
    let empty = sandbox.run(["spend"]);
    check_eq!(empty.code, EXIT_OK, "{}", empty.err);
    check!(empty.out.contains("no calls logged yet"), "{}", empty.out);
    check!(server.requests().is_empty(), "{:?}", server.requests());
}

#[test]
fn spend_resolve_prices_calls_whose_charge_has_appeared_and_keeps_the_rest() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_route("/generation", |request: &RecordedRequest| {
        if request.param("id") == "gen-found" {
            return Reply {
                status: HTTP_OK,
                body: concat!(
                    r#"{"data":{"id":"gen-found","total_cost":0.0123,"#,
                    r#""provider_name":"MockProvider","model":"test/alpha-1","#,
                    r#""native_tokens_prompt":10,"native_tokens_completion":5}}"#
                )
                .to_owned(),
            };
        }
        Reply {
            status: HTTP_NOT_FOUND,
            body: r#"{"error":{"code":404,"message":"Generation not found"}}"#.to_owned(),
        }
    });
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    let found_call = "a".repeat(32);
    let missing_call = "b".repeat(32);
    log_unpriced_call(&sandbox, &found_call, "gen-found");
    log_unpriced_call(&sandbox, &missing_call, "gen-missing");

    let first = sandbox.run(["spend", "--resolve"]);

    check_eq!(first.code, EXIT_OK, "{}", first.err);
    check!(first.out.contains(&found_call), "{}", first.out);
    let resolved = sandbox.records_of("resolved");
    assert_eq!(resolved.len(), 1, "{resolved:?}");
    check_eq!(text_at(&resolved[0], "call_id"), found_call);
    check_eq!(server.generation_count(), 2);
    for lookup in server.requests_to("/generation") {
        check_eq!(lookup.authorization, bearer(&inference_key()));
    }

    let second = sandbox.run(["spend", "--resolve"]);

    check_eq!(second.code, EXIT_OK, "{}", second.err);
    let lookups = server.requests_to("/generation");
    assert_eq!(lookups.len(), 3, "{lookups:?}");
    check_eq!(lookups[2].param("id"), "gen-missing");
    check_eq!(sandbox.records_of("resolved").len(), 1);
    check_eq!(server.post_count(), 0);
}

#[test]
fn spend_resolve_stops_at_a_rejected_key_and_keeps_what_it_already_priced() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_route("/generation", |request: &RecordedRequest| {
        if request.param("id") == "gen-0" {
            return Reply {
                status: HTTP_OK,
                body: r#"{"data":{"total_cost":0.0123}}"#.to_owned(),
            };
        }
        Reply {
            status: HTTP_UNAUTHORIZED,
            body: r#"{"error":{"code":401,"message":"User not found."}}"#.to_owned(),
        }
    });
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    for index in 0..4 {
        log_unpriced_call(&sandbox, &format!("{index:032x}"), &format!("gen-{index}"));
    }

    let result = sandbox.run(["spend", "--resolve"]);

    check_eq!(result.code, EXIT_API, "{}", result.err);
    check_eq!(server.generation_count(), 2, "{}", result.err);
    check_eq!(
        result
            .err
            .matches("rejected the API key (HTTP 401: User not found.); try again")
            .count(),
        1,
        "{}",
        result.err
    );
    check!(
        result.out.ends_with(
            "resolved 1, still unknown 0, failed 1, not tried 2, of 4 unresolved calls\n"
        ),
        "{}",
        result.out
    );
    check_eq!(sandbox.records_of("resolved").len(), 1);
}

#[test]
fn spend_resolve_gives_openrouters_reason_and_goes_on_after_other_failures() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_route("/generation", |request: &RecordedRequest| {
        if request.param("id") == "gen-bad" {
            return Reply {
                status: HTTP_BAD_REQUEST,
                body: r#"{"error":{"code":400,"message":"Bad id"}}"#.to_owned(),
            };
        }
        Reply {
            status: HTTP_OK,
            body: r#"{"data":{"total_cost":0.0123}}"#.to_owned(),
        }
    });
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    let bad_call = "a".repeat(32);
    log_unpriced_call(&sandbox, &bad_call, "gen-bad");
    log_unpriced_call(&sandbox, &"b".repeat(32), "gen-good");

    let result = sandbox.run(["spend", "--resolve"]);

    check_eq!(result.code, EXIT_API, "{}", result.err);
    check!(
        result
            .err
            .contains(&format!("{bad_call}: HTTP 400: Bad id")),
        "{}",
        result.err
    );
    check!(
        result
            .out
            .ends_with("resolved 1, still unknown 0, failed 1, of 2 unresolved calls\n"),
        "{}",
        result.out
    );
}
