//! Asking a model: what is sent, how the answer streams, and what is saved and logged.

use std::time::Instant;

use nix::sys::signal::Signal;
use serde_json::Value;

use crate::harness::{
    ALPHA, ALPHA_MAX_TOKENS, CONFIGURED_BUDGET, Checks, DRIP_HOLD, EXIT_API, EXIT_INCOMPLETE,
    EXIT_INTERRUPTED, EXIT_MODEL, EXIT_OK, EXIT_REFUSED, EXIT_USAGE, HEARTBEAT_HOLD,
    HTTP_NOT_FOUND, HTTP_OK, HTTP_UNAUTHORIZED, IDLE_HOLD, LOWERED_BUDGET, Launch, Sandbox, argv,
    ask, at, bearer, check, check_eq, file_exists, inference_key, last_user_text, line_starting,
    make_private_dir, result_outcome, text_at, wait_until, write_text,
};
use crate::mock::{self, MockServer, RecordedRequest, Reply, Scenario};

fn max_tokens(body: &Value) -> i64 {
    at(body, "max_tokens")
        .as_i64()
        .expect("max_tokens is an integer")
}

fn messages(body: &Value) -> Vec<Value> {
    at(body, "messages")
        .as_array()
        .expect("messages is an array")
        .clone()
}

#[test]
fn a_streamed_answer_is_printed_saved_and_logged_with_its_cost() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let result = sandbox.run(ask("Review this plan."));

    check_eq!(result.code, EXIT_OK, "{}", result.err);
    check_eq!(result.out, "Hello world\n");
    let cost_line = line_starting(&result.err, "openrouter-cli: cost $0.0042");
    check!(!cost_line.is_empty(), "{}", result.err);
    check!(cost_line.contains("via MockProvider"), "{cost_line}");
    check!(!cost_line.contains("| answer "), "{cost_line}");
    // The answer path has a line of its own, so the cost line no longer wraps; the limit pins
    // that removal on this mock's line, not a terminal width for every model.
    check!(cost_line.len() <= 100, "{cost_line}");
    check!(
        result.err.ends_with(&format!("{cost_line}\n")),
        "{}",
        result.err
    );
    let answer_files = sandbox.answer_files();
    assert_eq!(answer_files.len(), 1, "{answer_files:?}");
    check_eq!(
        line_starting(&result.err, "openrouter-cli: answer file: "),
        format!("openrouter-cli: answer file: {}", answer_files[0].display())
    );
    let asking = result
        .err
        .find("openrouter-cli: asking test/alpha-1 (role plain, ");
    let answer_started = result.err.find("openrouter-cli: answer started after ");
    let answer_file = result.err.find("openrouter-cli: answer file: ");
    let cost = result.err.find("openrouter-cli: cost ");
    let (Some(asking), Some(answer_started), Some(answer_file), Some(cost)) =
        (asking, answer_started, answer_file, cost)
    else {
        panic!("a progress line is missing:\n{}", result.err);
    };
    check!(asking < answer_started);
    check!(answer_started < answer_file);
    check!(answer_file < cost);
    let opened = "openrouter-cli: HTTP 200, event stream opened\n";
    check_eq!(result.err.matches(opened).count(), 1);
    check!(
        result.err[asking..answer_started].contains(opened),
        "{}",
        result.err
    );
    // stdout and stderr are separate files here, so no blank lines are needed between them.
    check!(!result.err.contains("\n\n"), "{}", result.err);
    // This stream names its provider only after the answer, which is too late for a notice.
    check!(!result.err.contains("provider reported"), "{}", result.err);
    // Without --role the question goes out as written, with no system message in front of it.
    let sent = messages(&server.last_post());
    assert_eq!(sent.len(), 1, "{sent:?}");
    check_eq!(text_at(&sent[0], "role"), "user");
    check_eq!(server.post_count(), 1);
    check_eq!(server.generation_count(), 0);
    check_eq!(server.last_authorization(), bearer(&inference_key()));
    check_eq!(sandbox.only_answer(), "Hello world");

    let pending = sandbox.records_of("pending");
    let generation = sandbox.records_of("generation");
    let results = sandbox.records_of("result");
    assert_eq!(pending.len(), 1);
    assert_eq!(generation.len(), 1);
    assert_eq!(results.len(), 1);
    let call_id = text_at(&pending[0], "call_id");
    check_eq!(text_at(&generation[0], "call_id"), call_id);
    check_eq!(text_at(&results[0], "call_id"), call_id);
    check_eq!(text_at(&results[0], "outcome"), "complete");
    check_eq!(
        sandbox.answer_files()[0]
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned()),
        Some(call_id.clone())
    );

    let body = server.last_post();
    check_eq!(text_at(&body, "model"), ALPHA);
    check_eq!(at(&body, "stream").as_bool(), Some(true));
    check_eq!(body["reasoning"]["exclude"].as_bool(), Some(false));
    check!(max_tokens(&body) <= ALPHA_MAX_TOKENS, "{body}");
    let provider = at(&body, "provider");
    check_eq!(text_at(provider, "data_collection"), "deny");
    check_eq!(at(provider, "zdr").as_bool(), Some(true));
    check_eq!(at(provider, "require_parameters").as_bool(), Some(true));
    check!(provider.get("only").is_none(), "{provider}");
    check_eq!(
        at(&body, "plugins").to_string(),
        r#"[{"enabled":false,"id":"web"},{"enabled":false,"id":"context-compression"}]"#
    );
    for absent in [
        "temperature",
        "top_p",
        "session_id",
        "cache_control",
        "service_tier",
    ] {
        check!(body.get(absent).is_none(), "field {absent}");
    }
}

