//! Storing, checking, replacing and removing keys: `auth set`, `login`, `logout`, the plaintext
//! key guard, credentials that fail to decrypt, and OPENROUTER_API_KEY.

use nix::fcntl::OFlag;
use serde_json::{Value, json};

use crate::harness::{
    Checks, EXIT_API, EXIT_CONFIG, EXIT_OK, EXIT_REFUSED, EXIT_USAGE, HTTP_FORBIDDEN, HTTP_OK,
    HTTP_UNAUTHORIZED, Launch, Sandbox, VERIFIER_LENGTH, argv, ask, bearer, check, check_eq,
    data_reply, file_exists, inference_key, key_variable, make_fifo, management_key, open_fd,
    read_text, strip_escapes, text_at, wait_until, with_label_token, write_all_to, write_text,
};
use crate::mock::{self, MockServer, RecordedRequest, Reply};

#[test]
fn auth_set_stores_the_key_encrypted_and_asks_use_it() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());

    let stored = sandbox.auth_set(&inference_key(), &[]);

    check_eq!(stored.code, EXIT_OK, "{}", stored.err);
    assert!(file_exists(&sandbox.api_credential()));
    let ciphertext = read_text(&sandbox.api_credential());
    check!(
        ciphertext.starts_with("FAKECRED:openrouter-cli-api-key:"),
        "{ciphertext}"
    );
    check!(!ciphertext.contains(&inference_key()));
    check!(!stored.all().contains(&inference_key()));
    let lookups = server.requests_to("/key");
    assert_eq!(lookups.len(), 1, "{lookups:?}");
    check_eq!(lookups[0].authorization, bearer(&inference_key()));

    assert_eq!(sandbox.run(ask("question")).code, EXIT_OK);
    check_eq!(server.last_authorization(), bearer(&inference_key()));
}

#[test]
fn auth_set_keeps_a_stored_key_unless_replace_passes_verification() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let accepted = inference_key();
    let rejected = mock::fake_key('4');
    let replacement = mock::fake_key('5');
    let rejected_bearer = bearer(&rejected);
    server.set_route("/key", move |request: &RecordedRequest| {
        if request.authorization == rejected_bearer {
            return Reply {
                status: HTTP_UNAUTHORIZED,
                body: r#"{"error":{"code":401,"message":"User not found."}}"#.to_owned(),
            };
        }
        data_reply(&mock::key_data())
    });
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    let original = read_text(&sandbox.api_credential());

    let again = sandbox.auth_set(&replacement, &[]);
    check_eq!(again.code, EXIT_REFUSED, "{}", again.err);
    check!(again.err.contains("--replace"), "{}", again.err);
    check_eq!(read_text(&sandbox.api_credential()), original);

    let bad = sandbox.auth_set(&rejected, &["--replace"]);
    check!(bad.code != EXIT_OK, "{}", bad.err);
    check_eq!(read_text(&sandbox.api_credential()), original);
    assert_eq!(sandbox.run(ask("question")).code, EXIT_OK);
    check_eq!(server.last_authorization(), bearer(&accepted));

    let good = sandbox.auth_set(&replacement, &["--replace"]);
    check_eq!(good.code, EXIT_OK, "{}", good.err);
    assert_eq!(sandbox.run(ask("question")).code, EXIT_OK);
    check_eq!(server.last_authorization(), bearer(&replacement));
}

#[test]
fn auth_set_stores_an_api_key_only_when_key_says_is_management_key_is_false() {
    let _checks = Checks::new();
    // A null value leaves the field out.
    let cases: [(&str, Value, u16); 7] = [
        ("true", json!(true), HTTP_OK),
        ("missing", Value::Null, HTTP_OK),
        ("string", json!("false"), HTTP_OK),
        ("number", json!(0), HTTP_OK),
        ("401", json!(false), HTTP_UNAUTHORIZED),
        ("403", json!(false), HTTP_FORBIDDEN),
        ("false", json!(false), HTTP_OK),
    ];
    for (name, value, status) in cases {
        let server = MockServer::new();
        server.set_route("/key", move |_: &RecordedRequest| {
            let mut data = mock::key_data();
            if let Some(fields) = data.as_object_mut() {
                fields.remove("is_management_key");
                if !value.is_null() {
                    fields.insert("is_management_key".to_owned(), value.clone());
                }
            }
            Reply {
                status,
                body: json!({"data": data}).to_string(),
            }
        });
        let sandbox = Sandbox::new(server.port());

        let result = sandbox.auth_set(&inference_key(), &[]);

        let should_store = name == "false";
        check_eq!(
            result.code == EXIT_OK,
            should_store,
            "is_management_key {name}: {}",
            result.err
        );
        check_eq!(
            file_exists(&sandbox.api_credential()),
            should_store,
            "is_management_key {name}"
        );
        if name == "true" {
            check!(
                result.err.contains("auth set --management"),
                "is_management_key {name}: {}",
                result.err
            );
        }
        check_eq!(server.post_count(), 0, "is_management_key {name}");
    }
}

