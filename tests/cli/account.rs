//! The free status check and the account commands: what they ask OpenRouter for, what they
//! show, and how they report what OpenRouter refuses or garbles.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::harness::{
    ALPHA, Checks, EXIT_API, EXIT_OK, EXIT_USAGE, HTTP_FORBIDDEN, HTTP_NOT_FOUND, HTTP_OK,
    HTTP_SERVER_ERROR, HTTP_UNAUTHORIZED, Launch, MEMBERS_PAGE_CAP, MEMBERS_PAGE_SIZE, Sandbox,
    argv, ask, bearer, check, check_eq, data_reply, file_exists, inference_key, key_variable,
    management_key, offset_param, other_members,
};
use crate::mock::{self, MockServer, RecordedRequest, Reply, Responder};

/// The `offset` query parameter as a row index; a missing or negative one is the first row.
fn row_offset(request: &RecordedRequest) -> usize {
    usize::try_from(offset_param(request)).unwrap_or(0)
}

fn rejected_management_key(_: &RecordedRequest) -> Reply {
    Reply {
        status: HTTP_UNAUTHORIZED,
        body: r#"{"error":{"code":401,"message":"Invalid management key"}}"#.to_owned(),
    }
}

#[test]
fn status_account_balance_and_groups_use_openrouter_api_key() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    let variable = vec![key_variable(&inference_key())];

    let status = sandbox.run_with(Launch {
        args: argv(["status"]),
        creds_tool: false,
        extra_env: variable.clone(),
        ..Launch::default()
    });
    check!(
        status.out.contains("API key: from OPENROUTER_API_KEY"),
        "{}",
        status.err
    );
    check!(status.out.contains("logged in: yes"), "{}", status.err);
    check!(
        !status.out.contains("systemd-creds --user on"),
        "{}",
        status.err
    );
    check!(!status.all().contains(&inference_key()), "{}", status.err);

    check_eq!(
        sandbox
            .run_with(Launch {
                args: argv(["account", "balance"]),
                creds_tool: false,
                extra_env: variable.clone(),
                ..Launch::default()
            })
            .code,
        EXIT_OK
    );

    assert_eq!(
        sandbox
            .run(["group", "add", "pair", "test/alpha-1, test/beta-2"])
            .code,
        EXIT_OK
    );
    let asked = sandbox.run_with(Launch {
        args: argv(["-g", "pair", "question"]),
        creds_tool: false,
        extra_env: variable,
        ..Launch::default()
    });
    check_eq!(asked.code, EXIT_OK, "{}", asked.err);
    check_eq!(server.post_count(), 2, "{}", asked.err);
    check_eq!(
        server.last_authorization(),
        bearer(&inference_key()),
        "{}",
        asked.err
    );
}

#[test]
fn status_shows_the_keys_identity_and_how_to_add_a_management_key() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    let status = sandbox.run(["status"]);

    check_eq!(status.code, EXIT_OK, "{}", status.err);
    check!(status.out.contains("logged in: yes"), "{}", status.out);
    check!(status.out.contains(mock::CREATOR_USER_ID), "{}", status.out);
    check!(
        status.out.contains(mock::MASKED_KEY_LABEL),
        "{}",
        status.out
    );
    check!(status.out.contains("org_test_1"), "{}", status.out);
    check!(status.out.contains("ws_test_1"), "{}", status.out);
    check!(
        status.out.contains("management key: not stored"),
        "{}",
        status.out
    );
    check!(
        status.out.contains("auth set --management"),
        "{}",
        status.out
    );
    check!(
        status.out.contains("systemd-creds --user"),
        "{}",
        status.out
    );
    check!(!status.all().contains(&inference_key()));
    check!(server.requests_to("/organization/members").is_empty());
}