#[test]
fn reasoning_streams_by_default_before_the_answer_without_saving_it() {
    let server = MockServer::new();
    server.set_scenario(Scenario::ReasoningGated);
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    let mut child = sandbox.spawn(Launch::new(["-m", ALPHA, "--session", "test", "q"]));

    assert!(
        wait_until(|| child.err().contains("Think carefully")),
        "{}",
        child.err()
    );
    assert!(child.out().is_empty());
    assert_eq!(server.last_post()["reasoning"]["exclude"], false);
    server.release_gate();
    assert_eq!(child.wait(), EXIT_OK, "{}", child.err());
    assert!(!child.err().contains("SECRET"));
    assert_eq!(child.out(), "Hello world\n");
    assert_eq!(sandbox.only_answer(), "Hello world");
    let session = sandbox.state_dir().join("sessions/test.json");
    let saved = std::fs::read_to_string(session).unwrap();
    assert!(saved.contains("Hello world"));
    assert!(!saved.contains("Think carefully"));
    assert!(
        !std::fs::read_to_string(sandbox.cost_log())
            .unwrap()
            .contains("Think carefully")
    );
    assert_eq!(server.post_count(), 1);
}

#[test]
fn hide_reasoning_applies_to_one_turn_even_if_the_provider_returns_reasoning() {
    let server = MockServer::new();
    server.set_scenario(Scenario::ReasoningGated);
    server.release_gate();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let hidden = sandbox.run(["-m", ALPHA, "--session", "test", "--hide-reasoning", "q"]);
    assert_eq!(hidden.code, EXIT_OK, "{}", hidden.err);
    assert_eq!(server.last_post()["reasoning"]["exclude"], true);
    assert!(!hidden.err.contains("reasoning:"));
    assert!(!hidden.err.contains("Think"));
    assert!(!hidden.err.contains("carefully"));
    assert_eq!(hidden.out, "Hello world\n");
    assert_eq!(sandbox.only_answer(), "Hello world");

    let resumed = sandbox.run(["--session", "test", "follow up"]);
    assert_eq!(resumed.code, EXIT_OK, "{}", resumed.err);
    assert_eq!(server.last_post()["reasoning"]["exclude"], false);
    assert!(resumed.err.contains("Think carefully"));
    assert_eq!(resumed.out, hidden.out);
    assert_eq!(server.post_count(), 2);
}

#[test]
fn show_filters_are_accepted_on_a_question_and_sent_as_routing_rules() {
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let result = sandbox.run([
        "-m",
        ALPHA,
        "-p",
        "mockcloud/fp8",
        "-q",
        "question",
        "-Q",
        "fp8",
        "--zdr",
        "on",
    ]);

    assert_eq!(result.code, EXIT_OK, "{}", result.err);
    let body = server.last_post();
    assert_eq!(last_user_text(&body), "question");
    assert_eq!(body["provider"]["quantizations"][0], "fp8");
    assert_eq!(body["provider"]["zdr"], true);
    assert_eq!(body["provider"]["only"][0], "mockcloud/fp8");
    assert_eq!(server.post_count(), 1);

    let refused = sandbox.run(["-m", ALPHA, "--zdr", "off", "--privacy", "zdr", "question"]);
    assert_eq!(refused.code, EXIT_USAGE, "{}", refused.err);
    assert_eq!(server.post_count(), 1);
}

#[test]
fn service_tier_is_forwarded_with_provider_and_privacy_filters() {
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let result = sandbox.run([
        "-m",
        ALPHA,
        "-p",
        "mockcloud/fp8",
        "--service-tier",
        "flex",
        "question",
    ]);

    assert_eq!(result.code, EXIT_OK, "{}", result.err);
    let body = server.last_post();
    assert_eq!(body["service_tier"], "flex");
    assert_eq!(body["provider"]["only"][0], "mockcloud/fp8");
    assert_eq!(body["provider"]["zdr"], true);
    assert_eq!(server.post_count(), 1);
    assert!(
        line_starting(&result.err, "openrouter-cli: cost ").contains("via MockProvider (default)"),
        "{}",
        result.err
    );
}

#[test]
fn service_tier_rejects_preflight_before_sending() {
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    let result = sandbox.run(["-m", ALPHA, "--service-tier", "flex", "--preflight", "q"]);
    assert_eq!(result.code, 2, "{}", result.err);
    assert!(
        result
            .err
            .contains("--service-tier cannot be combined with --preflight")
    );
    assert!(server.requests().is_empty());
}

#[test]
fn provider_slugs_are_forwarded_unchanged_as_provider_only_without_an_endpoints_lookup() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let result = sandbox.run([
        "-m",
        ALPHA,
        "-p",
        "mockcloud/fp8",
        "-p",
        "Other-Cloud",
        "-p",
        "mockcloud/fp8",
        "question",
    ]);

    check_eq!(result.code, EXIT_OK, "{}", result.err);
    check_eq!(
        at(at(&server.last_post(), "provider"), "only").to_string(),
        r#"["mockcloud/fp8","Other-Cloud"]"#
    );
    check!(
        result
            .err
            .contains("requested providers mockcloud/fp8,Other-Cloud (from -p)"),
        "{}",
        result.err
    );
    for request in server.requests() {
        check!(!request.path.ends_with("/endpoints"), "{}", request.path);
    }
    check_eq!(server.post_count(), 1);
}

