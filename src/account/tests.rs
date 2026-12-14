use serde_json::{Value, json};

use super::*;

// One /activity row as OpenRouter sends it, with every field the parser reads.
fn wire_activity_row(date: &str, requests: i64) -> Value {
    json!({
        "date": date, "model": "a/b", "provider_name": "p", "requests": requests,
        "prompt_tokens": 0, "completion_tokens": 0, "reasoning_tokens": 0, "usage": 0
    })
}

fn activity_body(rows: &[Value]) -> String {
    json!({ "data": rows }).to_string()
}

// Shapes from the OpenRouter OpenAPI document (GET /key, /keys, /credits, /activity).
const KEY_JSON: &str = r#"{"data": {
  "label": "sk-or-v1-au7...890", "usage": 25.5, "usage_daily": 1.25, "usage_weekly": 5.5,
  "usage_monthly": 20, "limit": 100, "limit_remaining": 74.5, "limit_reset": "monthly",
  "expires_at": "2027-12-31T23:59:59Z", "is_free_tier": false, "is_management_key": false,
  "creator_user_id": "user_2dHF", "organization_id": "org_9", "workspace_id": "w1",
  "rate_limit": {"interval": "1h", "note": "deprecated", "requests": 1000}}}"#;

const KEY_NULL_JSON: &str = r#"{"data": {
  "label": "sk-or-v1-abc...def", "usage": 0, "usage_daily": 0, "usage_weekly": 0,
  "usage_monthly": 0, "limit": null, "limit_remaining": null, "limit_reset": null,
  "expires_at": null, "is_free_tier": true, "is_management_key": false,
  "creator_user_id": null, "organization_id": null, "workspace_id": null}}"#;

const KEYS_JSON: &str = r#"{"data": [
  {"hash": "f01d52606dc8f0a8", "label": "sk-or-v1-0e6...1c96", "name": "Production",
   "disabled": false, "created_at": "2025-08-24T10:30:00Z", "expires_at": null,
   "last_used_at": "2026-09-15T15:45:00Z", "usage": 25.5, "usage_daily": 0.5,
   "usage_weekly": 2, "usage_monthly": 10, "limit": 100, "limit_remaining": 74.5,
   "limit_reset": "monthly", "updated_at": null, "workspace_id": "w1"},
  {"hash": "aa11bb22cc33dd44", "label": "sk-or-v1-111...2222", "name": "Old laptop",
   "disabled": true, "created_at": "2024-01-02T00:00:00Z", "expires_at": "2025-01-01T00:00:00Z",
   "last_used_at": null, "usage": 3, "usage_daily": 0, "usage_weekly": 0, "usage_monthly": 0,
   "limit": null, "limit_remaining": null, "limit_reset": null}
]}"#;

const CREDITS_JSON: &str = r#"{"data": {"total_credits": 100.5,
  "total_usage": 25.75}}"#;

const ACTIVITY_JSON: &str = r#"{"data": [
  {"date": "2026-11-08", "model": "openai/gpt-6-sol", "model_permaslug": "openai/gpt-6-sol-1",
   "endpoint_id": "e1", "provider_name": "OpenAI", "usage": 0.015, "byok_usage_inference": 0,
   "requests": 5, "prompt_tokens": 50, "completion_tokens": 125, "reasoning_tokens": 25,
   "cached_tokens": 10},
  {"date": "2026-11-07 13:45:09", "model": "openai/gpt-6-sol",
   "model_permaslug": "openai/gpt-6-sol-1", "endpoint_id": "e2", "provider_name": "Azure",
   "usage": 0, "byok_usage_inference": 0, "requests": 1, "prompt_tokens": 7,
   "completion_tokens": 3, "reasoning_tokens": 0, "cached_tokens": 0, "byok_requests": 0}
]}"#;

const MEMBERS_JSON: &str = r#"{"data": [
  {"id": "user_2dHF", "email": "jane.doe@example.com", "first_name": "Jane",
   "last_name": "Doe", "role": "org:admin"},
  {"id": "user_3abc", "email": "sam@example.com", "first_name": null, "last_name": null,
   "role": "org:member"}
], "total_count": 2}"#;

const TODAY: &str = "2026-11-09";
const WINDOW_DAYS: i32 = 3;

