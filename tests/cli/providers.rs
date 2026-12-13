//! Pricing logged calls afterwards, providers given with the model, and saved providers.

use std::fs;
use std::io::ErrorKind;

use crate::harness::{
    ALPHA, Checks, EXIT_CONFIG, EXIT_MODEL, EXIT_OK, EXIT_USAGE, HTTP_OK, HTTP_SERVER_ERROR,
    Launch, Sandbox, argv, ask, asked_for_endpoints, at, check, check_eq, log_unpriced_call,
    only_of, text_at, write_text,
};
use crate::mock::{MockServer, RecordedRequest, Reply};

// Each printed row is about 56 bytes, so 200 rows fill a pipe's output buffer (4096 or 8192
// bytes) long before the last lookup; a failing write there must not abandon the rest.
#[test]
fn spend_resolve_prices_every_call_when_stdout_is_closed() {
    const CALLS: usize = 200;
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_route("/generation", |_: &RecordedRequest| Reply {
        status: HTTP_OK,
        body: concat!(
            r#"{"data":{"total_cost":0.0123,"provider_name":"MockProvider","#,
            r#""model":"test/alpha-1"}}"#
        )
        .to_owned(),
    });
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    for index in 0..CALLS {
        log_unpriced_call(&sandbox, &format!("{index:032x}"), &format!("gen-{index}"));
    }

    let result = sandbox.run_with(Launch {
        args: argv(["spend", "--resolve"]),
        closed_stdout: true,
        ..Launch::default()
    });

    check_eq!(result.code, EXIT_OK, "{}", result.err);
    check_eq!(sandbox.records_of("resolved").len(), CALLS);
    check_eq!(server.generation_count(), CALLS);
    check_eq!(server.post_count(), 0);
}

#[test]
fn m_model_tag_sends_that_model_with_only_that_provider() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let tagged = sandbox.run(["-m", "test/alpha-1:mockcloud/fp8", "question"]);
    check_eq!(tagged.code, EXIT_OK, "{}", tagged.err);
    check_eq!(
        text_at(&server.last_post(), "model"),
        "test/alpha-1",
        "{}",
        tagged.err
    );
    check_eq!(
        only_of(&server.last_post()),
        r#"["mockcloud/fp8"]"#,
        "{}",
        tagged.err
    );
    check!(
        tagged
            .err
            .contains("requested providers mockcloud/fp8 (from -m)"),
        "{}",
        tagged.err
    );
    check!(!asked_for_endpoints(&server), "{}", tagged.err);
    let pending = sandbox.records_of("pending");
    assert!(!pending.is_empty(), "{}", tagged.err);
    check_eq!(
        text_at(&pending[pending.len() - 1], "requested_model"),
        "test/alpha-1:mockcloud/fp8",
        "{}",
        tagged.err
    );

    assert_eq!(
        sandbox.run(["save", "rev", ALPHA]).code,
        EXIT_OK,
        "{}",
        tagged.err
    );
    check_eq!(
        sandbox.run(["-m", "rev:other", "q"]).code,
        EXIT_OK,
        "{}",
        tagged.err
    );
    check_eq!(
        only_of(&server.last_post()),
        r#"["other"]"#,
        "{}",
        tagged.err
    );
    check_eq!(
        sandbox.run(["-m", "test/alpha-1:futureword", "q"]).code,
        EXIT_OK,
        "{}",
        tagged.err
    );
    check_eq!(
        only_of(&server.last_post()),
        r#"["futureword"]"#,
        "{}",
        tagged.err
    );
    check_eq!(server.post_count(), 3, "{}", tagged.err);

    check_eq!(
        sandbox.run(["-m", "test/alpha-1:", "q"]).code,
        EXIT_USAGE,
        "{}",
        tagged.err
    );
    let variant = sandbox.run(["-m", "test/alpha-1:nitro", "q"]);
    check_eq!(variant.code, EXIT_MODEL, "{}", variant.err);
    check!(
        variant
            .err
            .contains("variants such as :nitro are not supported"),
        "{}",
        variant.err
    );
    check_eq!(
        sandbox.run(["-m", "test/alpha-1:a", "-p", "b", "q"]).code,
        EXIT_USAGE,
        "{}",
        tagged.err
    );
    check_eq!(
        sandbox
            .run(["-m", "test/alpha-1:a", "--any-provider", "q"])
            .code,
        EXIT_USAGE,
        "{}",
        tagged.err
    );
    check_eq!(server.post_count(), 3, "{}", tagged.err);
}

