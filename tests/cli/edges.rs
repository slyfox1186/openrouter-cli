//! Edges of the ordinary paths: a stale catalog, interrupted waits, input over budget, hostile
//! metadata, a corrupt cost log, and diagnostics that cannot be written.

use std::ffi::OsStr;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::time::{Duration, Instant};

use nix::fcntl::{FcntlArg, OFlag, fcntl};
use nix::sys::signal::Signal;
use serde_json::{Value, json};

use crate::harness::{
    ALPHA, Checks, EXIT_API, EXIT_CONFIG, EXIT_INTERRUPTED, EXIT_MODEL, EXIT_OK, EXIT_REFUSED,
    HTTP_OK, Launch, Sandbox, argv, ask, check, check_eq, data_reply, file_exists, hold_lock,
    inference_key, read_text, result_outcome, text_at, wait_until, write_text,
};
use crate::mock::{self, MockServer, RecordedRequest, Reply, Scenario};

/// A pipe as (read end, write end), both close-on-exec.
fn pipe_ends() -> (OwnedFd, OwnedFd) {
    let (reader, writer) = std::io::pipe().expect("pipe");
    (reader.into(), writer.into())
}

#[test]
fn models_show_uses_one_catalog_snapshot_and_only_save_persists_aliases() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());

    assert_eq!(sandbox.run(["models", "show", "alpha 1"]).code, EXIT_OK);
    check_eq!(server.requests_to("/models").len(), 1);
    check!(!file_exists(&sandbox.state_dir().join("models.json")));
    assert_eq!(
        sandbox.run(["models", "save", "preferred", ALPHA]).code,
        EXIT_OK
    );
    check!(read_text(&sandbox.state_dir().join("models.json")).contains("preferred"));
}

#[test]
fn a_failed_explicit_model_refresh_reports_the_failure_despite_a_cache() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    assert_eq!(sandbox.run(["models", "find", "alpha"]).code, EXIT_OK);
    server.set_route("/models", |_: &RecordedRequest| Reply {
        status: HTTP_OK,
        body: "invalid-json".to_owned(),
    });

    let result = sandbox.run(["models", "find", "alpha", "--refresh"]);

    check_eq!(result.code, EXIT_API, "{}", result.err);
    check!(result.err.contains("not valid JSON"), "{}", result.err);
}

#[test]
fn a_downloaded_model_list_that_cannot_be_cached_is_used_with_a_warning() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    let cache = sandbox.state_dir().join("catalog.json");
    let find = argv(["models", "find", "alpha", "--refresh"]);

    // Smaller than the catalog and larger than the output, so only the cache write fails.
    let unsaved = sandbox.run_with(Launch {
        args: find.clone(),
        file_size_limit: Some(1024),
        ..Launch::default()
    });

    check_eq!(unsaved.code, EXIT_OK, "{}", unsaved.err);
    check!(unsaved.out.contains(ALPHA), "{}", unsaved.out);
    check!(
        unsaved
            .err
            .contains("using the downloaded model list, but saving it failed: cannot write"),
        "{}",
        unsaved.err
    );
    check!(!file_exists(&cache));

    let saved = sandbox.run(find);
    check_eq!(saved.code, EXIT_OK, "{}", saved.err);
    check!(!saved.err.contains("saving it failed"), "{}", saved.err);
    check!(file_exists(&cache));
}

#[test]
fn interrupted_idle_login_preserves_the_parents_stdin_file_status_flags() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    let (read_end, _write_end) = pipe_ends();
    // A duplicate shares the open file description, so it sees the flags the CLI leaves.
    let parent_read_end = read_end.try_clone().expect("duplicate the read end");
    let flags = fcntl(&parent_read_end, FcntlArg::F_GETFL).expect("F_GETFL");

    let mut child = sandbox.spawn(Launch {
        args: argv(["login"]),
        stdin_descriptor: Some(read_end),
        ..Launch::default()
    });
    wait_until(|| child.err().contains("Paste the code here"));
    assert!(
        child.err().contains("Paste the code here"),
        "{}",
        child.err()
    );
    child.signal(Signal::SIGTERM);

    check_eq!(child.wait(), EXIT_INTERRUPTED, "{}", child.err());
    check_eq!(
        fcntl(&parent_read_end, FcntlArg::F_GETFL).expect("F_GETFL"),
        flags
    );
    check!(server.requests().is_empty(), "{:?}", server.requests());
}