fn activity(date: &str, provider: &str, requests: i64, usage: f64) -> ActivityRow {
    ActivityRow {
        date: date.to_owned(),
        model: "openai/gpt-6-sol".to_owned(),
        provider: provider.to_owned(),
        requests,
        prompt_tokens: requests,
        completion_tokens: requests,
        reasoning_tokens: requests,
        usage,
    }
}

// The day before `today`, the last day of the window, and the days just outside it.
fn window_rows() -> Vec<ActivityRow> {
    let small = 0.25;
    let large = 0.75;
    vec![
        activity("2026-11-09", "OpenAI", 1, small),
        activity("2026-11-08", "OpenAI", 2, small),
        activity("2026-11-08", "Azure", 1, large),
        activity("2026-11-08", "OpenAI", 3, small),
        activity("2026-11-06", "OpenAI", 4, small),
        activity("2026-11-05", "OpenAI", 1, small),
        activity("not-a-date", "OpenAI", 1, small),
    ]
}

fn check_api_error(error: &Error, path: &str) {
    assert_eq!(error.code, Exit::Api);
    assert!(
        error
            .message
            .starts_with(&format!("unexpected response from GET {path}: ")),
        "{}",
        error.message
    );
}

#[test]
fn activity_dates_are_validated_before_records_enter_summaries() {
    for date in [
        "2026-02-30",
        "2026-11-09junk",
        "bad",
        "2026-11-08T00:00:00",
        "2026-11-08 24:00:00",
        "2026-11-08 00:60:00",
        "2026-11-08 23:60:00",
        "2026-11-08 00:00:60",
        "2026-11-08 0:0:0",
        "2026-11-08\t00:00:00",
        "2026-11-0800:00:00",
        "2026-11-8  00:00:00",
        "2026-11-08 00:00:00Z",
        "2026-11-08 00:00:00.000",
        "2026-11-08 00:00:00 ",
        "2026-11-08 00:00",
        "2026-02-30 00:00:00",
        "+026-11-08",
        "2026-11-08 +0:00:00",
    ] {
        let error = parse_activity(activity_body(&[wire_activity_row(date, 1)])).unwrap_err();
        assert_eq!(
            error.message,
            "unexpected response from GET /activity: row 1: field date is not a YYYY-MM-DD date",
            "{date}"
        );
    }
}

#[test]
fn activity_dates_in_either_openrouter_form_become_the_utc_day() {
    // The API reference documents YYYY-MM-DD; the live API sends YYYY-MM-DD HH:MM:SS.
    for (date, day) in [
        ("2026-11-08", "2026-11-08"),
        ("2026-11-08 00:00:00", "2026-11-08"),
        ("2026-11-08 23:59:59", "2026-11-08"),
        ("2024-02-29 12:30:00", "2024-02-29"),
    ] {
        let rows = parse_activity(activity_body(&[wire_activity_row(date, 1)])).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].date, day, "{date}");
    }
}

#[test]
fn activity_rows_of_one_day_merge_whichever_date_form_they_arrived_in() {
    let rows = parse_activity(activity_body(&[
        wire_activity_row("2026-11-08", 2),
        wire_activity_row("2026-11-08 13:45:09", 3),
    ]))
    .unwrap();
    let summary = summarize_activity(&rows, 1, "2026-11-09");
    assert_eq!(summary.len(), 1);
    assert_eq!(summary[0].date, "2026-11-08");
    assert_eq!(summary[0].requests, 5);
}

#[test]
fn tiny_nonzero_charges_never_display_as_zero() {
    let tiny = 1e-12;
    assert_ne!(format_usd(tiny), "$0.00000000");
    assert!(format_usd(tiny).contains("1e-12"));
}

