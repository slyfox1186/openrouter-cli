//! Saved groups of models, asking a group at once, group sessions, and failures around a call.

use std::thread;
use std::time::{Duration, Instant};

use nix::sys::signal::Signal;

use crate::harness::{
    ALPHA, Checks, EXIT_API, EXIT_INTERRUPTED, EXIT_MODEL, EXIT_OK, EXIT_REFUSED, EXIT_USAGE,
    HTTP_OK, HTTP_SERVER_ERROR, IDLE_HOLD, IDLE_TIMEOUT_SECONDS, Launch, Sandbox, argv, ask,
    asked_for_endpoints, at, check, check_eq, file_exists, last_user_text, make_private_dir,
    member_block, only_of, posted_models, read_text, result_outcome, text_at, wait_until,
    write_text,
};
use crate::mock::{MockServer, RecordedRequest, Reply, Scenario};

const HTTP_BAD_REQUEST: u16 = 400;
const HTTP_UNAVAILABLE: u16 = 503;
/// Long enough for both members to be waiting on their streams before the interrupt.
const SETTLE: Duration = Duration::from_millis(300);

#[test]
fn group_members_show_reasoning_by_default_and_respect_the_opt_out() {
    let server = MockServer::new();
    server.set_scenario(Scenario::ReasoningGated);
    server.release_gate();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    let members = format!("{ALPHA},test/beta-2");
    assert_eq!(sandbox.run(["group", "add", "g", &members]).code, EXIT_OK);

    let result = sandbox.run(["-g", "g", "q"]);

    assert_eq!(result.code, EXIT_OK, "{}", result.err);
    assert!(
        result.err.contains("[test/alpha-1] Think carefully"),
        "{}",
        result.err
    );
    assert!(!result.out.contains("Think carefully"));

    let hidden = sandbox.run(["-g", "g", "--hide-reasoning", "q"]);
    assert_eq!(hidden.code, EXIT_OK, "{}", hidden.err);
    assert!(!hidden.err.contains("Think"));
    assert!(!hidden.err.contains("carefully"));
    assert!(!hidden.out.contains("Think carefully"));
    let exclusions: Vec<_> = server
        .posts()
        .iter()
        .filter(|body| body["model"] == ALPHA)
        .map(|body| body["reasoning"]["exclude"].as_bool())
        .collect();
    assert_eq!(exclusions, [Some(false), Some(true)]);
}

#[test]
fn group_add_list_and_remove_edit_saved_groups() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());

    let empty = sandbox.run(["group", "list"]);
    check!(empty.out.starts_with("no groups yet"), "{}", empty.out);
    let added = sandbox.run(["group", "add", "Coding", "test/alpha-1, test/beta-2:mc"]);
    check_eq!(added.code, EXIT_OK, "{}", added.err);
    check_eq!(
        added.out,
        "group coding: test/alpha-1, test/beta-2:mc\n",
        "{}",
        added.err
    );
    check_eq!(
        sandbox.run(["group", "add", "coding", "beta 3"]).code,
        EXIT_OK,
        "{}",
        added.err
    );
    let listed = sandbox.run(["group", "list"]);
    check!(
        listed
            .out
            .starts_with("coding: test/alpha-1, test/beta-2:mc, beta 3 (saved "),
        "{}",
        listed.out
    );
    let aliases = sandbox.run(["list"]);
    check!(
        aliases
            .out
            .contains("Groups: see openrouter-cli group list"),
        "{}",
        aliases.out
    );

    let groups_file = sandbox.state_dir().join("groups.json");
    let before = read_text(&groups_file);
    check_eq!(
        sandbox
            .run(["group", "add", "coding", "no-such-model-anywhere"])
            .code,
        EXIT_MODEL,
        "{}",
        added.err
    );
    check_eq!(
        sandbox.run(["group", "add", "coding", "test/alpha-1"]).code,
        EXIT_USAGE,
        "{}",
        added.err
    );
    assert_eq!(
        sandbox.run(["save", "first", ALPHA]).code,
        EXIT_OK,
        "{}",
        added.err
    );
    let duplicate = sandbox.run(["group", "add", "coding", "first"]);
    check_eq!(duplicate.code, EXIT_USAGE, "{}", duplicate.err);
    check!(
        duplicate.err.contains("are both test/alpha-1"),
        "{}",
        duplicate.err
    );
    check_eq!(
        sandbox.run(["group", "add", "coding", "a,,b"]).code,
        EXIT_USAGE,
        "{}",
        added.err
    );
    check_eq!(
        sandbox.run(["group", "add", "!!", ALPHA]).code,
        EXIT_USAGE,
        "{}",
        added.err
    );
    check_eq!(read_text(&groups_file), before, "{}", added.err);

    check_eq!(
        sandbox
            .run(["group", "remove", "coding", "test/alpha-1"])
            .out,
        "group coding: test/beta-2:mc, beta 3\n",
        "{}",
        added.err
    );
    check_eq!(
        sandbox
            .run(["group", "remove", "coding", "test/alpha-1"])
            .code,
        EXIT_MODEL,
        "{}",
        added.err
    );
    check_eq!(
        sandbox.run(["group", "remove", "nothing"]).code,
        EXIT_MODEL,
        "{}",
        added.err
    );
    check_eq!(
        sandbox.run(["group", "remove", "coding"]).out,
        "removed group coding\n",
        "{}",
        added.err
    );
    let emptied = sandbox.run(["group", "list"]);
    check!(emptied.out.starts_with("no groups yet"), "{}", emptied.out);
}