#[test]
fn status_finds_the_keys_creator_among_the_organization_members_on_a_later_page() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_route("/organization/members", |request: &RecordedRequest| {
        let offset = row_offset(request);
        if offset == 0 {
            return data_reply(&other_members(0, MEMBERS_PAGE_SIZE));
        }
        if offset == MEMBERS_PAGE_SIZE {
            let mut page = other_members(offset, 2);
            if let Value::Array(rows) = &mut page {
                rows.push(mock::member(mock::CREATOR_USER_ID, "pat@example.com"));
            }
            return data_reply(&page);
        }
        data_reply(&json!([]))
    });
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    sandbox.store_management_key();

    let status = sandbox.run(["status"]);

    check_eq!(status.code, EXIT_OK, "{}", status.err);
    check!(status.out.contains("logged in: yes"), "{}", status.out);
    check!(status.out.contains("pat@example.com"), "{}", status.out);
    check!(status.out.contains("Pat"), "{}", status.out);
    check!(status.out.contains("Lee"), "{}", status.out);
    check!(status.out.contains("org:admin"), "{}", status.out);
    check!(status.out.contains("$12.5000"), "{}", status.out);
    check!(server.requests_to("/organization/members").len() >= 2);
}

#[test]
fn status_reports_members_it_cannot_search_as_not_available_or_lookup_failed() {
    struct Case {
        name: &'static str,
        responder: Responder,
        exit: i32,
        text: &'static str,
    }
    let _checks = Checks::new();
    let cases = [
        Case {
            name: "404",
            responder: Arc::new(|_: &RecordedRequest| Reply {
                status: HTTP_NOT_FOUND,
                body: String::new(),
            }),
            exit: EXIT_OK,
            text: "not available",
        },
        Case {
            name: "403",
            responder: Arc::new(|_: &RecordedRequest| Reply {
                status: HTTP_FORBIDDEN,
                body: String::new(),
            }),
            exit: EXIT_OK,
            text: "not available",
        },
        Case {
            name: "no match",
            responder: Arc::new(|request: &RecordedRequest| {
                let offset = row_offset(request);
                if offset == 0 {
                    return data_reply(&other_members(0, MEMBERS_PAGE_SIZE));
                }
                data_reply(&if offset == MEMBERS_PAGE_SIZE {
                    other_members(offset, 3)
                } else {
                    json!([])
                })
            }),
            exit: EXIT_OK,
            text: "not available",
        },
        Case {
            name: "malformed page",
            responder: Arc::new(|_: &RecordedRequest| Reply {
                status: HTTP_OK,
                body: r#"{"data":[{"id":7}]}"#.to_owned(),
            }),
            exit: EXIT_API,
            text: "email: lookup failed (unexpected response from GET /organization/members",
        },
        Case {
            name: "500",
            responder: Arc::new(|_: &RecordedRequest| Reply {
                status: HTTP_SERVER_ERROR,
                body: r#"{"error":{"code":500,"message":"boom"}}"#.to_owned(),
            }),
            exit: EXIT_API,
            text: "email: lookup failed (HTTP 500: boom)",
        },
    ];
    for entry in cases {
        let name = entry.name;
        let server = MockServer::new();
        server.set_route_shared("/organization/members", entry.responder);
        let sandbox = Sandbox::new(server.port());
        sandbox.store_api_key();
        sandbox.store_management_key();

        let status = sandbox.run(["status"]);

        check_eq!(status.code, entry.exit, "members {name}: {}", status.err);
        check!(
            status.all().contains(entry.text),
            "members {name}: {}",
            status.all()
        );
        check!(
            status.out.contains("logged in: yes"),
            "members {name}: {}",
            status.out
        );
        check!(
            status.out.contains("$12.5000"),
            "members {name}: {}",
            status.out
        );
    }
}

#[test]
fn status_stops_at_the_members_page_cap_and_reports_the_lookup_as_failed() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_route("/organization/members", |request: &RecordedRequest| {
        data_reply(&other_members(row_offset(request), MEMBERS_PAGE_SIZE))
    });
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    sandbox.store_management_key();

    let status = sandbox.run(["status"]);

    check_eq!(status.code, EXIT_API, "{}", status.err);
    check!(
        status.all().contains(&format!(
            "email: lookup failed (no match in the first {MEMBERS_PAGE_CAP} pages of GET \
             /organization/members)"
        )),
        "{}",
        status.all()
    );
    check!(!status.all().contains("not available"), "{}", status.all());
    check_eq!(
        server.requests_to("/organization/members").len(),
        MEMBERS_PAGE_CAP
    );
}