#[test]
fn format_usd_matches_fixed_and_general_notation_byte_for_byte() {
    // Expected values from printf's "%.*f" and "%g" on the same doubles.
    let cases: &[(f64, &str)] = &[
        (0.0, "$0.0000"),
        (-0.0, "$-0.0000"),
        (1e-12, "$1e-12"),
        (0.000_012_3, "$0.00001"),
        (0.031_25, "$0.0312"),
        (0.000_031_25, "$0.00003"),
        (0.000_05, "$0.00005"),
        (0.000_049_999, "$0.00005"),
        (0.0001, "$0.0001"),
        (0.000_099_99, "$0.00010"),
        (0.000_099_995, "$0.00010"),
        (0.125, "$0.1250"),
        (2.5, "$2.5000"),
        (25.75, "$25.7500"),
        (1_234_567.891, "$1234567.8910"),
        (1e20, "$100000000000000000000.0000"),
        (1e-9, "$1e-09"),
        (4.9e-9, "$4.9e-09"),
        (5e-9, "$0.00000001"),
        (6e-9, "$0.00000001"),
        (1e-300, "$1e-300"),
        (5e-324, "$4.94066e-324"),
        (-1e-12, "-$1e-12"),
        (-0.0412, "-$0.0412"),
        (0.000_000_015, "$0.00000001"),
        (0.123_456_785, "$0.1235"),
        (0.000_123_45, "$0.0001"),
        (1.000_05, "$1.0001"),
        (0.000_15, "$0.0001"),
        (f64::INFINITY, "$inf"),
        (f64::NEG_INFINITY, "-$inf"),
        (f64::NAN, "$nan"),
        (-f64::NAN, "$-nan"),
        (123_456_789_012_345_678.0, "$123456789012345680.0000"),
        (0.000_000_004_999, "$4.999e-09"),
        (1.5e-10, "$1.5e-10"),
        (2.225_073_858_507_201_4e-308, "$2.22507e-308"),
        (0.1, "$0.1000"),
        (0.3, "$0.3000"),
        (1e-5, "$0.00001"),
        (9.999_99e-9, "$0.00000001"),
    ];
    for &(amount, expected) in cases {
        assert_eq!(format_usd(amount), expected, "{amount:e}");
    }
    let largest = format_usd(1e308);
    assert!(largest.starts_with("$100000000000000001097906362944045541740492309677311846"));
    assert!(largest.ends_with("885715430223118336.0000"));
}

#[test]
fn general_notation_matches_printf() {
    // Expected values from printf '%g'.
    for (value, expected) in [
        (1e-12, "1e-12"),
        (1.5e-10, "1.5e-10"),
        (123_456_789.0, "1.23457e+08"),
        (0.0001, "0.0001"),
        (1.234_567e-5, "1.23457e-05"),
        (1_234_567.0, "1.23457e+06"),
        (100_000.0, "100000"),
        (999_999.5, "1e+06"),
        (0.5, "0.5"),
        (1e100, "1e+100"),
        (9.999_999_5e-5, "0.0001"),
        (0.00001, "1e-05"),
        (123_456.0, "123456"),
        (0.000_123_456_789, "0.000123457"),
        (1e-300, "1e-300"),
        (0.000_099_999_949, "9.99999e-05"),
        (12.5, "12.5"),
        (0.000_012_5, "1.25e-05"),
        (-2.5, "-2.5"),
        (0.0, "0"),
    ] {
        assert_eq!(general_text(value), expected, "{value:e}");
    }
}

#[test]
fn parse_key_status_reads_the_keys_usage_and_limit() {
    let status = parse_key_status(KEY_JSON).unwrap();
    assert_eq!(status.label, "sk-or-v1-au7...890");
    assert_eq!(status.usage, Some(25.5));
    assert_eq!(status.limit, Some(100.0));
    assert_eq!(status.limit_remaining, Some(74.5));
    assert_eq!(status.limit_reset.as_deref(), Some("monthly"));
    assert!(!status.is_free_tier);
}

#[test]
fn parse_key_status_keeps_null_fields_unset_and_shows_them_as_na() {
    let status = parse_key_status(KEY_NULL_JSON).unwrap();
    assert_eq!(status.limit, None);
    assert_eq!(status.limit_remaining, None);
    assert_eq!(status.expires_at, None);
    assert!(status.is_free_tier);
    let text = format_key_status(&status);
    assert!(text.contains("Limit:              n/a\n"));
    assert!(text.contains("Expires:            n/a\n"));
}

#[test]
fn format_key_status_prints_amounts_in_usd() {
    let text = format_key_status(&parse_key_status(KEY_JSON).unwrap());
    assert!(text.contains("$25.5000"));
    assert!(text.contains("$1.2500"));
    assert!(text.contains("$74.5000"));
    assert!(text.contains("2027-12-31T23:59:59Z"));
}

