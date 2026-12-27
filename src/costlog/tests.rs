use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::*;

const QUARTER: f64 = 0.25;
const HALF: f64 = 0.5;
const EIGHTH: f64 = 0.125;

fn record_line(record: &Value) -> String {
    format!("{record}\n")
}

fn pending_info(call_id: &str, time: &str, model_id: &str) -> PendingInfo {
    PendingInfo {
        call_id: call_id.to_owned(),
        time: time.to_owned(),
        cwd: "/work".to_owned(),
        requested_model: "alias".to_owned(),
        model_id: model_id.to_owned(),
        privacy: "zdr".to_owned(),
        answer_path: format!("/state/answers/{call_id}.md"),
        ..PendingInfo::default()
    }
}

fn pending_line(call_id: &str, time: &str, model_id: &str) -> String {
    record_line(&pending_record(&pending_info(call_id, time, model_id)))
}

fn result_line(call_id: &str, cost: Option<f64>) -> String {
    let info = ResultInfo {
        call_id: call_id.to_owned(),
        outcome: "complete".to_owned(),
        provider: Some("Provider A".to_owned()),
        usage: Usage {
            cost,
            ..Usage::default()
        },
        ..ResultInfo::default()
    };
    record_line(&result_record(&info))
}

fn generation_line(call_id: &str, generation_id: &str) -> String {
    record_line(&generation_record(&GenerationInfo {
        call_id,
        generation_id,
    }))
}

fn resolved_line(call_id: &str, cost: Option<f64>) -> String {
    let stats = GenerationStats {
        total_cost: cost,
        provider: Some("Provider B".to_owned()),
        ..GenerationStats::default()
    };
    record_line(&resolved_record(call_id, &stats))
}

fn fold(contents: &str, since_iso: &str) -> SpendReport {
    fold_log(&SpendQuery {
        contents: contents.as_bytes(),
        since_iso,
    })
}

fn private_tempdir() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    temp
}

fn cost_log(dir: &Path) -> CostLog {
    CostLog::new(dir.join("costs.jsonl"), dir.join("costs.lock"))
}

#[test]
fn new_call_id_is_32_lowercase_hex_characters_and_unique() {
    let first = new_call_id();
    assert_eq!(first.len(), 32);
    assert!(
        first
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    );
    assert_ne!(first, new_call_id());
}

#[test]
fn utc_now_iso_has_second_precision_and_a_z_suffix() {
    let now = utc_now_iso();
    assert_eq!(now.len(), 20);
    assert_eq!(now.as_bytes()[10], b'T');
    assert!(now.ends_with('Z'));
}

#[test]
fn record_builders_write_unknown_values_as_null_and_zero_as_zero() {
    let mut info = pending_info("abc", "2026-11-09T10:00:00Z", "vendor/model");
    let pending = pending_record(&info);
    assert_eq!(pending["v"], 1);
    assert_eq!(pending["type"], "pending");
    assert_eq!(pending["call_id"], "abc");
    assert_eq!(pending["time"], "2026-11-09T10:00:00Z");
    assert_eq!(pending["model_id"], "vendor/model");
    assert!(pending["effort"].is_null());
    assert!(pending["session"].is_null());
    info.effort = Some("high".to_owned());
    info.session = Some("review".to_owned());
    let with_options = pending_record(&info);
    assert_eq!(with_options["effort"], "high");
    assert_eq!(with_options["session"], "review");

    let mut result = ResultInfo {
        call_id: "abc".to_owned(),
        outcome: "complete".to_owned(),
        ..ResultInfo::default()
    };
    let unknown = result_record(&result);
    assert_eq!(unknown["type"], "result");
    assert!(unknown["cost"].is_null());
    assert!(unknown["prompt_tokens"].is_null());
    assert!(unknown["cache_write_tokens"].is_null());
    assert!(unknown["provider"].is_null());
    assert_eq!(unknown.get("service_tier"), Some(&Value::Null));
    assert!(unknown["time"].is_string());
    result.usage.cost = Some(0.0);
    result.usage.prompt_tokens = Some(0);
    result.service_tier = Some("flex".to_owned());
    let zero = result_record(&result);
    assert_eq!(zero["service_tier"], "flex");
    assert!(zero["cost"].is_number());
    assert_eq!(zero["cost"], 0.0);
    assert!(zero["prompt_tokens"].is_i64());
    assert_eq!(zero["prompt_tokens"], 0);

    let generation = generation_record(&GenerationInfo {
        call_id: "abc",
        generation_id: "gen-1",
    });
    assert_eq!(generation["type"], "generation");
    assert_eq!(generation["generation_id"], "gen-1");

    let stats = GenerationStats {
        total_cost: Some(QUARTER),
        service_tier: Some("priority".to_owned()),
        ..GenerationStats::default()
    };
    let resolved = resolved_record("abc", &stats);
    assert_eq!(resolved["service_tier"], "priority");
    assert_eq!(resolved["type"], "resolved");
    assert_eq!(resolved["total_cost"], QUARTER);
    assert!(resolved["provider"].is_null());
}