#[test]
fn status_skips_the_members_lookup_without_a_creator_id_but_still_shows_credits() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    sandbox.store_management_key();
    server.set_route("/key", |_: &RecordedRequest| {
        let mut data = mock::key_data();
        data["creator_user_id"] = Value::Null;
        data_reply(&data)
    });

    let status = sandbox.run(["status"]);

    check_eq!(status.code, EXIT_OK, "{}", status.err);
    check!(status.out.contains("logged in: yes"), "{}", status.out);
    check!(status.out.contains("not available"), "{}", status.out);
    check!(status.out.contains("$12.5000"), "{}", status.out);
    check!(server.requests_to("/organization/members").is_empty());
}

#[test]
fn status_shows_null_organization_workspace_and_member_names_as_absent() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    sandbox.store_management_key();
    server.set_route("/key", |_: &RecordedRequest| {
        let mut data = mock::key_data();
        data["organization_id"] = Value::Null;
        data["workspace_id"] = Value::Null;
        data_reply(&data)
    });
    server.set_route("/organization/members", |request: &RecordedRequest| {
        if offset_param(request) != 0 {
            return data_reply(&json!([]));
        }
        let mut creator = mock::member(mock::CREATOR_USER_ID, "solo@example.com");
        creator["first_name"] = Value::Null;
        creator["last_name"] = Value::Null;
        data_reply(&json!([creator]))
    });

    let status = sandbox.run(["status"]);

    check_eq!(status.code, EXIT_OK, "{}", status.err);
    check!(status.out.contains("individual account"), "{}", status.out);
    check!(status.out.contains("solo@example.com"), "{}", status.out);
    check!(status.out.contains("n/a"), "{}", status.out);
}

#[test]
fn status_follows_the_real_http_status_of_key_whatever_the_body_says() {
    let _checks = Checks::new();
    let valid_body = json!({"data": mock::key_data()}).to_string();
    let cases: [(u16, &str); 7] = [
        (HTTP_UNAUTHORIZED, ""),
        (HTTP_UNAUTHORIZED, "not json"),
        (HTTP_UNAUTHORIZED, &valid_body),
        (HTTP_FORBIDDEN, ""),
        (
            HTTP_FORBIDDEN,
            r#"{"error":{"code":401,"message":"bad key"}}"#,
        ),
        (HTTP_NOT_FOUND, &valid_body),
        (HTTP_SERVER_ERROR, &valid_body),
    ];
    for (status_code, body) in cases {
        let context = format!("HTTP {status_code} body {body}");
        let server = MockServer::new();
        let sandbox = Sandbox::new(server.port());
        sandbox.store_api_key();
        let reply = Reply {
            status: status_code,
            body: body.to_owned(),
        };
        server.set_route("/key", move |_: &RecordedRequest| reply.clone());

        let status = sandbox.run(["status"]);

        check_eq!(status.code, EXIT_API, "{context}: {}", status.err);
        check!(
            !status.out.contains("logged in: yes"),
            "{context}: {}",
            status.out
        );
        check_eq!(
            status.all().contains("key rejected"),
            status_code == HTTP_UNAUTHORIZED,
            "{context}: {}",
            status.all()
        );
        if status_code == HTTP_UNAUTHORIZED {
            check!(
                status.all().contains(
                    "try again, and if it is rejected again, run openrouter-cli login --replace"
                ),
                "{context}: {}",
                status.all()
            );
        }
    }
}

#[test]
fn status_keeps_the_login_state_when_only_the_management_key_is_rejected() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    sandbox.store_management_key();
    server.set_route("/credits", rejected_management_key);
    server.set_route("/organization/members", rejected_management_key);

    let status = sandbox.run(["status"]);

    check_eq!(status.code, EXIT_API, "{}", status.err);
    check!(status.out.contains("logged in: yes"), "{}", status.out);
    check!(
        status.out.contains("management key: stored but rejected"),
        "{}",
        status.out
    );
    check!(
        status.all().contains(
            "try again, and if it is rejected again, run openrouter-cli auth set --management \
             --replace"
        ),
        "{}",
        status.all()
    );
}