#[test]
fn format_key_status_lays_out_every_field() {
    let text = format_key_status(&parse_key_status(KEY_JSON).unwrap());
    assert_eq!(
        text,
        "Key:                sk-or-v1-au7...890\n\
         Free tier:          no\n\
         Used today (UTC):   $1.2500\n\
         Used this week:     $5.5000\n\
         Used this month:    $20.0000\n\
         Used in total:      $25.5000\n\
         Limit:              $100.0000\n\
         Limit remaining:    $74.5000\n\
         Limit reset:        monthly\n\
         Expires:            2027-12-31T23:59:59Z\n\
         Weeks run Monday to Sunday and months by calendar month, both in UTC.\n"
    );
}

#[test]
fn parse_key_status_rejects_malformed_json_and_wrong_types_without_echoing_them() {
    for body in [
        "secret prompt text",
        r#"{"data": []}"#,
        r#"{"data": {"label": 5, "is_management_key": false}}"#,
        r#"{"data": {"label": "k", "is_management_key": false, "usage": "25.5"}}"#,
        r#"{"data": {"label": "k", "is_management_key": false, "is_free_tier": "no"}}"#,
        r#"{"label": "k"}"#,
    ] {
        let error = parse_key_status(body).unwrap_err();
        check_api_error(&error, "/key");
        assert!(!error.message.contains("secret"));
    }
}

#[test]
fn parse_key_status_reads_the_keys_identity() {
    let status = parse_key_status(KEY_JSON).unwrap();
    assert_eq!(status.creator_user_id.as_deref(), Some("user_2dHF"));
    assert_eq!(status.organization_id.as_deref(), Some("org_9"));
    assert_eq!(status.workspace_id.as_deref(), Some("w1"));
    assert!(!status.is_management_key);
}

#[test]
fn parse_key_status_keeps_null_identity_fields_unset() {
    let status = parse_key_status(KEY_NULL_JSON).unwrap();
    assert_eq!(status.creator_user_id, None);
    assert_eq!(status.organization_id, None);
    assert_eq!(status.workspace_id, None);
}

#[test]
fn parse_key_status_reads_a_management_key() {
    let status = parse_key_status(concat!(
        r#"{"data": {"label": "k", "is_management_key": true,"#,
        r#" "creator_user_id": "u"}}"#
    ))
    .unwrap();
    assert!(status.is_management_key);
}

#[test]
fn parse_key_status_requires_a_boolean_is_management_key() {
    for body in [
        r#"{"data": {"label": "k"}}"#,
        r#"{"data": {"label": "k", "is_management_key": null}}"#,
        r#"{"data": {"label": "k", "is_management_key": "false"}}"#,
        r#"{"data": {"label": "k", "is_management_key": 0}}"#,
    ] {
        check_api_error(&parse_key_status(body).unwrap_err(), "/key");
    }
}

#[test]
fn parse_key_status_rejects_wrong_typed_identity_fields() {
    for body in [
        r#"{"data": {"label": "k", "is_management_key": false, "creator_user_id": 7}}"#,
        r#"{"data": {"label": "k", "is_management_key": false, "organization_id": []}}"#,
        r#"{"data": {"label": "k", "is_management_key": false, "workspace_id": {}}}"#,
    ] {
        check_api_error(&parse_key_status(body).unwrap_err(), "/key");
    }
}

#[test]
fn parse_members_page_reads_members_and_null_names() {
    let members = parse_members_page(MEMBERS_JSON).unwrap();
    assert_eq!(members.len(), 2);
    assert_eq!(members[0].id, "user_2dHF");
    assert_eq!(members[0].email, "jane.doe@example.com");
    assert_eq!(members[0].first_name.as_deref(), Some("Jane"));
    assert_eq!(members[0].role, "org:admin");
    assert_eq!(members[1].first_name, None);
    assert_eq!(members[1].last_name, None);
}