#[test]
fn a_group_holds_at_most_eight_models_and_a_retired_member_is_removable_offline() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    make_private_dir(&sandbox.state_dir());
    write_text(
        &sandbox.state_dir().join("groups.json"),
        concat!(
            r#"{"groups": {"g": {"members": ["test/gone", "b", "c", "d", "e", "f", "g", "h"],"#,
            r#" "saved": "t"}}}"#
        ),
    );
    check_eq!(sandbox.run(["group", "add", "g", ALPHA]).code, EXIT_USAGE);
    server.set_route("/models", |_: &RecordedRequest| Reply {
        status: HTTP_SERVER_ERROR,
        body: "{}".to_owned(),
    });
    let removed = sandbox.run(["group", "remove", "g", "test/gone"]);
    check_eq!(removed.code, EXIT_OK, "{}", removed.err);
    check_eq!(removed.out, "group g: b, c, d, e, f, g, h\n");
}

#[test]
fn g_asks_every_member_at_once_each_with_its_own_model_and_provider() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.hold_until_posts(2);
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    assert_eq!(
        sandbox
            .run(["group", "add", "coding", "test/alpha-1:mockcloud,Beta 2"])
            .code,
        EXIT_OK
    );
    assert_eq!(sandbox.run(["pin", "test/beta-2", "pinned"]).code, EXIT_OK);

    let asked = sandbox.run(["-g", "coding", "--role", "review", "Review this"]);
    check_eq!(asked.code, EXIT_OK, "{}", asked.err);
    check_eq!(
        posted_models(&server),
        ["test/alpha-1", "test/beta-2"],
        "{}",
        asked.err
    );
    for body in server.posts() {
        let model = text_at(&body, "model");
        let expected = if model == "test/alpha-1" {
            r#"["mockcloud"]"#
        } else {
            r#"["pinned"]"#
        };
        check_eq!(only_of(&body), expected, "{}\n{model}", asked.err);
        check!(
            last_user_text(&body).contains("Review this"),
            "{}\n{model}",
            asked.err
        );
    }
    check!(
        asked.out.contains(&format!(
            "{}Hello world\n",
            member_block("test/alpha-1:mockcloud", ALPHA)
        )),
        "{}",
        asked.out
    );
    check!(
        asked.out.contains(&format!(
            "{}Hello world\n",
            member_block("Beta 2", "test/beta-2")
        )),
        "{}",
        asked.out
    );
    check!(
        asked
            .err
            .contains("openrouter-cli: group coding: asking 2 members (one billed call each)\n"),
        "{}",
        asked.err
    );
    for member in ["test/alpha-1:mockcloud", "Beta 2"] {
        let opened = format!("[{member}] openrouter-cli: HTTP 200, event stream opened\n");
        check_eq!(asked.err.matches(&opened).count(), 1, "{}", asked.err);
    }
    check!(
        asked.err.contains("[Beta 2] openrouter-cli: cost "),
        "{}",
        asked.err
    );
    check!(
        asked
            .err
            .contains("[test/alpha-1:mockcloud] openrouter-cli: asking test/alpha-1"),
        "{}",
        asked.err
    );
    check!(
        asked
            .err
            .contains("group coding: Beta 2 (test/beta-2): complete\n"),
        "{}",
        asked.err
    );
    check!(
        asked
            .err
            .contains("group coding: test/alpha-1:mockcloud (test/alpha-1): complete\n"),
        "{}",
        asked.err
    );
    check!(
        asked
            .err
            .ends_with("group coding: 2 complete, 0 incomplete, 0 failed\n"),
        "{}",
        asked.err
    );
    check_eq!(sandbox.records_of("pending").len(), 2, "{}", asked.err);
    check_eq!(sandbox.answer_files().len(), 2, "{}", asked.err);
    check!(!asked_for_endpoints(&server), "{}", asked.err);
}