#[test]
fn auth_set_management_checks_the_key_type_with_key_and_calls_nothing_else() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());

    sandbox.store_management_key();

    check!(file_exists(&sandbox.management_credential()));
    check!(!file_exists(&sandbox.api_credential()));
    let requests = server.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    check_eq!(requests[0].path, "/key");
    check_eq!(requests[0].authorization, bearer(&management_key()));
}

#[test]
fn auth_set_management_refuses_an_api_key_and_keeps_the_stored_management_key() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_management_key();
    let original = read_text(&sandbox.management_credential());

    let refused = sandbox.auth_set(&inference_key(), &["--management", "--replace"]);

    check_eq!(refused.code, EXIT_USAGE, "{}", refused.err);
    check!(
        refused.err.contains("not a Management key"),
        "{}",
        refused.err
    );
    check!(
        refused.err.contains("openrouter-cli auth set"),
        "{}",
        refused.err
    );
    check_eq!(read_text(&sandbox.management_credential()), original);
    check!(!file_exists(&sandbox.api_credential()));
}

#[test]
fn auth_set_management_shows_openrouters_reason_and_follows_the_real_http_status() {
    let _checks = Checks::new();
    let cases: [(u16, &str, &str); 3] = [
        (
            HTTP_UNAUTHORIZED,
            r#"{"error":{"code":403,"message":"API key expired"}}"#,
            "rejected this Management key (HTTP 401: API key expired)",
        ),
        (
            HTTP_FORBIDDEN,
            r#"{"error":{"code":401,"message":"Forbidden here"}}"#,
            "answered HTTP 403: Forbidden here while checking the Management key",
        ),
        (HTTP_FORBIDDEN, "", "answered HTTP 403 while checking"),
    ];
    for (status, body, shown) in cases {
        let server = MockServer::new();
        server.set_route("/key", move |_: &RecordedRequest| Reply {
            status,
            body: body.to_owned(),
        });
        let sandbox = Sandbox::new(server.port());

        let result = sandbox.auth_set(&management_key(), &["--management"]);

        check_eq!(
            result.code,
            EXIT_API,
            "HTTP {status} body {body}: {}",
            result.err
        );
        check!(
            result.err.contains(shown),
            "HTTP {status} body {body}: {}",
            result.err
        );
        check!(
            result.err.contains("nothing was stored"),
            "HTTP {status} body {body}: {}",
            result.err
        );
        check!(
            !file_exists(&sandbox.management_credential()),
            "HTTP {status} body {body}"
        );
    }
}