#[test]
fn parse_members_page_returns_an_empty_vector_for_the_last_page() {
    assert!(
        parse_members_page(r#"{"data": [], "total_count": 0}"#)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn parse_members_page_rejects_malformed_pages_and_wrong_types() {
    for body in [
        "not json",
        r#"{"total_count": 1}"#,
        r#"{"data": {}}"#,
        r#"{"data": ["user"]}"#,
        r#"{"data": [{"id": 5, "email": "e", "role": "org:member"}]}"#,
        r#"{"data": [{"id": "u", "email": "e", "first_name": 1, "role": "org:member"}]}"#,
        r#"{"data": [{"id": "u", "email": "e", "role": null}]}"#,
    ] {
        check_api_error(
            &parse_members_page(body).unwrap_err(),
            "/organization/members",
        );
    }
}

#[test]
fn parse_keys_page_reads_enabled_disabled_and_expired_keys() {
    let keys = parse_keys_page(KEYS_JSON).unwrap();
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0].name, "Production");
    assert!(!keys[0].disabled);
    assert_eq!(keys[0].expires_at, None);
    assert!(keys[1].disabled);
    assert_eq!(keys[1].expires_at.as_deref(), Some("2025-01-01T00:00:00Z"));
    assert_eq!(keys[1].limit, None);
}

#[test]
fn parse_keys_page_returns_an_empty_vector_for_the_last_page() {
    assert!(parse_keys_page(r#"{"data": []}"#).unwrap().is_empty());
}

#[test]
fn parse_keys_page_rejects_malformed_pages() {
    for body in [
        "{",
        r#"{"data": {}}"#,
        r#"{"data": [5]}"#,
        r#"{"data": [{"hash": "h", "label": "l", "name": "n", "disabled": "no"}]}"#,
        r#"{"data": [{"label": "l", "name": "n", "disabled": false}]}"#,
        r#"{"data": [{"hash": "h", "label": "l", "name": "n", "disabled": false,
                        "usage": "3"}]}"#,
    ] {
        check_api_error(&parse_keys_page(body).unwrap_err(), "/keys");
    }
}

#[test]
fn format_keys_states_the_scope_and_lists_every_key() {
    let text = format_keys(&parse_keys_page(KEYS_JSON).unwrap());
    assert!(text.starts_with(
        "API keys in this management key's workspace (an organization-scoped key lists its \
         default workspace), disabled and expired included:\n"
    ));
    assert!(text.contains("Old laptop"));
    assert!(text.contains("disabled"));
    assert!(text.contains("2025-01-01"));
    assert!(!text.contains("f01d52606dc8f0a8"));
    assert!(!text.contains(" \n"));
}

#[test]
fn format_keys_aligns_columns_by_the_widest_cell() {
    let text = format_keys(&parse_keys_page(KEYS_JSON).unwrap());
    let table: Vec<&str> = text.lines().skip(1).collect();
    assert_eq!(
        table,
        [
            "NAME        LABEL                STATUS    CREATED     EXPIRES     TODAY    WEEK     \
             MONTH     TOTAL     LIMIT      REMAINING",
            "Production  sk-or-v1-0e6...1c96  enabled   2025-08-24  n/a         $0.5000  $2.0000  \
             $10.0000  $25.5000  $100.0000  $74.5000",
            "Old laptop  sk-or-v1-111...2222  disabled  2024-01-02  2025-01-01  $0.0000  $0.0000  \
             $0.0000   $3.0000   n/a        n/a",
        ]
    );
}

#[test]
fn activity_tables_are_terminal_safe_and_aligned_by_displayed_text() {
    let rows = [
        ActivityRow {
            date: "2026-11-08".to_owned(),
            model: "m\u{1b}[1m".to_owned(),
            provider: "P".to_owned(),
            requests: 1_234_567,
            prompt_tokens: 5,
            completion_tokens: 6,
            reasoning_tokens: 7,
            usage: 0.5,
        },
        ActivityRow {
            date: "2026-11-07".to_owned(),
            model: "mo\u{9b}el".to_owned(),
            provider: "Prov".to_owned(),
            requests: 1,
            prompt_tokens: 2,
            completion_tokens: 3,
            reasoning_tokens: 4,
            usage: 0.00001,
        },
    ];
    assert_eq!(
        format_activity(&rows, 3, TODAY),
        "OpenRouter activity from 2026-11-06 to 2026-11-08 UTC (3 completed days; today, \
         2026-11-09, is not included)\n\
         DATE        MODEL  PROVIDER  REQUESTS   PROMPT  COMPLETION  REASONING  COST\n\
         2026-11-08  m [1m  P         1,234,567  5       6           7          $0.5000\n\
         2026-11-07  mo el  Prov      1          2       3           4          $0.00001\n\
         Total: 1,234,568 requests; 7 prompt, 9 completion and 11 reasoning tokens; $0.5000\n"
    );
}