#[test]
fn an_openrouter_no_endpoints_error_exits_5_with_a_hint_to_inspect_the_model() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_route("/chat/completions", |_: &RecordedRequest| Reply {
        status: HTTP_NOT_FOUND,
        body: concat!(
            r#"{"error":{"code":404,"message":"No endpoints found matching your "#,
            r#"data policy (Zero data retention)."}}"#
        )
        .to_owned(),
    });
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let result = sandbox.run(["-m", ALPHA, "-p", "nowhere", "question"]);

    check_eq!(result.code, EXIT_API, "{}", result.err);
    check!(result.err.contains("HTTP 404"), "{}", result.err);
    check!(
        result
            .err
            .contains("No endpoints found matching your data policy"),
        "{}",
        result.err
    );
    check!(
        result.err.contains("`openrouter-cli show MODEL`"),
        "{}",
        result.err
    );
    check_eq!(server.post_count(), 1);
}

#[test]
fn a_rejected_key_on_a_question_points_at_the_free_status_check_before_replacing_it() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_route("/chat/completions", |_: &RecordedRequest| Reply {
        status: HTTP_UNAUTHORIZED,
        body: r#"{"error":{"code":401,"message":"User not found."}}"#.to_owned(),
    });
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let result = sandbox.run(ask("question"));

    check_eq!(result.code, EXIT_API, "{}", result.err);
    check!(result.err.contains("HTTP 401"), "{}", result.err);
    check!(
        result.err.contains(
            "If the free `openrouter-cli status` also says key rejected, run \
             `openrouter-cli login --replace`"
        ),
        "{}",
        result.err
    );
    check_eq!(server.post_count(), 1);
}

#[test]
fn a_plain_model_name_resolves_without_saving_an_alias() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let first = sandbox.run(["-m", "alpha 1", "first question"]);
    check_eq!(first.code, EXIT_OK, "{}", first.err);
    check!(!first.err.contains("saved alias"), "{}", first.err);
    check!(!file_exists(&sandbox.state_dir().join("models.json")));
    check_eq!(text_at(&server.last_post(), "model"), ALPHA);

    let second = sandbox.run(["-m", "alpha-1", "second question"]);
    check_eq!(second.code, EXIT_OK, "{}", second.err);
    check_eq!(text_at(&server.last_post(), "model"), ALPHA);
    check_eq!(server.post_count(), 2);
}

#[test]
fn an_ambiguous_model_name_lists_the_candidates_and_sends_nothing() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let result = sandbox.run(["-m", "beta", "question"]);

    check_eq!(result.code, EXIT_MODEL, "{}", result.err);
    check!(result.err.contains("test/beta-2"), "{}", result.err);
    check!(result.err.contains("test/beta-3"), "{}", result.err);
    check!(result.out.is_empty(), "{}", result.out);
    check_eq!(server.post_count(), 0);
}

#[test]
fn an_unknown_cost_is_looked_up_until_the_generation_record_appears() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_scenario(Scenario::SuccessNoCost);
    server.set_generation_statuses(vec![HTTP_NOT_FOUND, HTTP_NOT_FOUND], HTTP_OK);
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let result = sandbox.run(ask("question"));

    check_eq!(result.code, EXIT_OK, "{}", result.err);
    check_eq!(result.out, "Hello world\n");
    check!(
        line_starting(&result.err, "openrouter-cli: cost $0.0123")
            .contains("via MockProvider (flex)"),
        "{}",
        result.err
    );
    check_eq!(server.generation_count(), 3);
    check_eq!(server.last_generation_id(), "gen-test-1");
    for lookup in server.requests_to("/generation") {
        check_eq!(lookup.authorization, bearer(&inference_key()));
    }
    check_eq!(sandbox.records_of("resolved").len(), 1);
    check_eq!(server.post_count(), 1);
}

#[test]
fn a_generation_record_that_never_appears_leaves_the_cost_unknown() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_scenario(Scenario::SuccessNoCost);
    server.set_generation_statuses(Vec::new(), HTTP_NOT_FOUND);
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let result = sandbox.run(ask("question"));

    check_eq!(result.code, EXIT_OK, "{}", result.err);
    check!(
        !line_starting(&result.err, "openrouter-cli: cost unknown").is_empty(),
        "{}",
        result.err
    );
    check!(
        server.generation_count() > 1,
        "{}",
        server.generation_count()
    );
    check!(sandbox.records_of("resolved").is_empty());
    check_eq!(server.post_count(), 1);
}