#[test]
fn records_serialize_compactly_with_sorted_keys() {
    let line = record_line(&pending_record(&pending_info(
        "c1",
        "2026-11-09T10:00:00Z",
        "m",
    )));
    assert_eq!(
        line,
        "{\"answer_path\":\"/state/answers/c1.md\",\"call_id\":\"c1\",\"cwd\":\"/work\",\
         \"effort\":null,\"model_id\":\"m\",\"privacy\":\"zdr\",\"requested_model\":\"alias\",\
         \"session\":null,\"time\":\"2026-11-09T10:00:00Z\",\"type\":\"pending\",\"v\":1}\n"
    );
}

#[test]
fn parse_generation_maps_the_data_fields() {
    let stats = parse_generation(concat!(
        r#"{"data":{"total_cost":0.25,"provider_name":"Google Vertex","model":"vendor/model","#,
        r#""finish_reason":"stop","native_tokens_prompt":1200,"native_tokens_completion":300,"#,
        r#""native_tokens_cached":64,"native_tokens_reasoning":null}}"#,
    ))
    .unwrap();
    assert_eq!(stats.total_cost, Some(QUARTER));
    assert_eq!(stats.provider.as_deref(), Some("Google Vertex"));
    assert_eq!(stats.model.as_deref(), Some("vendor/model"));
    assert_eq!(stats.finish_reason.as_deref(), Some("stop"));
    assert_eq!(stats.usage.prompt_tokens, Some(1200));
    assert_eq!(stats.usage.completion_tokens, Some(300));
    assert_eq!(stats.usage.cached_tokens, Some(64));
    assert_eq!(stats.usage.reasoning_tokens, None);
    assert_eq!(stats.usage.cost, None);
}