#[test]
fn login_exchanges_the_pasted_code_without_an_authorization_header() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());

    let login = sandbox.run_with(Launch {
        args: argv(["login"]),
        stdin_text: Some("mock-code\n".to_owned()),
        ..Launch::default()
    });

    check_eq!(login.code, EXIT_OK, "{}", login.err);
    let exchanges = server.requests_to("/auth/keys");
    assert_eq!(exchanges.len(), 1, "{}", login.err);
    let exchange = &exchanges[0];
    check_eq!(exchange.method, "POST");
    check!(
        exchange.authorization.is_empty(),
        "{}",
        exchange.authorization
    );
    let body: Value = serde_json::from_str(&exchange.body).unwrap_or(Value::Null);
    assert!(body.is_object(), "{}", exchange.body);
    check_eq!(text_at(&body, "code"), "mock-code");
    check_eq!(text_at(&body, "code_challenge_method"), "S256");
    let verifier = text_at(&body, "code_verifier");
    check_eq!(verifier.len(), VERIFIER_LENGTH);

    let challenge = orcli::auth::pkce_challenge(&verifier).expect("a challenge for the verifier");
    check!(
        login.out.contains("https://openrouter.ai/auth?"),
        "{}",
        login.out
    );
    check!(
        login.out.contains(&format!("code_challenge={challenge}")),
        "{}",
        login.out
    );
    check!(
        login.out.contains("code_challenge_method=S256"),
        "{}",
        login.out
    );
    check!(
        login.out.contains("key_label=openrouter-cli-on-"),
        "{}",
        login.out
    );
    check!(!login.out.contains("%20"), "{}", login.out);
    check!(!login.out.contains("callback_url"), "{}", login.out);
    check!(!login.all().contains(&mock::login_key()));
    check!(!login.all().contains("mock-code"));
    check!(!login.out.contains("Paste the code here"), "{}", login.out);
    let find = |text: &str| {
        login
            .err
            .find(text)
            .unwrap_or_else(|| panic!("no {text:?} in:\n{}", login.err))
    };
    let instructions = find("3. Copy the code");
    let prompt = find("Paste the code here, then press Enter: ");
    let progress = find("Completing sign-in with OpenRouter...");
    let success = find("Signed in to OpenRouter. Your new API key is stored encrypted.");
    check!(instructions < prompt);
    check!(prompt < progress);
    check!(progress < success);
    let name_row = find("\n  Name  openrouter-cli-on-");
    let file_row = find(&format!(
        "\n  File  {}\n",
        sandbox.api_credential().display()
    ));
    let next_step = find("\nNext: openrouter-cli status\n");
    check!(success < name_row);
    check!(name_row < file_row);
    check!(file_row < next_step);
    check!(
        login
            .err
            .starts_with("Sign in to OpenRouter\n\n  1. Open this link"),
        "{}",
        login.err
    );
    // Stdout carries the link alone, so a script can capture it.
    check!(
        login.out.starts_with("https://openrouter.ai/auth?"),
        "{}",
        login.out
    );
    check!(login.out.ends_with('\n'), "{}", login.out);
    check_eq!(login.out.matches('\n').count(), 1, "{}", login.out);
    check!(!login.all().contains('\x1b'));

    let lookups = server.requests_to("/key");
    assert_eq!(lookups.len(), 1, "{lookups:?}");
    check_eq!(lookups[0].authorization, bearer(&mock::login_key()));
    assert!(file_exists(&sandbox.api_credential()));
    assert_eq!(sandbox.run(ask("question")).code, EXIT_OK);
    check_eq!(server.last_authorization(), bearer(&mock::login_key()));
}

#[test]
fn login_colors_its_text_only_when_asked_and_never_changes_the_wording() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    let plain = sandbox.run_with(Launch {
        args: argv(["login"]),
        stdin_text: Some("mock-code\n".to_owned()),
        ..Launch::default()
    });
    assert_eq!(plain.code, EXIT_OK, "{}", plain.err);

    let forced = sandbox.run_with(Launch {
        args: argv(["login", "--replace"]),
        stdin_text: Some("mock-code\n".to_owned()),
        extra_env: argv(["CLICOLOR_FORCE=1"]),
        ..Launch::default()
    });
    assert_eq!(forced.code, EXIT_OK, "{}", forced.err);
    check!(
        forced.err.contains("\x1b[1mSign in to OpenRouter\x1b[0m"),
        "{:?}",
        forced.err
    );
    check!(
        forced
            .err
            .contains("\x1b[1mPaste the code here, then press Enter:\x1b[0m "),
        "{:?}",
        forced.err
    );
    check!(
        forced
            .err
            .contains("\x1b[1;32mSigned in to OpenRouter.\x1b[0m"),
        "{:?}",
        forced.err
    );
    check!(
        forced
            .out
            .starts_with("\x1b[1;36mhttps://openrouter.ai/auth?"),
        "{:?}",
        forced.out
    );
    check_eq!(
        strip_escapes(&with_label_token(&forced)),
        with_label_token(&plain)
    );

    let refused = sandbox.run_with(Launch {
        args: argv(["login", "--replace"]),
        stdin_text: Some("mock-code\n".to_owned()),
        extra_env: argv(["NO_COLOR=1", "CLICOLOR_FORCE=1"]),
        ..Launch::default()
    });
    assert_eq!(refused.code, EXIT_OK, "{}", refused.err);
    check!(!refused.all().contains('\x1b'), "{:?}", refused.all());
    check_eq!(with_label_token(&refused), with_label_token(&plain));
}