#[test]
fn file_patterns_send_identical_attachment_text_in_single_and_group_sessions() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    assert_eq!(
        sandbox
            .run(["group", "add", "pair", "test/alpha-1,test/beta-2"])
            .code,
        EXIT_OK
    );
    let first = sandbox.work().join("a one.txt");
    let second = sandbox.work().join("z.txt");
    let pattern = sandbox.work().join("*.txt").display().to_string();
    write_text(&first, "first line\nsecond line\n");
    write_text(&second, &"z".repeat(160_000));
    let mut explicit_files = argv(["-m", ALPHA, "-f"]);
    explicit_files.push(first.display().to_string());
    for index in 0..40 {
        let path = sandbox.work().join(format!("middle{index:02}.txt"));
        write_text(&path, &index.to_string());
        explicit_files.push("-f".to_owned());
        explicit_files.push(path.display().to_string());
    }
    explicit_files.push("-f".to_owned());
    explicit_files.push(second.display().to_string());
    explicit_files.push("-".to_owned());
    let explicit = sandbox.run_with(Launch {
        args: explicit_files,
        stdin_text: Some("-".to_owned()),
        ..Launch::default()
    });
    assert_eq!(explicit.code, EXIT_OK, "{}", explicit.err);
    let expected = last_user_text(&server.last_post());
    assert!(
        expected.starts_with(&format!("-\n\nFile: {}", first.display())),
        "{}",
        &expected[..expected.len().min(200)]
    );
    assert!(expected.contains("2 | second line"));
    let patterned = sandbox.run_with(Launch {
        args: argv(["-m", ALPHA, "--file", pattern.as_str(), "-"]),
        stdin_text: Some("-".to_owned()),
        ..Launch::default()
    });
    assert_eq!(patterned.code, EXIT_OK, "{}", patterned.err);
    check!(last_user_text(&server.last_post()) == expected);
    let grouped = sandbox.run_with(Launch {
        args: argv([
            "-g",
            "pair",
            "--session",
            "files",
            "-f",
            pattern.as_str(),
            "-",
        ]),
        stdin_text: Some("-".to_owned()),
        ..Launch::default()
    });
    assert_eq!(grouped.code, EXIT_OK, "{}", grouped.err);
    let posts = server.posts();
    assert_eq!(posts.len(), 4);
    check!(last_user_text(&posts[2]) == expected);
    check!(last_user_text(&posts[3]) == expected);
    write_text(&first, "edited after round one");
    let next = sandbox.run(["-g", "pair", "--session", "files", "next question"]);
    assert_eq!(next.code, EXIT_OK, "{}", next.err);
    let rounds = server.posts();
    assert_eq!(rounds.len(), 6);
    for body in &rounds[rounds.len() - 2..] {
        let messages = at(body, "messages")
            .as_array()
            .expect("messages is an array");
        check!(text_at(&messages[messages.len() - 3], "content") == expected);
        check_eq!(last_user_text(body), "next question");
    }
}