#[test]
fn parse_generation_keeps_a_null_cost_unknown_and_rejects_bodies_without_data() {
    assert_eq!(
        parse_generation(r#"{"data":{"total_cost":null}}"#)
            .unwrap()
            .total_cost,
        None
    );

    let no_data = parse_generation(r#"{"error":{"code":404}}"#).unwrap_err();
    assert_eq!(no_data.code, Exit::Api);
    assert_eq!(
        no_data.message,
        "the generation lookup response has no data object"
    );

    let not_json = parse_generation("<html>").unwrap_err();
    assert_eq!(not_json.code, Exit::Api);
    assert_eq!(
        not_json.message,
        "the generation lookup returned a body that is not a JSON object"
    );
}

#[test]
fn fold_log_leaves_a_call_with_only_a_pending_record_unresolved() {
    let report = fold(
        &pending_line("c1", "2026-11-09T10:00:00Z", "vendor/model"),
        "",
    );
    assert_eq!(report.calls.len(), 1);
    assert_eq!(report.calls[0].state, "pending");
    assert_eq!(report.calls[0].cost, None);
    assert_eq!(report.unresolved.len(), 1);
    assert_eq!(report.unresolved[0].call_id, "c1");
    assert_eq!(report.known_total, 0.0);
}

#[test]
fn fold_log_uses_the_stream_cost_when_the_result_has_one() {
    let log = pending_line("c1", "2026-11-09T10:00:00Z", "vendor/model")
        + &result_line("c1", Some(QUARTER));
    let report = fold(&log, "");
    assert_eq!(report.calls.len(), 1);
    assert_eq!(report.calls[0].state, "complete");
    assert_eq!(report.calls[0].cost, Some(QUARTER));
    assert_eq!(report.calls[0].provider.as_deref(), Some("Provider A"));
    assert_eq!(report.calls[0].model, "vendor/model");
    assert_eq!(report.known_total, QUARTER);
    assert!(report.unresolved.is_empty());
}

#[test]
fn fold_log_counts_a_resolved_charge_once_and_never_adds_it_to_a_stream_cost() {
    let resolved_twice = pending_line("c1", "2026-11-09T10:00:00Z", "vendor/model")
        + &result_line("c1", None)
        + &resolved_line("c1", Some(HALF))
        + &resolved_line("c1", Some(HALF));
    let resolved = fold(&resolved_twice, "");
    assert_eq!(resolved.calls.len(), 1);
    assert_eq!(resolved.calls[0].cost, Some(HALF));
    assert_eq!(resolved.calls[0].provider.as_deref(), Some("Provider A"));
    assert_eq!(resolved.known_total, HALF);
    assert!(resolved.unresolved.is_empty());

    let both = pending_line("c2", "2026-11-09T10:00:00Z", "vendor/model")
        + &result_line("c2", Some(QUARTER))
        + &resolved_line("c2", Some(HALF));
    assert_eq!(fold(&both, "").known_total, QUARTER);

    let still_unknown =
        pending_line("c3", "2026-11-09T10:00:00Z", "vendor/model") + &result_line("c3", None);
    let unknown = fold(&still_unknown, "");
    assert_eq!(unknown.unresolved.len(), 1);
    assert_eq!(unknown.unresolved[0].state, "complete");
}

#[test]
fn fold_log_reports_corrupt_lines_by_number_and_keeps_the_valid_records() {
    let log = pending_line("c1", "2026-11-09T10:00:00Z", "vendor/model")
        + "not json\n"
        + "\n"
        + r#"{"v":1,"type":"result"}"#
        + "\n"
        + &result_line("c1", Some(QUARTER))
        + r#"{"v":1,"type":"pend"#;
    let report = fold(&log, "");
    assert_eq!(report.corrupt_lines, [2, 4, 6]);
    assert_eq!(report.calls.len(), 1);
    assert_eq!(report.known_total, QUARTER);
}

#[test]
fn a_line_that_is_not_utf8_is_one_corrupt_line() {
    let mut log = pending_line("c1", "2026-11-09T10:00:00Z", "vendor/model").into_bytes();
    log.extend_from_slice(b"{\"v\":1,\"type\":\"pending\",\"call_id\":\"\xff\"}\n");
    log.extend_from_slice(result_line("c1", Some(QUARTER)).as_bytes());
    let report = fold_log(&SpendQuery {
        contents: &log,
        since_iso: "",
    });
    assert_eq!(report.corrupt_lines, [2]);
    assert_eq!(report.known_total, QUARTER);
}

#[test]
fn fold_log_reads_records_written_with_other_number_spellings() {
    // Other writers of the shared log spell numbers differently (1.23e-05, a token count of
    // u64::MAX) and may end a line with CRLF; such lines must read the same.
    let log = concat!(
        r#"{"answer_path":"/s/a.md","call_id":"x1","cwd":"/w","effort":null,"model_id":"v/m","#,
        r#""privacy":"zdr","requested_model":"m","session":null,"time":"2026-11-09T10:00:00Z","#,
        r#""type":"pending","v":1}"#,
        "\r\n",
        r#"{"cache_write_tokens":null,"cached_tokens":null,"call_id":"x1","completion_tokens":3,"#,
        r#""cost":1.23e-05,"error_type":null,"finish_reason":"stop","latency_ms":1200,"#,
        r#""outcome":"complete","prompt_tokens":18446744073709551615,"provider":"P","#,
        r#""reasoning_tokens":null,"served_model":"v/m","time":"2026-11-09T10:00:05Z","#,
        r#""type":"result","v":1}"#,
        "\n",
    );
    let report = fold(log, "");
    assert!(report.corrupt_lines.is_empty());
    assert_eq!(report.calls.len(), 1);
    assert_eq!(report.calls[0].cost, Some(1.23e-05));
    assert_eq!(report.calls[0].provider.as_deref(), Some("P"));
}

#[test]
fn fold_log_uses_the_earliest_record_time_when_the_pending_record_is_missing() {
    let log = concat!(
        r#"{"v":1,"type":"result","call_id":"c9","time":"2026-11-08T09:00:00Z","outcome":"error","#,
        r#""cost":null}"#,
        "\n",
        r#"{"v":1,"type":"generation","call_id":"c9","time":"2026-11-08T08:00:00Z","#,
        r#""generation_id":"g"}"#,
        "\n",
    );
    let report = fold(log, "");
    assert_eq!(report.calls.len(), 1);
    assert_eq!(report.calls[0].time, "2026-11-08T08:00:00Z");
    assert_eq!(report.calls[0].state, "error");
}

#[test]
fn fold_log_filters_by_since_and_totals_by_day_and_by_model() {
    let log = [
        pending_line("old", "2026-11-01T10:00:00Z", "vendor/a"),
        result_line("old", Some(HALF)),
        pending_line("day1", "2026-11-08T10:00:00Z", "vendor/a"),
        result_line("day1", Some(QUARTER)),
        pending_line("day2a", "2026-11-09T10:00:00Z", "vendor/a"),
        result_line("day2a", Some(EIGHTH)),
        pending_line("day2b", "2026-11-09T11:00:00Z", "vendor/b"),
        result_line("day2b", Some(QUARTER)),
    ]
    .concat();
    let report = fold(&log, "2026-11-08T10:00:00Z");
    assert_eq!(report.calls.len(), 3);
    assert_eq!(report.calls[0].call_id, "day1");
    assert_eq!(report.calls[1].call_id, "day2a");
    assert_eq!(report.calls[2].call_id, "day2b");
    assert_eq!(report.known_total, QUARTER + EIGHTH + QUARTER);
    assert_eq!(report.cost_by_day.len(), 2);
    assert_eq!(report.cost_by_day["2026-11-08"], QUARTER);
    assert_eq!(report.cost_by_day["2026-11-09"], EIGHTH + QUARTER);
    assert_eq!(report.cost_by_model.len(), 2);
    assert_eq!(report.cost_by_model["vendor/a"], QUARTER + EIGHTH);
    assert_eq!(report.cost_by_model["vendor/b"], QUARTER);

    assert_eq!(fold(&log, "").calls.len(), 4);
}

#[test]
fn format_spend_lists_totals_unresolved_calls_and_corrupt_lines() {
    let log = pending_line("c1", "2026-11-09T10:00:00Z", "vendor/a")
        + &result_line("c1", Some(QUARTER))
        + &pending_line("c2", "2026-11-09T11:00:00Z", "vendor/b")
        + "junk\n";
    let text = format_spend(&fold(&log, ""));
    assert!(text.contains("$0.2500"));
    assert!(text.contains("2026-11-09"));
    assert!(text.contains("vendor/a"));
    assert!(text.contains("Unresolved"));
    assert!(text.contains("c2"));
    assert!(text.contains("not counted): 4\n"));
}

#[test]
fn format_spend_lays_out_every_section() {
    let log = pending_line("c1", "2026-11-09T10:00:00Z", "vendor/a")
        + &result_line("c1", Some(QUARTER))
        + "junk\n"
        + &pending_line("c2", "2026-11-10T11:00:00Z", "vendor/b")
        + "{}\n";
    assert_eq!(
        format_spend(&fold(&log, "")),
        "Known spend: $0.2500 across 2 calls (1 unresolved)\n\
         \n\
         By day:\n  2026-11-09  $0.2500\n\
         \n\
         By model:\n  vendor/a  $0.2500\n\
         \n\
         Unresolved calls (no result yet, or cost unknown):\n\
         \x20 c2  2026-11-10T11:00:00Z  vendor/b  pending\n\
         \n\
         Corrupt log lines (not valid records, not counted): 3, 5\n"
    );
}

#[test]
fn format_cost_line_shows_known_values_with_separators_and_only_nonzero_breakdowns() {
    let mut result = ResultInfo {
        served_model: Some("google/gemini-4-argon".to_owned()),
        provider: Some("Google Vertex".to_owned()),
        usage: Usage {
            cost: Some(0.0412),
            prompt_tokens: Some(18_204),
            cached_tokens: Some(0),
            completion_tokens: Some(3_911),
            reasoning_tokens: Some(2_870),
            ..Usage::default()
        },
        ..ResultInfo::default()
    };
    assert_eq!(
        format_cost_line(&result, "requested/model"),
        "cost $0.0412 | google/gemini-4-argon via Google Vertex | in 18,204 | out 3,911 \
         (reasoning 2,870)"
    );

    result.usage.cached_tokens = Some(12_000);
    result.usage.reasoning_tokens = Some(0);
    assert_eq!(
        format_cost_line(&result, "requested/model"),
        "cost $0.0412 | google/gemini-4-argon via Google Vertex | in 18,204 (cached 12,000) | \
         out 3,911"
    );

    result.usage.cost = Some(0.000_012_3);
    result.usage.prompt_tokens = Some(1_234_567);
    let tiny = format_cost_line(&result, "requested/model");
    assert!(tiny.starts_with("cost $0.00001 |"));
    assert!(tiny.contains("in 1,234,567 "));
}

#[test]
fn format_cost_line_prints_unknown_totals_as_unknown_and_omits_unknown_breakdowns() {
    assert_eq!(
        format_cost_line(&ResultInfo::default(), "vendor/model"),
        "cost unknown | vendor/model via unknown provider | in unknown | out unknown"
    );
}

#[test]
fn cost_log_append_writes_one_private_json_line_per_record() {
    let temp = private_tempdir();
    let dir = temp.path().join("log");
    let log = cost_log(&dir);
    log.append(
        &generation_record(&GenerationInfo {
            call_id: "c1",
            generation_id: "g1",
        }),
        None,
    )
    .unwrap();
    log.append(
        &generation_record(&GenerationInfo {
            call_id: "c1",
            generation_id: "g2",
        }),
        None,
    )
    .unwrap();
    let mode = |path: &Path| {
        std::fs::symlink_metadata(path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    };
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(log.file()), 0o600);
    let contents = std::fs::read(log.file()).unwrap();
    let report = fold_log(&SpendQuery {
        contents: &contents,
        since_iso: "",
    });
    assert!(report.corrupt_lines.is_empty());
    assert_eq!(report.calls.len(), 1);
    assert_eq!(report.calls[0].call_id, "c1");
    assert_eq!(contents.iter().filter(|byte| **byte == b'\n').count(), 2);
}

#[test]
fn cost_log_append_keeps_a_record_whose_text_was_repaired_from_invalid_utf8() {
    let temp = private_tempdir();
    let log = cost_log(&temp.path().join("log"));
    let mut info = pending_info("c1", "2026-11-09T10:00:00Z", "vendor/model");
    info.cwd = String::from_utf8_lossy(b"/work/bad\xff/dir").into_owned();
    let record = pending_record(&info);
    log.append(&record, None).unwrap();
    let contents = std::fs::read(log.file()).unwrap();
    let report = fold_log(&SpendQuery {
        contents: &contents,
        since_iso: "",
    });
    assert!(report.corrupt_lines.is_empty());
    assert_eq!(report.calls.len(), 1);
    assert_eq!(report.calls[0].call_id, "c1");
    let stored: Value = serde_json::from_slice(&contents).unwrap();
    assert_eq!(stored["cwd"], "/work/bad\u{fffd}/dir");
}

#[test]
fn fold_log_carries_the_generation_id_onto_the_call() {
    let log = pending_line("c1", "2026-11-09T10:00:00Z", "vendor/model")
        + &generation_line("c1", "gen-1")
        + &result_line("c1", Some(QUARTER));
    let report = fold(&log, "");
    assert_eq!(report.calls.len(), 1);
    assert_eq!(report.calls[0].generation_id.as_deref(), Some("gen-1"));
    assert!(report.unresolved.is_empty());
}

#[test]
fn a_call_killed_before_its_result_is_unresolved_with_its_generation_id() {
    let log = pending_line("c1", "2026-11-09T10:00:00Z", "vendor/model")
        + &generation_line("c1", "gen-1");
    let report = fold(&log, "");
    assert_eq!(report.unresolved.len(), 1);
    assert_eq!(report.unresolved[0].call_id, "c1");
    assert_eq!(report.unresolved[0].state, "pending");
    assert_eq!(report.unresolved[0].generation_id.as_deref(), Some("gen-1"));
    assert_eq!(report.unresolved[0].cost, None);
}

#[test]
fn fold_log_keeps_the_first_non_empty_generation_id() {
    let log = pending_line("c1", "2026-11-09T10:00:00Z", "vendor/model")
        + &generation_line("c1", "")
        + &generation_line("c1", "gen-first")
        + &generation_line("c1", "gen-second");
    let report = fold(&log, "");
    assert_eq!(report.calls.len(), 1);
    assert_eq!(report.calls[0].generation_id.as_deref(), Some("gen-first"));

    let without = fold(&pending_line("c2", "2026-11-09T10:00:00Z", "m"), "");
    assert_eq!(without.calls.len(), 1);
    assert_eq!(without.calls[0].generation_id, None);
}

#[test]
fn a_generation_id_does_not_change_how_a_resolved_charge_is_counted() {
    let log = pending_line("c1", "2026-11-09T10:00:00Z", "vendor/model")
        + &generation_line("c1", "gen-1")
        + &result_line("c1", None)
        + &resolved_line("c1", Some(HALF))
        + &resolved_line("c1", Some(HALF));
    let report = fold(&log, "");
    assert_eq!(report.calls.len(), 1);
    assert_eq!(report.calls[0].generation_id.as_deref(), Some("gen-1"));
    assert_eq!(report.calls[0].cost, Some(HALF));
    assert_eq!(report.known_total, HALF);
    assert!(report.unresolved.is_empty());
}

#[test]
fn malformed_records_cannot_suppress_a_later_valid_charge() {
    let id = "charge";
    let pending = pending_line(id, "2026-11-09T10:00:00Z", "vendor/model");
    let changes: [(&str, Value); 5] = [
        ("cost", json!("unknown")),
        ("outcome", json!("invented")),
        ("v", json!(2)),
        ("time", json!("not-a-date")),
        ("cost", json!(-QUARTER)),
    ];
    for (key, value) in changes {
        let mut invalid: Value = serde_json::from_str(&result_line(id, Some(QUARTER))).unwrap();
        invalid[key] = value;
        let contents = pending.clone() + &record_line(&invalid) + &result_line(id, Some(QUARTER));
        let report = fold(&contents, "");
        assert_eq!(report.corrupt_lines.len(), 1, "{key}");
        assert!((report.known_total - QUARTER).abs() < 1e-12, "{key}");
        assert_eq!(report.calls.len(), 1, "{key}");
        assert_eq!(report.calls[0].state, "complete", "{key}");
    }
}

#[test]
fn ledger_snapshots_read_appended_data_and_distinguish_absence_from_invalid_files() {
    let temp = private_tempdir();
    let log = cost_log(temp.path());
    assert!(log.read_snapshot().unwrap().is_empty());
    let record = pending_record(&pending_info("a", "2026-11-09T10:00:00Z", "m"));
    log.append(&record, None).unwrap();
    assert_eq!(
        log.read_snapshot().unwrap(),
        record_line(&record).into_bytes()
    );

    let missing_dir = cost_log(&temp.path().join("absent"));
    assert!(missing_dir.read_snapshot().unwrap().is_empty());

    std::fs::set_permissions(log.file(), std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(log.read_snapshot().unwrap_err().code, Exit::Config);
}

#[test]
fn generation_token_counts_never_wrap_unsigned_input() {
    let stats = parse_generation(
        r#"{"data":{"total_cost":0,"native_tokens_prompt":18446744073709551615}}"#,
    )
    .unwrap();
    assert_eq!(stats.usage.prompt_tokens, None);
    assert_eq!(stats.total_cost, Some(0.0));
}

#[test]
fn accounting_records_share_one_absolute_cleanup_deadline() {
    let temp = private_tempdir();
    let log = cost_log(temp.path());
    let deadline = Instant::now() + Duration::from_millis(20);
    {
        let _held = FileLock::acquire(&temp.path().join("costs.lock"), false, None).unwrap();
        let first = log
            .append(
                &generation_record(&GenerationInfo {
                    call_id: "a",
                    generation_id: "g",
                }),
                Some(deadline),
            )
            .unwrap_err();
        assert_eq!(first.code, Exit::Interrupted);
    }
    // The deadline is exhausted even though the second record could acquire the lock now.
    let result = ResultInfo {
        call_id: "a".to_owned(),
        outcome: "interrupted".to_owned(),
        ..ResultInfo::default()
    };
    let second = log
        .append(&result_record(&result), Some(deadline))
        .unwrap_err();
    assert_eq!(second.code, Exit::Interrupted);
    assert!(!log.file().exists());
}

#[test]
fn try_append_refuses_a_held_lock_instead_of_waiting() {
    let temp = private_tempdir();
    let log = cost_log(temp.path());
    let _held = FileLock::acquire(&temp.path().join("costs.lock"), false, None).unwrap();
    let error = log
        .try_append(&generation_record(&GenerationInfo {
            call_id: "a",
            generation_id: "g",
        }))
        .unwrap_err();
    assert_eq!(error.code, Exit::Refused);
}

#[test]
fn an_invalid_ledger_generation_identifier_cannot_suppress_a_later_valid_one() {
    let contents = generation_line("a", "bad id") + &generation_line("a", "gen-valid");
    let report = fold(&contents, "");
    assert_eq!(report.calls.len(), 1);
    assert_eq!(report.calls[0].generation_id.as_deref(), Some("gen-valid"));
    assert_eq!(report.corrupt_lines.len(), 1);
}