#[test]
fn failed_diagnostic_output_does_not_lose_a_completed_answer_or_its_accounting() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let result = sandbox.run_with(Launch {
        args: ask("question"),
        failed_stderr: true,
        ..Launch::default()
    });

    check_eq!(result.code, EXIT_OK);
    check_eq!(result.out, "Hello world\n");
    check_eq!(sandbox.only_answer(), "Hello world");
    check_eq!(result_outcome(&sandbox), "complete");
    check_eq!(server.post_count(), 1);
}

#[test]
fn interrupted_accounting_has_a_bounded_lock_wait_and_preserves_exit_8() {
    const MAXIMUM_CLEANUP: Duration = Duration::from_secs(4);
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_scenario(Scenario::Gated);
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    let mut child = sandbox.spawn(Launch::new(ask("question")));
    assert!(child.wait_for_output("Hello"), "{}", child.err());
    let lock_path = sandbox.cost_log().with_file_name("costs.lock");
    let _lock = hold_lock(&lock_path, OFlag::O_RDWR);

    let started = Instant::now();
    child.signal(Signal::SIGTERM);

    check_eq!(child.wait(), EXIT_INTERRUPTED, "{}", child.err());
    check!(
        started.elapsed() < MAXIMUM_CLEANUP,
        "{:?}",
        started.elapsed()
    );
    check!(
        child.err().contains("saving the cost record failed"),
        "{}",
        child.err()
    );
    check_eq!(sandbox.only_answer(), "Hello");
    check_eq!(server.post_count(), 1);
}

#[test]
fn stdin_input_over_the_request_budget_refuses_before_a_paid_request() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    sandbox.write_env("OPENROUTER_CLI_MAX_INPUT_BYTES=8\n");

    let result = sandbox.run_with(Launch {
        args: argv(["-m", ALPHA, "--role", "plain", "-"]),
        stdin_text: Some("more than eight bytes".to_owned()),
        ..Launch::default()
    });

    check_eq!(result.code, EXIT_REFUSED, "{}", result.err);
    check_eq!(server.post_count(), 0);
}

#[test]
fn status_neutralizes_terminal_controls_in_provider_metadata() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    server.set_route("/key", |_: &RecordedRequest| {
        let mut data = mock::key_data();
        data["label"] = json!("Caf\u{e9}\x1b[31m\nspoof");
        data_reply(&data)
    });

    let result = sandbox.run(["status"]);

    check_eq!(result.code, EXIT_OK, "{}", result.err);
    check!(result.out.contains("Caf\u{e9}"), "{:?}", result.out);
    check!(!result.out.contains('\x1b'), "{:?}", result.out);
    check!(!result.out.contains("\nspoof"), "{:?}", result.out);
}