#[test]
fn an_http_error_status_shows_openrouters_message_but_never_the_stored_key() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_scenario(Scenario::HttpError);
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let result = sandbox.run(ask("question"));

    check_eq!(result.code, EXIT_API, "{}", result.err);
    check!(result.err.contains("402"), "{}", result.err);
    check!(
        !result.err.contains("event stream opened"),
        "{}",
        result.err
    );
    check!(result.err.contains("provider_error"), "{}", result.err);
    check!(!result.err.contains("answer started"), "{}", result.err);
    // OpenRouter's message is shown as sent, including text it quotes; the stored key is not.
    check!(
        result.err.contains("Insufficient credits for"),
        "{}",
        result.err
    );
    check!(!result.err.contains(&inference_key()), "{}", result.err);
    check!(!result.err.contains("[redacted]"), "{}", result.err);
    check!(result.out.is_empty(), "{}", result.out);
    check_eq!(server.post_count(), 1);
    check_eq!(result_outcome(&sandbox), "error");
}

#[test]
fn an_error_body_served_with_status_200_is_an_api_error() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_scenario(Scenario::ErrorIn200);
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let result = sandbox.run(ask("question"));

    check_eq!(result.code, EXIT_API, "{}", result.err);
    check!(
        !result.err.contains("event stream opened"),
        "{}",
        result.err
    );
    check!(result.err.contains("provider_error"), "{}", result.err);
    check!(!result.err.contains("answer started"), "{}", result.err);
    check_eq!(server.post_count(), 1);
    check_eq!(result_outcome(&sandbox), "error");
}

#[test]
fn an_error_in_the_middle_of_the_stream_keeps_the_partial_answer_and_its_usage() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_scenario(Scenario::MidstreamError);
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let result = sandbox.run(ask("question"));

    check_eq!(result.code, EXIT_API, "{}", result.err);
    check!(result.err.contains("provider_error"), "{}", result.err);
    check_eq!(sandbox.only_answer(), "Partial");
    check!(
        !line_starting(&result.err, "openrouter-cli: cost $0.0031").is_empty(),
        "{}",
        result.err
    );
    check_eq!(server.generation_count(), 0);
    check_eq!(server.post_count(), 1);
    check_eq!(result_outcome(&sandbox), "error");
}

#[test]
fn a_stream_that_ends_before_the_model_finishes_is_incomplete() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_scenario(Scenario::EarlyEof);
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let result = sandbox.run(ask("question"));

    check_eq!(result.code, EXIT_INCOMPLETE, "{}", result.err);
    check!(
        result.err.contains("ended before the model finished"),
        "{}",
        result.err
    );
    check_eq!(sandbox.only_answer(), "Hello");
    check_eq!(server.post_count(), 1);
    check_eq!(result_outcome(&sandbox), "incomplete");
}

#[test]
fn an_output_budget_spent_on_reasoning_is_explained() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_scenario(Scenario::LengthEmpty);
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let result = sandbox.run(ask("question"));

    check_eq!(result.code, EXIT_INCOMPLETE, "{}", result.err);
    check!(
        result.err.contains(
            "used the whole 8000 token output budget (the model's listed maximum) after 8000 \
             reasoning tokens, with 0 answer tokens; retry with a lower --effort or less input"
        ),
        "{}",
        result.err
    );
    check!(result.out.is_empty(), "{}", result.out);
    check_eq!(server.post_count(), 1);
    check_eq!(result_outcome(&sandbox), "incomplete");
}

#[test]
fn a_length_stop_names_the_clamped_budget_that_was_sent_not_the_one_asked_for() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_scenario(Scenario::LengthEmpty);
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let result = sandbox.run(["-m", ALPHA, "--max-output-tokens", "100000", "question"]);

    check_eq!(result.code, EXIT_INCOMPLETE, "{}", result.err);
    check_eq!(max_tokens(&server.last_post()), ALPHA_MAX_TOKENS);
    check!(
        result
            .err
            .contains("used the whole 8000 token output budget (the model's listed maximum)"),
        "{}",
        result.err
    );
    check!(!result.err.contains("100000"), "{}", result.err);
}

#[test]
fn a_length_stop_below_the_models_maximum_advises_a_higher_budget() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_scenario(Scenario::LengthEmpty);
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let result = sandbox.run(["-m", ALPHA, "--max-output-tokens", "4000", "question"]);

    check_eq!(result.code, EXIT_INCOMPLETE, "{}", result.err);
    check_eq!(max_tokens(&server.last_post()), LOWERED_BUDGET);
    check!(
        result.err.contains(
            "used the whole 4000 token output budget after 8000 reasoning tokens, with 0 answer \
             tokens; retry with a higher --max-output-tokens or a lower --effort"
        ),
        "{}",
        result.err
    );
}

#[test]
fn show_prints_the_output_budget_a_call_sends_by_default() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());

    let capped = sandbox.run(["show", ALPHA]);
    check_eq!(capped.code, EXIT_OK, "{}", capped.err);
    check!(
        capped.out.contains(
            "\nOutput budget:      8,000 tokens per answer by default, reasoning included\n"
        ),
        "{}",
        capped.out
    );

    sandbox.write_env("OPENROUTER_CLI_MAX_OUTPUT_TOKENS=5000\n");
    let configured = sandbox.run(["show", ALPHA]);
    check_eq!(configured.code, EXIT_OK, "{}", configured.err);
    check!(
        configured.out.contains(
            "\nOutput budget:      5,000 tokens per answer by default, reasoning included\n"
        ),
        "{}",
        configured.out
    );

    sandbox.store_api_key();
    let asked = sandbox.run(ask("question"));
    check_eq!(asked.code, EXIT_OK, "{}", asked.err);
    check_eq!(max_tokens(&server.last_post()), CONFIGURED_BUDGET);
}