#[test]
fn login_stops_before_signing_in_when_the_key_could_not_be_saved() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());

    let login = sandbox.run_with(Launch {
        args: argv(["login"]),
        stdin_text: Some("mock-code\n".to_owned()),
        extra_env: argv(["FAKE_CREDS_FAIL=1"]),
        ..Launch::default()
    });

    check_eq!(login.code, EXIT_CONFIG, "{}", login.err);
    check!(login.out.is_empty(), "{}", login.out);
    check!(
        login.err.contains("set OPENROUTER_API_KEY instead"),
        "{}",
        login.err
    );
    check!(server.requests().is_empty(), "{:?}", server.requests());
}

#[test]
fn login_shows_its_prompt_before_the_user_supplies_a_code() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    let input_path = sandbox.root().join("login-input");
    make_fifo(&input_path);
    // Keep a writer open so login waits for input instead of seeing EOF.
    let input = open_fd(&input_path, OFlag::O_RDWR | OFlag::O_NONBLOCK);
    let mut child = sandbox.spawn(Launch {
        args: argv(["login"]),
        stdin_path: Some(input_path),
        ..Launch::default()
    });
    const PROMPT: &str = "Paste the code here, then press Enter: ";
    wait_until(|| child.err().contains(PROMPT));
    assert!(child.err().ends_with(PROMPT), "{}", child.err());
    check!(
        child.out().contains("https://openrouter.ai/auth?"),
        "{}",
        child.out()
    );
    check!(server.requests().is_empty(), "{:?}", server.requests());
    write_all_to(&input, "mock-code\n");
    check_eq!(child.wait(), EXIT_OK, "{}", child.err());
    check!(
        child.err().contains("Signed in to OpenRouter."),
        "{}",
        child.err()
    );
}

#[test]
fn login_reports_blank_input_and_eof_beneath_the_prompt_without_sending() {
    let _checks = Checks::new();
    for input in ["", "\n", " \t\r\n"] {
        let server = MockServer::new();
        let sandbox = Sandbox::new(server.port());
        let login = sandbox.run_with(Launch {
            args: argv(["login"]),
            stdin_text: Some(input.to_owned()),
            ..Launch::default()
        });
        check_eq!(login.code, EXIT_USAGE, "{input:?}: {}", login.err);
        check!(
            login
                .err
                .contains("Paste the code here, then press Enter: \nopenrouter-cli:"),
            "{input:?}: {}",
            login.err
        );
        check!(
            login.err.contains("no code was pasted"),
            "{input:?}: {}",
            login.err
        );
        check!(
            !login.err.contains("Completing sign-in"),
            "{input:?}: {}",
            login.err
        );
        check!(
            server.requests().is_empty(),
            "{input:?}: {:?}",
            server.requests()
        );
        check!(!file_exists(&sandbox.api_credential()), "{input:?}");
    }
}

#[test]
fn a_plaintext_key_in_env_stops_every_command_except_login_logout_and_auth_set() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    let plaintext = mock::fake_key('7');

    let env_variants = [
        format!("OPENROUTER_API_KEY={plaintext}\n"),
        format!("OPENROUTER_API_KEY={plaintext}\nOPENROUTER_API_KEY=\n"),
        format!("OPENROUTER_MANAGEMENT_KEY=\"{plaintext}\"\n"),
    ];
    let commands = [
        ask("question"),
        argv(["status"]),
        argv(["models", "list"]),
        argv(["models", "find", "beta"]),
        argv(["list"]),
        argv(["find", "beta"]),
        argv(["spend"]),
        argv(["account", "balance"]),
    ];
    for variant in &env_variants {
        let variable = variant.split('=').next().unwrap_or_default();
        let duplicate = if variant.ends_with("=\n") {
            " followed by an empty duplicate"
        } else {
            ""
        };
        sandbox.write_env(variant);
        for args in &commands {
            let refused = sandbox.run(args.clone());
            let context = format!("env variant {variable}{duplicate}, command {}", args[0]);
            check_eq!(refused.code, EXIT_CONFIG, "{context}: {}", refused.err);
            check!(refused.err.contains("line 4"), "{context}: {}", refused.err);
            check!(!refused.all().contains(&plaintext), "{context}");
        }
    }
    check_eq!(server.post_count(), 0);

    sandbox.write_env(&format!("OPENROUTER_API_KEY={plaintext}\n"));
    let replaced = sandbox.auth_set(&inference_key(), &["--replace"]);
    check_eq!(replaced.code, EXIT_OK, "{}", replaced.err);
    check!(replaced.err.contains("line 4"), "{}", replaced.err);
    check!(!replaced.all().contains(&plaintext));

    sandbox.write_env("");
    assert_eq!(sandbox.run(ask("question")).code, EXIT_OK);
    check_eq!(server.last_authorization(), bearer(&inference_key()));
}