#[test]
fn file_pattern_errors_stop_a_group_before_requests_or_a_session_marker() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    assert_eq!(
        sandbox
            .run(["group", "add", "pair", "test/alpha-1,test/beta-2"])
            .code,
        EXIT_OK
    );
    let file = sandbox.work().join("example.txt");
    let pattern = sandbox.work().join("*.txt").display().to_string();
    let args = argv([
        "-g",
        "pair",
        "--session",
        "files",
        "-f",
        pattern.as_str(),
        "q",
    ]);
    check_eq!(sandbox.run(args.clone()).code, EXIT_USAGE);
    write_text(&file, "\0");
    check_eq!(sandbox.run(args.clone()).code, EXIT_REFUSED);
    write_text(&file, "small");
    sandbox.write_env("OPENROUTER_CLI_MAX_INPUT_BYTES=16\n");
    check_eq!(sandbox.run(args.clone()).code, EXIT_REFUSED);
    sandbox.write_env("OPENROUTER_CLI_MAX_INPUT_BYTES=256\n");
    let query_at = args.len() - 1;
    let mut oversized = args.clone();
    oversized.insert(query_at, "x".repeat(250));
    oversized.insert(query_at, "-s".to_owned());
    check_eq!(sandbox.run(oversized).code, EXIT_REFUSED);
    let mut empty_query = args;
    empty_query[query_at] = "-".to_owned();
    let empty = sandbox.run_with(Launch {
        args: empty_query,
        stdin_text: Some(String::new()),
        ..Launch::default()
    });
    check_eq!(empty.code, EXIT_USAGE, "{}", empty.err);
    check_eq!(server.post_count(), 0);
    check!(!file_exists(
        &sandbox
            .state_dir()
            .join("group-sessions")
            .join("files.json")
    ));
}

#[test]
fn a_group_question_read_from_stdin_reaches_every_member() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    assert_eq!(
        sandbox
            .run(["group", "add", "pair", "test/alpha-1,test/beta-2"])
            .code,
        EXIT_OK
    );
    let big = "q".repeat(200_000);
    let asked = sandbox.run_with(Launch {
        args: argv([
            "--query=-",
            "-g",
            "pair",
            "--service-tier",
            "flex",
            "-Q",
            "fp8",
        ]),
        stdin_text: Some(big.clone()),
        ..Launch::default()
    });
    check_eq!(asked.code, EXIT_OK, "{}", asked.err);
    assert_eq!(server.posts().len(), 2, "{}", asked.err);
    for body in server.posts() {
        check!(last_user_text(&body) == big, "{}", asked.err);
        assert_eq!(body["provider"]["quantizations"][0], "fp8");
        assert_eq!(body["service_tier"], "flex");
    }
}

#[test]
fn one_member_failing_leaves_the_others_answers_and_sets_the_exit_code() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_model_scenario("test/beta-2", Scenario::HttpError);
    server.set_model_scenario("test/beta-3", Scenario::LengthEmpty);
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    assert_eq!(
        sandbox
            .run(["group", "add", "g", "test/alpha-1,test/beta-2,test/beta-3"])
            .code,
        EXIT_OK
    );

    let asked = sandbox.run(["-g", "g", "q"]);
    check_eq!(asked.code, EXIT_API, "{}", asked.err);
    check!(
        asked
            .out
            .contains("===== test/alpha-1 =====\nHello world\n"),
        "{}",
        asked.out
    );
    check!(!asked.out.contains("(test/alpha-1)"), "{}", asked.out);
    check!(
        asked.err.contains("group g: test/beta-2: failed (exit 5)"),
        "{}",
        asked.err
    );
    check!(
        asked
            .err
            .contains("group g: test/beta-3: incomplete (exit 6"),
        "{}",
        asked.err
    );
    check!(
        asked
            .err
            .contains("group g: 1 complete, 1 incomplete, 1 failed"),
        "{}",
        asked.err
    );
    check_eq!(server.post_count(), 3);
    let spend = sandbox.run(["spend"]);
    check_eq!(spend.code, EXIT_OK, "{}", spend.err);
}

#[test]
fn group_problems_found_before_sending_make_no_request() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    assert_eq!(
        sandbox
            .run(["group", "add", "g", "test/alpha-1,anthropic/claude-test"])
            .code,
        EXIT_OK
    );
    assert_eq!(
        sandbox
            .run(["group", "add", "tagged", "test/alpha-1:mc"])
            .code,
        EXIT_OK
    );

    check_eq!(sandbox.run(["-g", "g", "-m", ALPHA, "q"]).code, EXIT_USAGE);
    check_eq!(sandbox.run(["-g", "g", "-p", "x", "q"]).code, EXIT_USAGE);
    check_eq!(sandbox.run(["-g", "missing", "q"]).code, EXIT_MODEL);
    let tagged = sandbox.run(["-g", "tagged", "--any-provider", "q"]);
    check_eq!(tagged.code, EXIT_USAGE, "{}", tagged.err);
    check!(tagged.err.contains("test/alpha-1:mc"), "{}", tagged.err);
    // anthropic/claude-test must reason, so -e none fails its dry run before anyone is asked.
    let effort = sandbox.run(["-g", "g", "-e", "none", "q"]);
    check!(effort.code != EXIT_OK, "{}", effort.err);
    check!(
        effort.err.contains("group member anthropic/claude-test"),
        "{}",
        effort.err
    );

    // The catalog drops a member after it was added.
    server.set_route("/models", |_: &RecordedRequest| Reply {
        status: HTTP_OK,
        body: r#"{"data":[{"id":"test/beta-2","name":"Beta 2"}]}"#.to_owned(),
    });
    assert_eq!(sandbox.run(["find", "beta", "--refresh"]).code, EXIT_OK);
    check_eq!(sandbox.run(["-g", "g", "q"]).code, EXIT_MODEL);
    check_eq!(server.post_count(), 0);
}