#[test]
fn account_balance_and_credits_show_the_mocked_amounts() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();
    sandbox.store_management_key();

    let balance = sandbox.run(["account", "balance"]);
    check_eq!(balance.code, EXIT_OK, "{}", balance.err);
    check!(
        balance.out.contains(mock::MASKED_KEY_LABEL),
        "{}",
        balance.out
    );
    check!(balance.out.contains("$0.2500"), "{}", balance.out);
    check!(balance.out.contains("$1.5000"), "{}", balance.out);

    let credits = sandbox.run(["account", "credits"]);
    check_eq!(credits.code, EXIT_OK, "{}", credits.err);
    check!(credits.out.contains("$20.0000"), "{}", credits.out);
    check!(credits.out.contains("$7.5000"), "{}", credits.out);
    check!(credits.out.contains("$12.5000"), "{}", credits.out);
}

#[test]
fn account_keys_reads_every_page_disabled_and_expired_keys_included() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_management_key();

    let keys = sandbox.run(["account", "keys"]);

    check_eq!(keys.code, EXIT_OK, "{}", keys.err);
    for name in ["ci-runner", "laptop", "old-key", "disabled"] {
        check!(keys.out.contains(name), "{name}: {}", keys.out);
    }
    let pages = server.requests_to("/keys");
    assert_eq!(pages.len(), 3, "{pages:?}");
    check_eq!(offset_param(&pages[0]), 0);
    check_eq!(pages[1].param("offset"), "2");
    check_eq!(pages[2].param("offset"), "3");
    for page in &pages {
        check_eq!(page.param("include_disabled"), "true");
        check_eq!(page.param("include_expired"), "true");
        check_eq!(page.authorization, bearer(&management_key()));
    }
}

#[test]
fn account_keys_prints_nothing_partial_when_a_later_page_fails() {
    let _checks = Checks::new();
    let server = MockServer::new();
    server.set_route("/keys", |request: &RecordedRequest| {
        if offset_param(request) == 0 {
            return data_reply(&json!([{
                "hash": "h1",
                "name": "first-page-key",
                "label": "sk-or-v1-a...0000",
                "disabled": false
            }]));
        }
        Reply {
            status: HTTP_FORBIDDEN,
            body: r#"{"error":{"code":403,"message":"Forbidden"}}"#.to_owned(),
        }
    });
    let sandbox = Sandbox::new(server.port());
    sandbox.store_management_key();

    let keys = sandbox.run(["account", "keys"]);

    check_eq!(keys.code, EXIT_API, "{}", keys.err);
    check!(!keys.out.contains("first-page-key"), "{}", keys.out);
}

#[test]
fn account_commands_report_openrouters_reason_and_follow_the_real_http_status() {
    struct Case {
        args: [&'static str; 2],
        path: &'static str,
        status: u16,
        body: &'static str,
        shown: &'static [&'static str],
    }
    let _checks = Checks::new();
    let cases = [
        Case {
            args: ["account", "activity"],
            path: "/activity",
            status: HTTP_FORBIDDEN,
            body: concat!(
                r#"{"error":{"code":401,"#,
                r#""message":"Only management keys can perform this operation"}}"#
            ),
            shown: &[
                "refused the stored Management key for GET /activity (HTTP 403: Only management \
                 keys can perform this operation)",
                "https://openrouter.ai/settings/management-keys",
                "openrouter-cli auth set --management --replace",
            ],
        },
        Case {
            args: ["account", "activity"],
            path: "/activity",
            status: HTTP_FORBIDDEN,
            body: "",
            shown: &[
                "for GET /activity (HTTP 403).",
                "auth set --management --replace",
            ],
        },
        Case {
            args: ["account", "keys"],
            path: "/keys",
            status: HTTP_UNAUTHORIZED,
            body: r#"{"error":{"code":403,"message":"User not found."}}"#,
            shown: &[
                "rejected the stored Management key for GET /keys (HTTP 401: User not found.)",
                "try again, and if it is rejected again, run `openrouter-cli auth set \
                 --management --replace`",
            ],
        },
        Case {
            args: ["account", "credits"],
            path: "/credits",
            status: HTTP_SERVER_ERROR,
            body: r#"{"error":{"code":500,"message":"Internal Server Error"}}"#,
            shown: &["GET /credits failed (HTTP 500: Internal Server Error)"],
        },
    ];
    for entry in cases {
        let context = format!("{} HTTP {} body {}", entry.path, entry.status, entry.body);
        let server = MockServer::new();
        let sandbox = Sandbox::new(server.port());
        sandbox.store_management_key();
        let reply = Reply {
            status: entry.status,
            body: entry.body.to_owned(),
        };
        server.set_route(entry.path, move |_: &RecordedRequest| reply.clone());

        let result = sandbox.run(entry.args);

        check_eq!(result.code, EXIT_API, "{context}: {}", result.err);
        for text in entry.shown {
            check!(
                result.err.contains(text),
                "{context}: {text}\n{}",
                result.err
            );
        }
        check!(result.out.is_empty(), "{context}: {}", result.out);
    }
}