#[test]
fn stored_user_and_assistant_history_holding_a_key_shaped_value_is_resent_unchanged() {
    let _checks = Checks::new();
    for index in [0_usize, 1] {
        let server = MockServer::new();
        let sandbox = Sandbox::new(server.port());
        sandbox.store_api_key();
        assert_eq!(
            sandbox
                .run(["--session", "key-history", "-m", ALPHA, "first"])
                .code,
            EXIT_OK,
            "history entry {index}"
        );
        let path = sandbox.state_dir().join("sessions/key-history.json");
        let mut session: Value =
            serde_json::from_str(&read_text(&path)).expect("the session file is JSON");
        session["history"][index]["content"] = json!(mock::fake_key('7'));
        write_text(&path, &session.to_string());

        let result = sandbox.run(["--session", "key-history", "second"]);

        check_eq!(
            result.code,
            EXIT_OK,
            "history entry {index}: {}",
            result.err
        );
        check_eq!(server.post_count(), 2, "history entry {index}");
        let sent = server.last_post()["messages"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(sent.len() > index, "history entry {index}: {sent:?}");
        check_eq!(
            text_at(&sent[index], "content"),
            mock::fake_key('7'),
            "history entry {index}"
        );
    }
}

#[test]
fn both_spend_modes_report_corrupt_rows_without_rejecting_valid_charges() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    assert_eq!(sandbox.run(ask("question")).code, EXIT_OK);
    let saved = read_text(&sandbox.cost_log());
    write_text(&sandbox.cost_log(), &format!("not-json\n{saved}"));

    let spend = sandbox.run(["spend"]);
    check_eq!(spend.code, EXIT_OK, "{}", spend.err);
    check!(
        spend
            .out
            .contains("Corrupt log lines (not valid records, not counted): 1\n"),
        "{}",
        spend.out
    );
    check!(spend.out.contains("0.0042"), "{}", spend.out);

    let resolve = sandbox.run(["spend", "--resolve"]);
    check_eq!(resolve.code, EXIT_OK, "{}", resolve.err);
    check!(
        resolve.err.contains("ignored 1 corrupt cost-log records"),
        "{}",
        resolve.err
    );
    check!(
        resolve
            .out
            .contains("no unresolved calls with a generation id"),
        "{}",
        resolve.out
    );
    check_eq!(read_text(&sandbox.cost_log()), format!("not-json\n{saved}"));
    check_eq!(server.generation_count(), 0);
    check_eq!(server.post_count(), 1);
}

#[test]
fn interrupting_the_pre_send_ledger_lock_preserves_exit_8_and_sends_no_post() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    let lock_path = sandbox.cost_log().with_file_name("costs.lock");
    let _lock = hold_lock(&lock_path, OFlag::O_RDWR | OFlag::O_CREAT);

    let mut child = sandbox.spawn(Launch::new(ask("question")));
    wait_until(|| !sandbox.answer_files().is_empty());
    assert!(!sandbox.answer_files().is_empty(), "{}", child.err());
    child.signal(Signal::SIGTERM);

    check_eq!(child.wait(), EXIT_INTERRUPTED, "{}", child.err());
    check!(
        sandbox.answer_files().is_empty(),
        "{:?}",
        sandbox.answer_files()
    );
    check_eq!(server.post_count(), 0);
}

#[test]
fn known_prompt_overhead_refuses_before_waiting_for_stdin_beyond_the_aggregate_budget() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    sandbox.write_env("OPENROUTER_CLI_MAX_INPUT_BYTES=8\n");
    // The write end stays open, so the CLI would wait forever if it read stdin first.
    let (read_end, _write_end) = pipe_ends();

    let mut child = sandbox.spawn(Launch {
        args: argv([
            "-m",
            ALPHA,
            "--role",
            "plain",
            "-s",
            "larger than the limit",
            "-",
        ]),
        stdin_descriptor: Some(read_end),
        ..Launch::default()
    });
    wait_until(|| child.err().contains("OPENROUTER_CLI_MAX_INPUT_BYTES"));
    assert!(
        child.err().contains("OPENROUTER_CLI_MAX_INPUT_BYTES"),
        "{}",
        child.err()
    );

    check_eq!(child.wait(), EXIT_REFUSED, "{}", child.err());
    check_eq!(server.post_count(), 0);
}

#[test]
fn an_error_keeps_its_exit_code_when_stderr_cannot_be_written() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());

    let result = sandbox.run_with(Launch {
        args: argv(["models", "find", "zzzz-no-such-model"]),
        failed_stderr: true,
        ..Launch::default()
    });

    check_eq!(result.code, EXIT_MODEL);
}