#[test]
fn an_interrupt_sent_only_to_the_group_parent_reaches_every_member() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_scenario(Scenario::Gated);
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    assert_eq!(
        sandbox
            .run(["group", "add", "pair", "test/alpha-1,test/beta-2"])
            .code,
        EXIT_OK
    );

    let mut child = sandbox.spawn(Launch::new(["-g", "pair", "q"]));
    wait_until(|| server.post_count() >= 2);
    assert_eq!(server.post_count(), 2, "{}", child.err());
    thread::sleep(SETTLE);
    child.signal(Signal::SIGINT);
    let code = child.wait();
    server.release_gate();
    check_eq!(code, EXIT_INTERRUPTED, "{}", child.err());
    check!(
        child.err().contains("interrupted (exit 8)"),
        "{}",
        child.err()
    );
    check!(child.out().contains("Hello"), "{}", child.out());
}

#[test]
fn a_group_conversation_keeps_one_history_per_member_and_refuses_new_members() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    assert_eq!(
        sandbox
            .run(["group", "add", "pair", "test/alpha-1,test/beta-2"])
            .code,
        EXIT_OK
    );

    let first = sandbox.run([
        "-g",
        "pair",
        "--session",
        "plan",
        "--role",
        "review",
        "round one",
    ]);
    check_eq!(first.code, EXIT_OK, "{}", first.err);
    check!(
        file_exists(&sandbox.state_dir().join("group-sessions").join("plan.json")),
        "{}",
        first.err
    );
    let second = sandbox.run(["-g", "pair", "--session", "plan", "round two"]);
    check_eq!(second.code, EXIT_OK, "{}\n{}", first.err, second.err);
    for body in server.posts() {
        if last_user_text(&body) == "round two" {
            let sent = at(&body, "messages").as_array().map_or(0, Vec::len);
            check_eq!(sent, 4, "{}\n{}", first.err, second.err);
        }
    }
    check_eq!(
        sandbox
            .run([
                "-g",
                "pair",
                "--session",
                "plan",
                "--role",
                "review",
                "again"
            ])
            .code,
        EXIT_USAGE,
        "{}\n{}",
        first.err,
        second.err
    );

    assert_eq!(
        sandbox.run(["group", "add", "pair", "test/beta-3"]).code,
        EXIT_OK,
        "{}\n{}",
        first.err,
        second.err
    );
    let added = sandbox.run(["-g", "pair", "--session", "plan", "round three"]);
    check_eq!(added.code, EXIT_USAGE, "{}", added.err);
    check!(
        added
            .err
            .contains("member test/beta-3 was not in this conversation's first round"),
        "{}",
        added.err
    );

    // An ordinary session named like the marker is unaffected by it.
    check_eq!(
        sandbox
            .run(["--session", "plan.group", "-m", ALPHA, "q"])
            .code,
        EXIT_OK
    );
    check_eq!(server.post_count(), 5);
}

#[test]
fn help_version_and_usage_errors_exit_normally_when_stdout_is_closed() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    for args in [["--help"], ["--version"], ["-v"]] {
        let result = sandbox.run_with(Launch {
            closed_stdout: true,
            ..Launch::new(args)
        });
        check_eq!(result.code, EXIT_OK, "{args:?}: {}", result.err);
    }
    let usage = sandbox.run_with(Launch {
        closed_stdout: true,
        ..Launch::new(["--no-such-option"])
    });
    check_eq!(usage.code, EXIT_USAGE, "{}", usage.err);
}