#[test]
fn an_account_error_message_from_openrouter_is_shown_as_one_clean_line() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_management_key();
    server.set_route("/activity", |_: &RecordedRequest| Reply {
        status: HTTP_FORBIDDEN,
        body: r#"{"error":{"message":"denied\u001b[31m\nspoof"}}"#.to_owned(),
    });

    let result = sandbox.run(["account", "activity"]);

    check_eq!(result.code, EXIT_API, "{}", result.err);
    check!(result.err.contains("denied"), "{:?}", result.err);
    check!(!result.err.contains('\x1b'), "{:?}", result.err);
    check!(!result.err.contains("\nspoof"), "{:?}", result.err);
}

#[test]
fn an_unreadable_activity_reply_names_the_row_and_field_without_quoting_it() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_management_key();
    server.set_route("/activity", |_: &RecordedRequest| {
        let row = |date: &str| {
            json!({
                "date": date,
                "model": "m",
                "provider_name": "p",
                "requests": 1,
                "prompt_tokens": 0,
                "completion_tokens": 0,
                "reasoning_tokens": 0,
                "usage": 0
            })
        };
        data_reply(&json!([row("2026-11-08 00:00:00"), row("08/11/2026")]))
    });

    let result = sandbox.run(["account", "activity"]);

    check_eq!(result.code, EXIT_API, "{}", result.err);
    check!(
        result.err.contains(
            "unexpected response from GET /activity: row 2: field date is not a YYYY-MM-DD date"
        ),
        "{}",
        result.err
    );
    check!(!result.err.contains("08/11/2026"), "{}", result.err);
    check!(result.out.is_empty(), "{}", result.out);
}

#[test]
fn account_activity_sums_endpoint_rows_and_filters_days_by_completed_utc_days() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_management_key();

    let recent = sandbox.run(["account", "activity", "--days", "2"]);
    check_eq!(recent.code, EXIT_OK, "{}", recent.err);
    check!(recent.out.contains(ALPHA), "{}", recent.out);
    check!(recent.out.contains("1,234"), "{}", recent.out);
    check!(recent.out.contains("Total: 42 requests"), "{}", recent.out);
    check!(!recent.out.contains("test/beta-2"), "{}", recent.out);

    let week = sandbox.run(["account", "activity", "--days", "7"]);
    check_eq!(week.code, EXIT_OK, "{}", week.err);
    check!(week.out.contains("test/beta-2"), "{}", week.out);
    check!(week.out.contains("Total: 44 requests"), "{}", week.out);

    check_eq!(
        sandbox.run(["account", "activity", "--days", "0"]).code,
        EXIT_USAGE
    );
    check_eq!(
        sandbox.run(["account", "activity", "--days", "31"]).code,
        EXIT_USAGE
    );
    check_eq!(server.requests_to("/activity").len(), 2);
}

#[test]
fn legacy_override_preserves_state_while_costs_remain_global() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::legacy(server.port());
    sandbox.store_api_key();

    let result = sandbox.run(ask("legacy storage"));

    assert_eq!(result.code, EXIT_OK, "{}", result.err);
    check!(file_exists(
        &sandbox.project().join("state/credentials/api-key.cred")
    ));
    check!(file_exists(&sandbox.cost_log()));
    check!(!file_exists(&sandbox.project().join("state/costs.jsonl")));
}