#[test]
fn attached_files_holding_key_shaped_values_are_sent_unchanged() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    let notes = sandbox.work().join("notes.txt");
    write_text(
        &notes,
        &format!("first line\nkey {}\n", mock::fake_api_key()),
    );
    let env = sandbox.work().join(".env");
    write_text(&env, &format!("PASSWORD={}\n", mock::fake_key('5')));

    let notes_arg = notes.display().to_string();
    let env_arg = env.display().to_string();
    let result = sandbox.run([
        "-m",
        ALPHA,
        "-f",
        notes_arg.as_str(),
        "-f",
        env_arg.as_str(),
        "q",
    ]);

    check_eq!(result.code, EXIT_OK, "{}", result.err);
    check_eq!(server.post_count(), 1);
    let sent = at(&server.last_post(), "messages").to_string();
    check!(sent.contains(&mock::fake_api_key()), "{sent}");
    check!(
        sent.contains(&format!("PASSWORD={}", mock::fake_key('5'))),
        "{sent}"
    );
}

#[test]
fn a_cost_log_that_cannot_be_written_stops_the_call_before_anything_is_sent() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    let mut dir = sandbox.cost_log();
    while dir != sandbox.home() {
        make_private_dir(&dir);
        dir = dir
            .parent()
            .expect("the cost log is under home")
            .to_path_buf();
    }

    let result = sandbox.run(ask("question"));

    check_eq!(result.code, EXIT_REFUSED, "{}", result.err);
    check!(result.err.contains("nothing was sent"), "{}", result.err);
    check!(sandbox.answer_files().is_empty());
    check_eq!(server.post_count(), 0);
}

#[test]
fn a_session_carries_completed_turns_only_and_pins_its_model_and_system_text() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let first = sandbox.run(["--session", "s1", "-m", ALPHA, "--role", "review", "q1"]);
    assert_eq!(first.code, EXIT_OK, "{}", first.err);
    let first_body = server.last_post();
    assert!(first_body.get("session_id").is_some(), "{first_body}");
    let session_id = text_at(&first_body, "session_id");

    check!(first.err.contains("(role review, "), "{}", first.err);
    let second = sandbox.run(["--session", "s1", "q2"]);
    assert_eq!(second.code, EXIT_OK, "{}", second.err);
    check!(
        second.err.contains("(role from session, "),
        "{}",
        second.err
    );
    let second_body = server.last_post();
    check_eq!(text_at(&second_body, "model"), ALPHA);
    check_eq!(text_at(&second_body, "session_id"), session_id);
    let sent = messages(&second_body);
    assert_eq!(sent.len(), 4, "{sent:?}");
    check_eq!(text_at(&sent[0], "role"), "system");
    check_eq!(text_at(&sent[1], "role"), "user");
    check_eq!(text_at(&sent[1], "content"), "q1");
    check_eq!(text_at(&sent[2], "role"), "assistant");
    check_eq!(text_at(&sent[2], "content"), "Hello world");
    check_eq!(text_at(&sent[3], "content"), "q2");

    server.set_scenario(Scenario::EarlyEof);
    check_eq!(sandbox.run(["--session", "s1", "q3"]).code, EXIT_INCOMPLETE);

    server.set_scenario(Scenario::Success);
    assert_eq!(sandbox.run(["--session", "s1", "q4"]).code, EXIT_OK);
    let after_failure = messages(&server.last_post());
    assert_eq!(after_failure.len(), 6, "{after_failure:?}");
    check_eq!(text_at(&after_failure[3], "content"), "q2");
    check_eq!(text_at(&after_failure[5], "content"), "q4");

    check_eq!(
        sandbox
            .run(["--session", "s1", "-m", "test/beta-2", "q5"])
            .code,
        EXIT_USAGE
    );
    check_eq!(
        sandbox
            .run(["--session", "s1", "--role", "plain", "q5"])
            .code,
        EXIT_USAGE
    );
    check_eq!(
        sandbox
            .run(["--session", "s1", "-s", "extra system text", "q5"])
            .code,
        EXIT_USAGE
    );
    check_eq!(server.post_count(), 4);

    let other_session = sandbox.run(["--session", "s2", "-m", "anthropic/claude-test", "q1"]);
    check_eq!(other_session.code, EXIT_OK, "{}", other_session.err);
    check!(server.last_post().get("session_id").is_some());
    let no_session = sandbox.run(["-m", "anthropic/claude-test", "q1"]);
    check_eq!(no_session.code, EXIT_OK, "{}", no_session.err);
    check!(server.last_post().get("session_id").is_none());
    check_eq!(server.post_count(), 6);

    // Prompt caching is left to OpenRouter and the provider, so no model ever gets
    // cache_control.
    for body in server.posts() {
        check!(
            body.get("cache_control").is_none(),
            "model {}",
            text_at(&body, "model")
        );
    }
}

#[test]
fn the_query_can_come_from_stdin() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let result = sandbox.run_with(Launch {
        args: ask("-"),
        stdin_text: Some("question from stdin".to_owned()),
        ..Launch::default()
    });

    check_eq!(result.code, EXIT_OK, "{}", result.err);
    check_eq!(last_user_text(&server.last_post()), "question from stdin");
    check_eq!(server.post_count(), 1);
}