#[test]
fn the_management_key_never_reaches_an_inference_endpoint() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_scenario(mock::Scenario::SuccessNoCost);
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    sandbox.store_management_key();
    // Storing the Management key checks it with /key; the commands below never send it there.
    let setup_requests = server.requests().len();

    assert_eq!(sandbox.run(ask("question")).code, EXIT_OK);
    check_eq!(sandbox.run(["status"]).code, EXIT_OK);
    check_eq!(sandbox.run(["account", "balance"]).code, EXIT_OK);
    check_eq!(sandbox.run(["account", "keys"]).code, EXIT_OK);
    check_eq!(sandbox.run(["account", "credits"]).code, EXIT_OK);
    check_eq!(sandbox.run(["account", "activity"]).code, EXIT_OK);

    let inference_paths = ["/chat/completions", "/key", "/generation"];
    let management_paths = ["/keys", "/credits", "/activity", "/organization/members"];
    let requests = server.requests();
    assert!(requests.len() > setup_requests, "{requests:?}");
    for request in &requests[setup_requests..] {
        let context = format!("{} {}", request.method, request.path);
        if inference_paths.contains(&request.path.as_str()) {
            check_eq!(request.authorization, bearer(&inference_key()), "{context}");
        } else if management_paths.contains(&request.path.as_str()) {
            check_eq!(
                request.authorization,
                bearer(&management_key()),
                "{context}"
            );
        } else {
            check!(request.authorization.is_empty(), "{context}");
        }
    }
    check_eq!(server.post_count(), 1);
    check!(server.generation_count() > 0);
}

#[test]
fn logout_removes_both_keys_and_logging_out_twice_is_fine() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    sandbox.store_management_key();
    let requests_before = server.requests().len();

    let logout = sandbox.run(["logout"]);

    check_eq!(logout.code, EXIT_OK, "{}", logout.err);
    check!(
        logout.all().contains("https://openrouter.ai/settings/keys"),
        "{}",
        logout.all()
    );
    check!(!file_exists(&sandbox.api_credential()));
    check!(!file_exists(&sandbox.management_credential()));
    check_eq!(server.requests().len(), requests_before);

    let asked = sandbox.run(ask("question"));
    check_eq!(asked.code, EXIT_CONFIG, "{}", asked.err);
    check!(asked.err.contains("openrouter-cli login`"), "{}", asked.err);
    check_eq!(server.post_count(), 0);

    let status = sandbox.run(["status"]);
    check_eq!(status.code, EXIT_OK, "{}", status.err);
    check!(status.out.contains("logged in: no"), "{}", status.out);

    let again = sandbox.run(["logout"]);
    check_eq!(again.code, EXIT_OK, "{}", again.err);
    check!(
        again.all().contains("already logged out"),
        "{}",
        again.all()
    );
}

#[test]
fn logout_management_keeps_the_api_key() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    sandbox.store_management_key();

    check_eq!(sandbox.run(["logout", "--management"]).code, EXIT_OK);

    check!(file_exists(&sandbox.api_credential()));
    check!(!file_exists(&sandbox.management_credential()));
    check_eq!(sandbox.run(ask("question")).code, EXIT_OK);
    check_eq!(sandbox.run(["account", "credits"]).code, EXIT_CONFIG);
}