#[test]
fn auth_set_and_logout_finish_their_work_when_stderr_cannot_be_written() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());

    let stored = sandbox.run_with(Launch {
        args: argv(["auth", "set"]),
        stdin_text: Some(format!("{}\n", inference_key())),
        failed_stderr: true,
        ..Launch::default()
    });
    check_eq!(stored.code, EXIT_OK);
    check!(file_exists(&sandbox.api_credential()));

    let removed = sandbox.run_with(Launch {
        args: argv(["logout"]),
        failed_stderr: true,
        ..Launch::default()
    });
    check_eq!(removed.code, EXIT_OK);
    check!(!file_exists(&sandbox.api_credential()));
}

#[test]
fn login_stops_before_reading_a_code_when_the_link_or_the_prompt_cannot_be_written() {
    let _checks = Checks::new();
    for stdout_closed in [true, false] {
        let broken = if stdout_closed { "stdout" } else { "stderr" };
        let server = MockServer::new();
        let sandbox = Sandbox::new(server.port());

        let result = sandbox.run_with(Launch {
            args: argv(["login"]),
            stdin_text: Some("mock-code\n".to_owned()),
            closed_stdout: stdout_closed,
            failed_stderr: !stdout_closed,
            ..Launch::default()
        });

        check_eq!(
            result.code,
            EXIT_CONFIG,
            "broken stream: {broken}: {}",
            result.err
        );
        check!(server.requests().is_empty(), "broken stream: {broken}");
        check!(
            !file_exists(&sandbox.api_credential()),
            "broken stream: {broken}"
        );
    }
}

#[test]
fn saved_state_that_starts_with_a_byte_order_mark_is_still_read() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    assert_eq!(sandbox.run(["group", "add", "coding", ALPHA]).code, EXIT_OK);
    assert_eq!(sandbox.run(["pin", ALPHA, "mockcloud"]).code, EXIT_OK);
    assert_eq!(
        sandbox
            .run(["--session", "marked", "-m", ALPHA, "first"])
            .code,
        EXIT_OK
    );

    // An editor that saves "UTF-8 with BOM" puts these three bytes in front of the text.
    let mark = "\u{feff}";
    let state = sandbox.state_dir();
    let session = state.join("sessions").join("marked.json");
    for file in [
        state.join("groups.json"),
        state.join("providers.json"),
        session,
    ] {
        write_text(&file, &format!("{mark}{}", read_text(&file)));
    }

    let groups = sandbox.run(["group", "list"]);
    check_eq!(groups.code, EXIT_OK, "{}", groups.err);
    check!(
        groups.out.starts_with("coding: test/alpha-1"),
        "{}",
        groups.out
    );
    let listed = sandbox.run(["list"]);
    check_eq!(listed.code, EXIT_OK, "{}", listed.err);
    check!(listed.out.contains("mockcloud"), "{}", listed.out);
    let resumed = sandbox.run(["--session", "marked", "second"]);
    check_eq!(resumed.code, EXIT_OK, "{}", resumed.err);
}

#[test]
fn a_state_directory_whose_name_is_not_text_is_used_exactly_as_named() {
    let _checks = Checks::new();
    let server = MockServer::new();
    // This layout keeps the key under the project directory, so only the cost log moves.
    let sandbox = Sandbox::legacy(server.port());
    sandbox.store_api_key();
    let odd_root = sandbox.home().join(OsStr::from_bytes(b"st\xffate"));
    // The same name with the odd byte replaced, where a lossy reading would write instead.
    let repaired_root = sandbox.home().join("st\u{fffd}ate");

    let result = sandbox.run_with(Launch {
        args: ask("question"),
        raw_env: vec![(
            "XDG_STATE_HOME".to_owned(),
            odd_root.clone().into_os_string(),
        )],
        ..Launch::default()
    });

    check_eq!(result.code, EXIT_OK, "{}", result.err);
    check!(file_exists(
        &odd_root.join("openrouter-cli").join("costs.jsonl")
    ));
    check!(!file_exists(&repaired_root));
}