fn reply(status: u16, body: &'static str) -> impl Fn(&RecordedRequest) -> Reply {
    move |_: &RecordedRequest| Reply {
        status,
        body: body.to_owned(),
    }
}

#[test]
fn show_filters_endpoints_by_zdr_compatibility_for_the_selected_model() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    server.set_route(
        "/endpoints/zdr",
        reply(
            HTTP_OK,
            r#"{"data":[
            {"model_id":"test/alpha-1","tag":"mockcloud/fp8","safety_retention":true},
            {"model_id":"test/beta-2","tag":"othercloud","safety_retention":false}
        ]}"#,
        ),
    );
    let on = sandbox.run(["show", ALPHA, "--zdr", "on"]);
    check_eq!(on.code, EXIT_OK, "{}", on.err);
    check!(on.out.contains("mockcloud/fp8"), "{}", on.out);
    check!(on.out.contains("Safety Retention"), "{}", on.out);
    check!(!on.out.contains("othercloud"), "{}", on.out);

    let off = sandbox.run(["models", "show", "--zdr", "off", ALPHA]);
    check_eq!(off.code, EXIT_OK, "{}", off.err);
    check!(off.out.contains("othercloud"), "{}", off.out);
    check!(!off.out.contains("mockcloud/fp8"), "{}", off.out);
    check_eq!(
        sandbox.run(["show", ALPHA, "--zdr", "maybe"]).code,
        EXIT_USAGE
    );

    server.set_route("/endpoints/zdr", reply(HTTP_OK, r#"{"data":[]}"#));
    let empty = sandbox.run(["show", ALPHA, "--zdr", "on"]);
    check_eq!(empty.code, EXIT_OK, "{}", empty.err);
    check!(
        empty.out.contains("No provider endpoints match --zdr on"),
        "{}",
        empty.out
    );

    server.set_route(
        "/endpoints/zdr",
        reply(HTTP_OK, r#"{"error":"unavailable"}"#),
    );
    let invalid = sandbox.run(["show", ALPHA, "--zdr", "off"]);
    check_eq!(invalid.code, EXIT_API, "{}", invalid.err);
    check!(!invalid.out.contains("othercloud"), "{}", invalid.out);
    check_eq!(server.post_count(), 0);
}

#[test]
fn show_filters_by_reported_quantization_alone_and_with_zdr() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    server.set_route(
        "/models/test/alpha-1/endpoints",
        reply(
            HTTP_OK,
            r#"{"data":{"endpoints":[
            {"tag":"cloud-a","quantization":"fp8"},{"tag":"cloud-b","quantization":"fp8"},
            {"tag":"cloud-c/fp8","quantization":null},{"tag":"cloud-d"},
            {"tag":"cloud-e","quantization":"mxfp4"},{"tag":"cloud-f","quantization":"fp4"}
        ]}}"#,
        ),
    );
    server.set_route(
        "/endpoints/zdr",
        reply(
            HTTP_OK,
            r#"{"data":[
            {"model_id":"test/alpha-1","tag":"cloud-b","safety_retention":false}
        ]}"#,
        ),
    );
    let fp8 = sandbox.run(["show", ALPHA, "--quantization", "FP8"]);
    assert_eq!(fp8.code, EXIT_OK, "{}", fp8.err);
    check!(fp8.out.contains("QUANTIZATION"), "{}", fp8.out);
    check!(fp8.out.contains("cloud-a"), "{}", fp8.out);
    check!(fp8.out.contains("cloud-b"), "{}", fp8.out);
    check!(!fp8.out.contains("cloud-c"), "{}", fp8.out);
    check!(server.requests_to("/endpoints/zdr").is_empty());
    for flag in ["-Q", "--quant"] {
        let alias = sandbox.run(["show", ALPHA, flag, "fp8"]);
        check_eq!(alias.code, EXIT_OK, "{flag}: {}", alias.err);
        check_eq!(alias.out, fp8.out, "{flag}");
    }

    let combined = sandbox.run([
        "models",
        "show",
        "--quantization",
        "fp8",
        "--zdr",
        "on",
        ALPHA,
    ]);
    assert_eq!(combined.code, EXIT_OK, "{}", combined.err);
    check!(combined.out.contains("cloud-b"), "{}", combined.out);
    check!(!combined.out.contains("cloud-a"), "{}", combined.out);

    let unknown = sandbox.run(["show", ALPHA, "--quantization", "unknown"]);
    assert_eq!(unknown.code, EXIT_OK, "{}", unknown.err);
    check!(unknown.out.contains("cloud-c/fp8"), "{}", unknown.out);
    check!(unknown.out.contains("cloud-d"), "{}", unknown.out);
    check!(!unknown.out.contains("cloud-b"), "{}", unknown.out);

    let fp4 = sandbox.run(["show", ALPHA, "--quantization", "fp4"]);
    assert_eq!(fp4.code, EXIT_OK, "{}", fp4.err);
    check!(fp4.out.contains("cloud-f"), "{}", fp4.out);
    check!(!fp4.out.contains("cloud-e"), "{}", fp4.out);

    let empty = sandbox.run(["show", ALPHA, "--zdr", "off", "--quantization", "bf16"]);
    check_eq!(empty.code, EXIT_OK, "{}", empty.err);
    check!(
        empty
            .out
            .contains("No provider endpoints match --zdr off --quant bf16."),
        "{}",
        empty.out
    );
    check_eq!(
        sandbox.run(["show", ALPHA, "--quantization", "typo"]).code,
        EXIT_USAGE
    );
    check_eq!(server.post_count(), 0);
}