#[test]
fn format_keys_reports_an_empty_workspace() {
    assert!(format_keys(&[]).ends_with("No API keys.\n"));
}

#[test]
fn parse_credits_and_format_credits_show_purchased_used_and_remaining() {
    let credits = parse_credits(CREDITS_JSON).unwrap();
    assert_eq!(credits.total_credits, 100.5);
    assert_eq!(credits.total_usage, 25.75);
    let text = format_credits(&credits);
    assert!(text.contains("Purchased:          $100.5000\n"));
    assert!(text.contains("Used:               $25.7500\n"));
    assert!(text.contains("Remaining:          $74.7500\n"));
}

#[test]
fn remaining_credit_removes_cancellation_noise() {
    let credits = Credits {
        total_credits: 10.0,
        total_usage: 10.000_000_000_000_002,
    };
    assert_eq!(remaining_credit(&credits), 0.0);
    assert!(format_credits(&credits).contains("Remaining:          $0.0000\n"));
    let real = Credits {
        total_credits: 10.0,
        total_usage: 10.5,
    };
    assert_eq!(remaining_credit(&real), -0.5);
}

#[test]
fn parse_credits_rejects_missing_null_and_wrong_typed_totals() {
    for body in [
        "null",
        r#"{"data": {"total_credits": 1}}"#,
        r#"{"data": {"total_credits": null, "total_usage": 1}}"#,
        r#"{"data": {"total_credits": "1", "total_usage": 1}}"#,
    ] {
        check_api_error(&parse_credits(body).unwrap_err(), "/credits");
    }
}

#[test]
fn parse_activity_reads_rows_and_keeps_reasoning_tokens_separate() {
    let rows = parse_activity(ACTIVITY_JSON).unwrap();
    assert_eq!(rows.len(), 2);
    let row = &rows[0];
    assert_eq!(row.date, "2026-11-08");
    assert_eq!(row.provider, "OpenAI");
    assert_eq!(row.requests, 5);
    assert_eq!(row.completion_tokens, 125);
    assert_eq!(row.reasoning_tokens, 25);
    assert_eq!(rows[1].date, "2026-11-07");
    assert_eq!(rows[1].provider, "Azure");
    assert_eq!(rows[1].usage, 0.0);
}