#[test]
fn an_explicitly_empty_member_list_never_removes_the_whole_group() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    assert_eq!(
        sandbox
            .run(["group", "add", "coding", "test/alpha-1,test/beta-2"])
            .code,
        EXIT_OK
    );
    let groups_file = sandbox.state_dir().join("groups.json");
    let before = read_text(&groups_file);
    for list in ["", "  ", ","] {
        check_eq!(
            sandbox.run(["group", "remove", "coding", list]).code,
            EXIT_USAGE,
            "{list:?}"
        );
        check_eq!(read_text(&groups_file), before, "{list:?}");
    }
}

#[test]
fn an_empty_session_or_g_value_is_refused_before_anything_is_sent() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    check_eq!(
        sandbox.run(["--session", "", "-m", ALPHA, "q"]).code,
        EXIT_USAGE
    );
    check_eq!(sandbox.run(["-g", "", "-m", ALPHA, "q"]).code, EXIT_USAGE);
    check_eq!(server.post_count(), 0);
}

#[test]
fn a_malformed_p_tag_is_refused_before_anything_is_sent() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    let result = sandbox.run(["-m", ALPHA, "-p", "a b", "q"]);
    check_eq!(result.code, EXIT_USAGE, "{}", result.err);
    check!(
        result.err.contains("is not a provider tag"),
        "{}",
        result.err
    );
    check_eq!(server.post_count(), 0);
}

#[test]
fn a_non_json_rejection_is_judged_by_its_http_status() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_route("/chat/completions", |_: &RecordedRequest| Reply {
        status: HTTP_UNAVAILABLE,
        body: "<html>Service Unavailable</html>".to_owned(),
    });
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    let result = sandbox.run(ask("question"));
    check_eq!(result.code, EXIT_API, "{}", result.err);
    check!(result.err.contains("HTTP 503"), "{}", result.err);
    check!(
        result.err.contains("`openrouter-cli show MODEL`"),
        "{}",
        result.err
    );
    check_eq!(server.post_count(), 1);
}

#[test]
fn a_finished_answer_ends_the_transfer_even_when_the_server_keeps_it_open() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_scenario(Scenario::HoldAfterDone);
    server.set_hold(IDLE_HOLD);
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    let started = Instant::now();
    let result = sandbox.run(["-m", ALPHA, "--session", "held", "question"]);
    let elapsed = started.elapsed();
    check_eq!(result.code, EXIT_OK, "{}", result.err);
    check!(
        elapsed < Duration::from_secs(IDLE_TIMEOUT_SECONDS),
        "{elapsed:?}\n{}",
        result.err
    );
    check_eq!(sandbox.only_answer(), "Hello world", "{}", result.err);
    check_eq!(result_outcome(&sandbox), "complete", "{}", result.err);
    check_eq!(server.post_count(), 1, "{}", result.err);
}

#[test]
fn a_session_name_started_by_one_group_cannot_be_used_by_another() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    assert_eq!(sandbox.run(["group", "add", "first", ALPHA]).code, EXIT_OK);
    assert_eq!(sandbox.run(["group", "add", "second", ALPHA]).code, EXIT_OK);
    assert_eq!(
        sandbox
            .run(["-g", "first", "--session", "shared", "q1"])
            .code,
        EXIT_OK
    );
    let posts = server.post_count();
    let other = sandbox.run(["-g", "second", "--session", "shared", "q2"]);
    check_eq!(other.code, EXIT_USAGE, "{}", other.err);
    check!(
        other.err.contains("session shared belongs to group first"),
        "{}",
        other.err
    );
    check_eq!(server.post_count(), posts);
    check_eq!(
        sandbox
            .run(["-g", "first", "--session", "shared", "q3"])
            .code,
        EXIT_OK
    );
}

#[test]
fn a_failed_cost_lookup_says_why_and_points_at_spend_resolve() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_scenario(Scenario::SuccessNoCost);
    server.set_route("/generation", |_: &RecordedRequest| Reply {
        status: HTTP_BAD_REQUEST,
        body: r#"{"error":{"code":400,"message":"Bad id"}}"#.to_owned(),
    });
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    let result = sandbox.run(ask("question"));
    check_eq!(result.code, EXIT_OK, "{}", result.err);
    check!(
        result.err.contains("cost lookup failed: HTTP 400: Bad id"),
        "{}",
        result.err
    );
    check!(
        result.err.contains("`openrouter-cli spend --resolve`"),
        "{}",
        result.err
    );
}