#[test]
fn models_commands_work_without_a_stored_key_and_spend_totals_the_log() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());

    let found = sandbox.run(["models", "find", "beta"]);
    check_eq!(found.code, EXIT_OK, "{}", found.err);
    check!(found.out.contains("test/beta-2"), "{}", found.out);
    check!(found.out.contains("test/beta-3"), "{}", found.out);

    let shown = sandbox.run(["models", "show", ALPHA]);
    check_eq!(shown.code, EXIT_OK, "{}", shown.err);
    check!(shown.out.contains(ALPHA), "{}", shown.out);
    check!(shown.out.contains("2.5"), "{}", shown.out);
    check!(shown.out.contains("mockcloud/fp8"), "{}", shown.out);
    check!(shown.out.contains("othercloud"), "{}", shown.out);
    check_eq!(
        server.requests_to("/models/test/alpha-1/endpoints").len(),
        1
    );

    let empty_list = sandbox.run(["models", "list"]);
    check_eq!(empty_list.code, EXIT_OK, "{}", empty_list.err);
    check!(
        empty_list.out.contains("no saved aliases"),
        "{}",
        empty_list.out
    );

    let saved = sandbox.run(["models", "save", "mine", "test/beta-2"]);
    check_eq!(saved.code, EXIT_OK, "{}", saved.err);
    let listed = sandbox.run(["models", "list"]);
    check_eq!(listed.code, EXIT_OK, "{}", listed.err);
    check!(listed.out.contains("mine -> test/beta-2"), "{}", listed.out);

    for request in server.requests() {
        check!(request.authorization.is_empty(), "{}", request.path);
    }
    check_eq!(server.post_count(), 0);

    sandbox.store_api_key();
    assert_eq!(sandbox.run(ask("question")).code, EXIT_OK);
    let spend = sandbox.run(["spend"]);
    check_eq!(spend.code, EXIT_OK, "{}", spend.err);
    check!(spend.out.contains("0.0042"), "{}", spend.out);
    check_eq!(server.post_count(), 1);
}

#[test]
fn a_silent_stream_hits_the_idle_timeout_and_keeps_the_partial_answer() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_scenario(Scenario::Slow);
    server.set_hold(IDLE_HOLD);
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let started = Instant::now();
    let result = sandbox.run(ask("question"));
    let elapsed = started.elapsed();

    check_eq!(result.code, EXIT_API, "{}", result.err);
    check!(result.err.contains("idle timeout"), "{}", result.err);
    check!(elapsed < IDLE_HOLD, "{elapsed:?}");
    check_eq!(sandbox.only_answer(), "Hello");
    check_eq!(server.generation_count(), 0);
    check_eq!(server.post_count(), 1);
    check_eq!(result_outcome(&sandbox), "error");
    check_eq!(sandbox.records_of("generation").len(), 1);
}

#[test]
fn keepalive_comments_keep_a_quiet_call_alive_past_the_idle_limit() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_scenario(Scenario::Drip);
    server.set_hold(DRIP_HOLD);
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let result = sandbox.run(ask("question"));

    check_eq!(result.code, EXIT_OK, "{}", result.err);
    check_eq!(result.out, "Hello world\n");
    check_eq!(server.post_count(), 1);
}

#[test]
fn reviewer_instructions_are_sent_only_with_role_review() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let review = sandbox.run(["-m", ALPHA, "--role", "review", "Review this plan."]);
    assert_eq!(review.code, EXIT_OK, "{}", review.err);
    check!(
        review
            .err
            .contains("openrouter-cli: asking test/alpha-1 (role review, "),
        "{}",
        review.err
    );
    let reviewed = messages(&server.last_post());
    assert_eq!(reviewed.len(), 2, "{reviewed:?}");
    check_eq!(text_at(&reviewed[0], "role"), "system");
    check!(text_at(&reviewed[0], "content").contains("RETHINK"));
    check_eq!(text_at(&reviewed[1], "content"), "Review this plan.");

    let plain = sandbox.run(["-m", ALPHA, "--role", "plain", "Hi"]);
    assert_eq!(plain.code, EXIT_OK, "{}", plain.err);
    let asked = messages(&server.last_post());
    assert_eq!(asked.len(), 1, "{asked:?}");
    check_eq!(text_at(&asked[0], "content"), "Hi");

    // Extra instructions travel as the system message under either spelling of the option.
    for option in ["--system-prompt", "-s"] {
        assert_eq!(
            sandbox
                .run(["-m", ALPHA, option, "Answer in French.", "Hi"])
                .code,
            EXIT_OK,
            "{option}"
        );
        let prompted = messages(&server.last_post());
        assert_eq!(prompted.len(), 2, "{option}: {prompted:?}");
        check_eq!(text_at(&prompted[0], "role"), "system", "{option}");
        check_eq!(
            text_at(&prompted[0], "content"),
            "Answer in French.",
            "{option}"
        );
    }
    let sent_before = server.post_count();
    check_eq!(
        sandbox.run(["-m", ALPHA, "--system", "x", "Hi"]).code,
        EXIT_USAGE
    );
    check_eq!(server.post_count(), sent_before);
}