#[test]
fn parse_errors_name_the_row_field_and_json_type_but_never_a_value() {
    let detail = |body: &str| {
        let error = parse_activity(body).unwrap_err();
        assert_eq!(error.code, Exit::Api);
        let prefix = "unexpected response from GET /activity: ";
        assert!(error.message.starts_with(prefix), "{}", error.message);
        error.message[prefix.len()..].to_owned()
    };
    let with = |key: &str, value: Value| {
        let mut row = wire_activity_row("2026-11-08", 1);
        row[key] = value;
        activity_body(&[wire_activity_row("2026-11-07", 1), row])
    };
    let largest: u64 = 9_223_372_036_854_775_807;
    assert_eq!(
        detail(&with("usage", json!("secret-value"))),
        "row 2: field usage is string, expected a number"
    );
    assert_eq!(
        detail(&with("requests", json!(1.5))),
        "row 2: field requests is number, expected a whole number"
    );
    assert_eq!(
        detail(&with("requests", json!(largest + 1))),
        "row 2: field requests is out of range"
    );
    assert_eq!(
        detail(&with("model", Value::Null)),
        "row 2: field model is null or missing"
    );
    assert_eq!(
        detail(&with("provider_name", json!([]))),
        "row 2: field provider_name is array, expected a string"
    );
    assert_eq!(
        detail("not json"),
        "the reply is not a JSON object with a data member"
    );
    assert_eq!(
        detail("[]"),
        "the reply is not a JSON object with a data member"
    );
    assert_eq!(
        detail(r#"{"error": {}}"#),
        "the reply is not a JSON object with a data member"
    );
    assert_eq!(
        detail(r#"{"data": null}"#),
        "data is null, expected an array"
    );
    assert_eq!(
        detail(r#"{"data": {}}"#),
        "data is object, expected an array"
    );
    assert_eq!(
        detail(r#"{"data": [{}, 1]}"#),
        "row 1: field date is null or missing"
    );
    assert_eq!(
        detail(&activity_body(&[
            wire_activity_row("2026-11-08", 1),
            json!(1)
        ])),
        "row 2 is not an object"
    );

    let mut missing = wire_activity_row("2026-11-08", 1);
    missing.as_object_mut().unwrap().remove("usage");
    assert_eq!(
        detail(&activity_body(&[missing])),
        "row 1: field usage is null or missing"
    );

    let at_limit = parse_activity(with("requests", json!(largest))).unwrap();
    assert_eq!(at_limit[1].requests, i64::MAX);

    let leaked = parse_activity(with("usage", json!("secret-value")))
        .unwrap_err()
        .message;
    assert!(!leaked.contains("secret-value"));
}

#[test]
fn negative_counts_are_named_as_negative() {
    let mut row = wire_activity_row("2026-11-08", 1);
    row["prompt_tokens"] = json!(-3);
    let error = parse_activity(activity_body(&[row])).unwrap_err();
    assert_eq!(
        error.message,
        "unexpected response from GET /activity: row 1: field prompt_tokens is negative"
    );
}

#[test]
fn object_replies_name_the_field_and_a_data_member_of_the_wrong_type() {
    assert_eq!(
        parse_credits(r#"{"data": {"total_credits": "1", "total_usage": 0}}"#)
            .unwrap_err()
            .message,
        "unexpected response from GET /credits: field total_credits is string, expected a number"
    );
    assert_eq!(
        parse_credits(r#"{"data": []}"#).unwrap_err().message,
        "unexpected response from GET /credits: data is array, expected an object"
    );
    assert_eq!(
        parse_key_status(r#"{"data": "x"}"#).unwrap_err().message,
        "unexpected response from GET /key: data is string, expected an object"
    );
}

#[test]
fn parse_activity_accepts_empty_data_and_rejects_malformed_numbers() {
    assert!(parse_activity(r#"{"data": []}"#).unwrap().is_empty());
    for body in [
        "[]",
        r#"{"data": [{"date": "2026-11-08", "model": "m", "provider_name": "p",
                    "requests": 1.5, "prompt_tokens": 1, "completion_tokens": 1,
                    "reasoning_tokens": 0, "usage": 0}]}"#,
        r#"{"data": [{"date": "2026-11-08", "model": "m", "provider_name": "p",
                    "requests": 1, "prompt_tokens": "50", "completion_tokens": 1,
                    "reasoning_tokens": 0, "usage": 0}]}"#,
        r#"{"data": [{"date": "2026-11-08", "model": "m", "provider_name": "p",
                    "requests": 1, "prompt_tokens": 1, "completion_tokens": 1,
                    "reasoning_tokens": 99999999999999999999, "usage": 0}]}"#,
        r#"{"data": [{"date": "2026-11-08", "model": "m", "provider_name": "p",
                    "requests": 1, "prompt_tokens": 1, "completion_tokens": 1,
                    "usage": 0}]}"#,
    ] {
        check_api_error(&parse_activity(body).unwrap_err(), "/activity");
    }
}

#[test]
fn a_byte_order_mark_before_the_reply_is_skipped() {
    let body = format!("\u{feff}{CREDITS_JSON}");
    assert_eq!(parse_credits(body).unwrap().total_usage, 25.75);
}

#[test]
fn summarize_activity_keeps_completed_days_in_the_window_only() {
    let summary = summarize_activity(&window_rows(), WINDOW_DAYS, TODAY);
    let dates: Vec<&str> = summary.iter().map(|row| row.date.as_str()).collect();
    assert_eq!(dates, ["2026-11-08", "2026-11-08", "2026-11-06"]);
}

#[test]
fn summarize_activity_sums_rows_sharing_date_model_and_provider_costliest_first() {
    let summary = summarize_activity(&window_rows(), WINDOW_DAYS, TODAY);
    assert_eq!(summary.len(), 3);
    assert_eq!(summary[0].provider, "Azure");
    let openai = &summary[1];
    assert_eq!(openai.provider, "OpenAI");
    assert_eq!(openai.requests, 5);
    assert_eq!(openai.reasoning_tokens, 5);
    assert!((openai.usage - 0.5).abs() < 1e-12);
}