#[test]
fn logout_works_with_a_plaintext_env_line_no_credential_tool_or_a_corrupt_credential_file() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());

    sandbox.store_api_key();
    sandbox.write_env(&format!("OPENROUTER_API_KEY={}\n", mock::fake_key('7')));
    let with_plaintext = sandbox.run(["logout"]);
    check_eq!(with_plaintext.code, EXIT_OK, "{}", with_plaintext.err);
    check!(
        with_plaintext.err.contains("line 4"),
        "{}",
        with_plaintext.err
    );
    check!(!file_exists(&sandbox.api_credential()));
    sandbox.write_env("");

    sandbox.store_api_key();
    let without_tool = sandbox.run_with(Launch {
        args: argv(["logout"]),
        creds_tool: false,
        ..Launch::default()
    });
    check_eq!(without_tool.code, EXIT_OK, "{}", without_tool.err);
    check!(!file_exists(&sandbox.api_credential()));

    sandbox.store_api_key();
    write_text(&sandbox.api_credential(), "not a credential");
    let corrupt = sandbox.run(["logout"]);
    check_eq!(corrupt.code, EXIT_OK, "{}", corrupt.err);
    check!(!file_exists(&sandbox.api_credential()));
}

#[test]
fn a_credential_that_fails_to_decrypt_is_named_and_exits_7() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    sandbox.store_management_key();

    write_text(&sandbox.management_credential(), "not a credential");
    let management = sandbox.run(["account", "credits"]);
    check_eq!(management.code, EXIT_CONFIG, "{}", management.err);
    check!(
        management.err.contains("Management key"),
        "{}",
        management.err
    );
    check_eq!(sandbox.run(["status"]).code, EXIT_CONFIG);

    write_text(&sandbox.api_credential(), "not a credential");
    let api = sandbox.run(ask("question"));
    check_eq!(api.code, EXIT_CONFIG, "{}", api.err);
    check!(api.err.contains("API key"), "{}", api.err);
    check_eq!(sandbox.run(["status"]).code, EXIT_CONFIG);
    check_eq!(server.post_count(), 0);
}

#[test]
fn status_without_a_stored_key_says_so_and_contacts_nobody() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());

    let status = sandbox.run(["status"]);

    check_eq!(status.code, EXIT_OK, "{}", status.err);
    check!(status.out.contains("logged in: no"), "{}", status.out);
    check!(
        status.all().contains("openrouter-cli login`"),
        "{}",
        status.all()
    );
    check!(server.requests().is_empty(), "{:?}", server.requests());
}

#[test]
fn openrouter_api_key_answers_a_question_without_systemd_creds_and_is_never_saved() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());

    let asked = sandbox.run_with(Launch {
        args: ask("question"),
        creds_tool: false,
        extra_env: vec![key_variable(&inference_key())],
        ..Launch::default()
    });

    check_eq!(asked.code, EXIT_OK, "{}", asked.err);
    check_eq!(server.post_count(), 1, "{}", asked.err);
    check_eq!(
        server.last_authorization(),
        bearer(&inference_key()),
        "{}",
        asked.err
    );
    check!(!asked.all().contains(&inference_key()));
    check!(!file_exists(&sandbox.api_credential()), "{}", asked.err);
}

#[test]
fn a_stored_key_is_used_before_openrouter_api_key() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let asked = sandbox.run_with(Launch {
        args: ask("question"),
        extra_env: vec![key_variable(&mock::fake_key('7'))],
        ..Launch::default()
    });

    check_eq!(asked.code, EXIT_OK, "{}", asked.err);
    check_eq!(
        server.last_authorization(),
        bearer(&inference_key()),
        "{}",
        asked.err
    );
}

#[test]
fn a_malformed_openrouter_api_key_is_refused_unshown_and_an_empty_one_counts_as_unset() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());

    for value in ["not-a-router-key", "sk-or-v1-two words"] {
        let asked = sandbox.run_with(Launch {
            args: ask("question"),
            creds_tool: false,
            extra_env: vec![key_variable(value)],
            ..Launch::default()
        });
        check_eq!(asked.code, EXIT_CONFIG, "{value}: {}", asked.err);
        check!(
            asked
                .err
                .contains("OPENROUTER_API_KEY is not an OpenRouter key"),
            "{value}: {}",
            asked.err
        );
        check!(!asked.all().contains(value), "{value}");
    }

    let status = sandbox.run_with(Launch {
        args: argv(["status"]),
        extra_env: vec![key_variable("")],
        ..Launch::default()
    });
    check!(status.out.contains("logged in: no"), "{}", status.out);
    check!(server.requests().is_empty(), "{:?}", server.requests());
}