#[test]
fn a_long_quiet_start_prints_heartbeats_that_say_no_answer_text_has_arrived() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_scenario(Scenario::Drip);
    server.set_hold(HEARTBEAT_HOLD);
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let result = sandbox.run(ask("question"));

    check_eq!(result.code, EXIT_OK, "{}", result.err);
    check_eq!(result.out, "Hello world\n");
    // The transfer's progress clock is approximate, so the seconds are not pinned.
    let heartbeat = result.err.find("s, no answer text yet | ");
    let answer_started = result.err.find("openrouter-cli: answer started after ");
    let (Some(heartbeat), Some(answer_started)) = (heartbeat, answer_started) else {
        panic!("a progress line is missing:\n{}", result.err);
    };
    check!(heartbeat < answer_started);
    let line = &result.err[heartbeat..answer_started];
    check!(line.contains(" bytes | "), "{line}");
    check!(
        line.contains(" comments | 0 data events | last activity "),
        "{line}"
    );
    check!(!line.contains("last event "), "{line}");
    check!(
        !result.err.contains("waiting for response headers"),
        "{}",
        result.err
    );
    check_eq!(sandbox.only_answer(), "Hello world");
    check_eq!(server.post_count(), 1);
}

#[test]
fn a_provider_named_before_the_answer_is_reported_and_the_role_shows_in_plain_mode() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_scenario(Scenario::ProviderFirst);
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let result = sandbox.run(["-m", ALPHA, "--role", "plain", "question"]);

    check_eq!(result.code, EXIT_OK, "{}", result.err);
    check_eq!(result.out, "Hello world\n");
    check!(
        result
            .err
            .contains("openrouter-cli: asking test/alpha-1 (role plain, "),
        "{}",
        result.err
    );
    let provider = result
        .err
        .find("openrouter-cli: provider reported: MockProvider\n");
    let answer_started = result.err.find("openrouter-cli: answer started after ");
    let (Some(provider), Some(answer_started)) = (provider, answer_started) else {
        panic!("a progress line is missing:\n{}", result.err);
    };
    check!(provider < answer_started);
}

#[test]
fn blank_lines_set_the_answer_apart_when_stdout_and_stderr_share_a_destination() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let result = sandbox.run_with(Launch {
        args: ask("question"),
        merged_output: true,
        ..Launch::default()
    });

    check_eq!(result.code, EXIT_OK, "{}", result.out);
    check!(result.err.is_empty(), "{}", result.err);
    let answer_started = result.out.find("openrouter-cli: answer started after ");
    let answer = result
        .out
        .find("\n\nHello world\n\nopenrouter-cli: answer file: ");
    let (Some(answer_started), Some(answer)) = (answer_started, answer) else {
        panic!("the answer is not set apart:\n{}", result.out);
    };
    // The blank line follows the "answer started" line directly.
    check_eq!(
        result.out[answer_started..]
            .find('\n')
            .map(|offset| answer_started + offset),
        Some(answer)
    );
    check!(!result.out.contains("\n\n\n"), "{}", result.out);
    // The separators go to stderr only, so the saved answer is what the model wrote.
    check_eq!(sandbox.only_answer(), "Hello world");
}

#[test]
fn progress_lines_are_dimmed_on_a_color_stream_and_the_cost_line_is_not() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let result = sandbox.run_with(Launch {
        args: ask("question"),
        extra_env: argv(["CLICOLOR_FORCE=1"]),
        ..Launch::default()
    });

    check_eq!(result.code, EXIT_OK, "{}", result.err);
    check_eq!(result.out, "Hello world\n");
    check!(
        result
            .err
            .contains("\x1b[2mopenrouter-cli: asking test/alpha-1 (role plain, "),
        "{:?}",
        result.err
    );
    check!(
        result
            .err
            .contains("\x1b[2mopenrouter-cli: answer started after "),
        "{:?}",
        result.err
    );
    check!(
        !line_starting(&result.err, "openrouter-cli: answer file: ").is_empty(),
        "{:?}",
        result.err
    );
    check!(
        !line_starting(&result.err, "openrouter-cli: cost $0.0042").is_empty(),
        "{:?}",
        result.err
    );
}

#[test]
fn sigterm_mid_stream_keeps_the_partial_answer_and_the_busy_session_is_refused() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_scenario(Scenario::Gated);
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let mut child = sandbox.spawn(Launch::new(["--session", "busy", "-m", ALPHA, "q"]));
    assert!(child.wait_for_output("Hello"), "{}", child.err());

    let second = sandbox.run(["--session", "busy", "q2"]);
    check_eq!(second.code, EXIT_REFUSED, "{}", second.err);
    check_eq!(server.post_count(), 1);

    child.signal(Signal::SIGTERM);
    let code = child.wait();

    check_eq!(code, EXIT_INTERRUPTED, "{}", child.err());
    check!(child.err().contains("interrupted"), "{}", child.err());
    check_eq!(sandbox.only_answer(), "Hello");
    check_eq!(result_outcome(&sandbox), "interrupted");
    check_eq!(server.generation_count(), 0);
    check_eq!(server.post_count(), 1);
}