#[test]
fn summarize_activity_with_one_day_keeps_only_yesterday() {
    let summary = summarize_activity(&window_rows(), 1, TODAY);
    assert_eq!(summary.len(), 2);
    assert_eq!(summary[0].date, "2026-11-08");
    assert_eq!(summary[1].date, "2026-11-08");
}

#[test]
fn summarize_activity_clamps_days_and_needs_a_valid_today() {
    let rows = vec![
        activity("2026-10-09", "OpenAI", 1, 0.25),
        activity("2026-10-10", "A", 1, 0.25),
    ];
    assert_eq!(summarize_activity(&rows, 99, TODAY).len(), 1);
    assert_eq!(summarize_activity(&window_rows(), 0, TODAY).len(), 2);
    assert!(summarize_activity(&window_rows(), WINDOW_DAYS, "2026-11-9").is_empty());
}

#[test]
fn format_activity_states_the_range_and_totals_the_window() {
    let text = format_activity(&window_rows(), WINDOW_DAYS, TODAY);
    assert!(text.starts_with(
        "OpenRouter activity from 2026-11-06 to 2026-11-08 UTC (3 completed days; today, \
         2026-11-09, is not included)\n"
    ));
    assert!(text.contains("REASONING"));
    assert!(text.contains("Azure"));
    assert!(text.ends_with(
        "Total: 10 requests; 10 prompt, 10 completion and 10 reasoning tokens; $1.5000\n"
    ));
}

#[test]
fn format_activity_reports_an_empty_window_with_a_zero_total() {
    let text = format_activity(&[], WINDOW_DAYS, TODAY);
    assert!(text.contains("No activity in this range.\n"));
    assert!(
        text.ends_with(
            "Total: 0 requests; 0 prompt, 0 completion and 0 reasoning tokens; $0.0000\n"
        )
    );
    assert!(
        format_activity(&[], WINDOW_DAYS, "soon")
            .starts_with("OpenRouter activity for the 3 completed UTC days before soon\n")
    );
}

#[test]
fn with_commas_groups_thousands_and_keeps_the_sign() {
    for (value, expected) in [
        (0, "0"),
        (999, "999"),
        (1_000, "1,000"),
        (1_234_567, "1,234,567"),
        (-1_234, "-1,234"),
        (-1_234_567, "-1,234,567"),
        (-123, "-123"),
        (i64::MIN, "-9,223,372,036,854,775,808"),
    ] {
        assert_eq!(with_commas(value), expected);
    }
}

#[test]
fn api_error_message_reads_only_a_non_empty_error_message_string() {
    assert_eq!(
        api_error_message(r#"{"error":{"code":403,"message":"Only management keys"}}"#).as_deref(),
        Some("Only management keys")
    );
    assert_eq!(
        api_error_message(r#"{"error":{"code":401,"message":"x"}}"#).as_deref(),
        Some("x")
    );
    for body in [
        "",
        "not json",
        "[]",
        r#"{"message":"top level"}"#,
        r#"{"error":"text"}"#,
        r#"{"error":{"code":403}}"#,
        r#"{"error":{"message":""}}"#,
        r#"{"error":{"message":403}}"#,
        r#"{"error":{"message":null}}"#,
    ] {
        assert_eq!(api_error_message(body), None, "{body}");
    }
    assert_eq!(
        api_error_message(b"{\"error\":{\"message\":\"\xff\"}}"),
        None
    );
}

#[test]
fn provider_reason_gives_one_terminal_safe_line_of_at_most_400_characters() {
    let clean = provider_reason(r#"{"error":{"message":"denied\u001b[31m\nnext\tline"}}"#).unwrap();
    assert!(clean.starts_with("denied"));
    assert!(!clean.contains('\u{1b}'));
    assert!(!clean.contains('\n'));
    assert!(!clean.contains('\t'));

    let long_message = "a".repeat(1000);
    let cut = provider_reason(json!({"error": {"message": long_message}}).to_string()).unwrap();
    assert_eq!(cut.len(), 403);
    assert!(cut.ends_with("..."));

    assert_eq!(provider_reason("not json"), None);
}