#[test]
fn a_pinned_provider_applies_until_a_question_names_its_own_or_skips_it() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let pinned = sandbox.run(["pin", ALPHA, "mockcloud", "other/fp8", "mockcloud"]);
    check_eq!(pinned.code, EXIT_OK, "{}", pinned.err);
    check_eq!(
        pinned.out,
        "saved providers mockcloud, other/fp8 for test/alpha-1\n",
        "{}",
        pinned.err
    );

    check_eq!(sandbox.run(ask("q1")).code, EXIT_OK, "{}", pinned.err);
    check_eq!(
        only_of(&server.last_post()),
        r#"["mockcloud","other/fp8"]"#,
        "{}",
        pinned.err
    );
    let saved = sandbox.run(ask("q1"));
    check!(
        saved.err.contains("providers mockcloud,other/fp8 (saved)"),
        "{}",
        saved.err
    );

    check_eq!(
        sandbox.run(["-m", ALPHA, "-p", "solo", "q2"]).code,
        EXIT_OK,
        "{}",
        pinned.err
    );
    check_eq!(
        only_of(&server.last_post()),
        r#"["solo"]"#,
        "{}",
        pinned.err
    );
    check_eq!(
        sandbox.run(["-m", "test/alpha-1:inline", "q3"]).code,
        EXIT_OK,
        "{}",
        pinned.err
    );
    check_eq!(
        only_of(&server.last_post()),
        r#"["inline"]"#,
        "{}",
        pinned.err
    );

    let any = sandbox.run(["-m", ALPHA, "--any-provider", "q4"]);
    check_eq!(any.code, EXIT_OK, "{}", any.err);
    check!(any.err.contains("providers any"), "{}", any.err);
    let any_post = server.last_post();
    let provider = at(&any_post, "provider");
    check!(provider.get("only").is_none(), "{provider}");
    check_eq!(at(provider, "zdr").as_bool(), Some(true));
    check_eq!(text_at(provider, "data_collection"), "deny");
    check_eq!(at(provider, "require_parameters").as_bool(), Some(true));
    check_eq!(
        sandbox
            .run(["-m", ALPHA, "--any-provider", "-p", "x", "q"])
            .code,
        EXIT_USAGE,
        "{}",
        pinned.err
    );

    check_eq!(sandbox.run(ask("q5")).code, EXIT_OK, "{}", pinned.err);
    check_eq!(
        only_of(&server.last_post()),
        r#"["mockcloud","other/fp8"]"#,
        "{}",
        pinned.err
    );
    check!(!asked_for_endpoints(&server), "{}", pinned.err);

    let replaced = sandbox.run(["models", "pin", "alpha 1", "solo"]);
    check_eq!(replaced.code, EXIT_OK, "{}", replaced.err);
    check_eq!(
        replaced.out,
        "saved provider solo for test/alpha-1\nreplaced mockcloud, other/fp8\n",
        "{}",
        replaced.err
    );
    for bad in ["a b", "a:b", ""] {
        check_eq!(sandbox.run(["pin", ALPHA, bad]).code, EXIT_USAGE, "{bad:?}");
    }
    let listed = sandbox.run(["list"]);
    check!(
        listed.out.contains("test/alpha-1: solo (saved "),
        "{}",
        listed.out
    );
}

#[test]
fn unpin_clears_a_saved_provider_even_for_a_model_that_left_the_catalog() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());

    check_eq!(sandbox.run(["pin", ALPHA, "mockcloud"]).code, EXIT_OK);
    let removed = sandbox.run(["unpin", "alpha 1"]);
    check_eq!(removed.code, EXIT_OK, "{}", removed.err);
    check_eq!(
        removed.out,
        "removed saved provider mockcloud for test/alpha-1\n"
    );
    let none = sandbox.run(["models", "unpin", ALPHA]);
    check_eq!(none.code, EXIT_MODEL, "{}", none.err);
    check!(
        none.err.contains("no saved provider for test/alpha-1"),
        "{}",
        none.err
    );

    // An alias whose target retired falls through to the live model, the way pin resolves it.
    write_text(
        &sandbox.state_dir().join("models.json"),
        r#"{"aliases": {"alpha-1": {"model_id": "test/retired", "saved": "t"}}}"#,
    );
    write_text(
        &sandbox.state_dir().join("providers.json"),
        concat!(
            r#"{"providers": {"test/retired": {"tags": ["old"], "saved": "t"},"#,
            r#" "test/alpha-1": {"tags": ["live"], "saved": "t"}}}"#
        ),
    );
    let through_alias = sandbox.run(["unpin", "alpha-1"]);
    check_eq!(through_alias.code, EXIT_OK, "{}", through_alias.err);
    check_eq!(
        through_alias.out,
        "removed saved provider live for test/alpha-1\n"
    );

    server.set_route("/models", |_: &RecordedRequest| Reply {
        status: HTTP_SERVER_ERROR,
        body: "{}".to_owned(),
    });
    let catalog = sandbox.state_dir().join("catalog.json");
    if let Err(error) = fs::remove_file(&catalog)
        && error.kind() != ErrorKind::NotFound
    {
        panic!("remove {}: {error}", catalog.display());
    }
    let retired = sandbox.run(["unpin", "test/retired"]);
    check_eq!(retired.code, EXIT_OK, "{}", retired.err);
    check_eq!(retired.out, "removed saved provider old for test/retired\n");
}

#[test]
fn list_and_show_report_saved_providers_and_a_broken_file_blocks_only_what_reads_it() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    check_eq!(
        sandbox.run(["list"]).out,
        "no saved aliases or providers yet\n"
    );
    assert_eq!(sandbox.run(["save", "mine", "test/beta-2"]).code, EXIT_OK);
    assert_eq!(sandbox.run(["pin", "mine", "mockcloud"]).code, EXIT_OK);
    assert_eq!(sandbox.run(["remove", "mine"]).code, EXIT_OK);
    let listed = sandbox.run(["list"]);
    check!(
        listed
            .out
            .starts_with("Saved providers:\ntest/beta-2: mockcloud (saved "),
        "{}",
        listed.out
    );
    let pinned_model = sandbox.run(["show", "test/beta-2"]);
    check!(
        pinned_model.out.contains("Saved provider:     mockcloud\n"),
        "{}",
        pinned_model.out
    );
    let unpinned_model = sandbox.run(["show", ALPHA]);
    check!(
        unpinned_model.out.contains("Saved provider:     none\n"),
        "{}",
        unpinned_model.out
    );

    write_text(
        &sandbox.state_dir().join("providers.json"),
        r#"{"providers": {"x": {"tags": []}}}"#,
    );
    for args in [argv(["list"]), argv(["show", ALPHA]), ask("q")] {
        let broken = sandbox.run(args.clone());
        check_eq!(broken.code, EXIT_CONFIG, "{args:?}: {}", broken.err);
        check!(
            broken.err.contains("providers.json is corrupt (model x)"),
            "{}",
            broken.err
        );
    }
    check_eq!(sandbox.run(["-m", ALPHA, "-p", "p", "q"]).code, EXIT_OK);
    check_eq!(sandbox.run(["-m", "test/alpha-1:t", "q"]).code, EXIT_OK);
    check_eq!(
        sandbox.run(["-m", ALPHA, "--any-provider", "q"]).code,
        EXIT_OK
    );
    check_eq!(server.post_count(), 3);
}

#[test]
fn a_session_keeps_its_model_not_a_provider_given_in_one_round() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    check_eq!(
        sandbox
            .run(["--session", "s", "-m", "test/alpha-1:first", "q1"])
            .code,
        EXIT_OK
    );
    check_eq!(only_of(&server.last_post()), r#"["first"]"#);
    check_eq!(sandbox.run(["--session", "s", "q2"]).code, EXIT_OK);
    check_eq!(only_of(&server.last_post()), "none");
    assert_eq!(sandbox.run(["pin", ALPHA, "saved"]).code, EXIT_OK);
    check_eq!(sandbox.run(["--session", "s", "q3"]).code, EXIT_OK);
    check_eq!(only_of(&server.last_post()), r#"["saved"]"#);
    check_eq!(
        sandbox
            .run(["--session", "s", "-m", "test/alpha-1:again", "q4"])
            .code,
        EXIT_OK
    );
    check_eq!(only_of(&server.last_post()), r#"["again"]"#);
    let other = sandbox.run(["--session", "s", "-m", "test/beta-2:x", "q5"]);
    check_eq!(other.code, EXIT_USAGE, "{}", other.err);
    check!(
        other.err.contains("session s keeps model test/alpha-1"),
        "{}",
        other.err
    );
    check_eq!(server.post_count(), 4);
}
