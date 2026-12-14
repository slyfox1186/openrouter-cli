use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::*;
use crate::error::{Exit, Result, fail};
use crate::fsutil::{atomic_write, ensure_private_dir};

// Small stand-in for GET /api/v1/models: a ":batch" duplicate, "~...-latest" rows with a present
// and a missing target, every reasoning shape, wrong-typed fields and entries without an id.
const CATALOG_JSON: &str = r#"{"data": [
  {"id": "google/gemini-4-argon", "name": "Google: Gemini 4 Argon",
   "canonical_slug": "google/gemini-4-argon-20261001", "created": 300,
   "context_length": 1048576, "top_provider": {"max_completion_tokens": 65536},
   "supported_parameters": ["reasoning", "max_tokens"], "expiration_date": null,
   "pricing": {"prompt": "0.000002", "completion": "0.000012",
               "input_cache_read": "0.0000001875", "overrides": [{"prompt": "0.000004"}]},
   "reasoning": {"mandatory": true, "supported_efforts": ["high", "low"],
                 "default_effort": "high"}},
  {"id": "google/gemini-4-argon:batch", "name": "Google: Gemini 4 Argon (batch)",
   "created": 300},
  {"id": "~google/gemini-pro-latest", "name": "Gemini Pro Latest", "created": 400,
   "alias_target": {"slug": "google/gemini-4-argon", "name": "Gemini 4 Argon"}},
  {"id": "~acme/widget-latest", "name": "Widget Latest", "created": 50,
   "alias_target": {"slug": "acme/widget-9", "name": "Widget 9"}},
  {"id": "openai/gpt-5.6-sol", "name": "OpenAI: GPT-5.6 Sol", "created": 100,
   "reasoning": {"mandatory": false, "supported_efforts": null}},
  {"id": "openai/gpt-6-sol", "name": "OpenAI: GPT-6 Sol", "created": 200,
   "reasoning": {"mandatory": false}, "expiration_date": "2026-12-31"},
  {"id": "openai/gpt-6-luna", "name": "OpenAI: GPT-6 Luna", "created": 250, "reasoning": null,
   "context_length": "large", "top_provider": {"max_completion_tokens": null},
   "pricing": "free"},
  {"name": "No id"},
  {"id": 7, "name": "Numeric id"},
  "junk"
]}"#;

// Shape of GET /api/v1/models/{author}/{slug}/endpoints.
const ENDPOINTS_JSON: &str = r#"{"data": {"id": "google/gemini-4-argon",
  "endpoints": [
    {"tag": "google-vertex/global", "provider_name": "Google",
     "pricing": {"prompt": "0.000002", "completion": "0.00001"},
     "context_length": 1048576, "max_completion_tokens": 943718, "service_tier": null,
     "status": 0},
    {"tag": "google-ai-studio/flex", "provider_name": "Google AI Studio",
     "pricing": {"prompt": "0.000001"}, "context_length": 1048576,
     "max_completion_tokens": null, "service_tier": "flex", "status": -2},
    {"provider_name": "No tag"},
    {"tag": 5, "provider_name": "Numeric tag"}
  ]}}"#;

const ENDPOINT_COUNT: usize = 2;
const DEGRADED_STATUS: i32 = -2;
const VERTEX_MAX_OUTPUT: i64 = 943_718;
// Header, one row per endpoint, then the --provider hint.
const ENDPOINT_TABLE_LINES: usize = 4;

const CATALOG_SIZE: usize = 6;
const ARGON_CONTEXT: i64 = 1_048_576;
const ARGON_MAX_OUTPUT: i64 = 65_536;
const DEFAULT_BUDGET: i64 = 64_000;
const BUDGET_ABOVE_ARGON: i64 = 100_000;
const DAY: Duration = Duration::from_secs(24 * 3_600);
const STALE_TIME: &str = "2000-01-01T00:00:00Z";
const UTC_LENGTH: usize = 20;

fn test_catalog() -> Vec<ModelInfo> {
    parse_catalog(CATALOG_JSON).expect("the test catalog parses")
}

fn model_named(models: &[ModelInfo], model_id: &str) -> ModelInfo {
    models
        .iter()
        .find(|model| model.id == model_id)
        .expect("the model is listed")
        .clone()
}

fn ids_of(models: &[ModelInfo]) -> Vec<String> {
    models.iter().map(|model| model.id.clone()).collect()
}

fn priced(prompt_price: &str) -> ModelInfo {
    ModelInfo {
        id: "acme/priced".to_owned(),
        name: "Acme: Priced".to_owned(),
        pricing: Pricing {
            prompt: Some(prompt_price.to_owned()),
            ..Pricing::default()
        },
        ..ModelInfo::default()
    }
}

fn input_price(prompt_price: &str) -> String {
    format_candidates(&[priced(prompt_price)])
}

struct TempState {
    dir: tempfile::TempDir,
}

impl TempState {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().expect("a temporary directory"),
        }
    }

    fn state(&self) -> PathBuf {
        self.dir.path().join("state")
    }
}

fn counting_fetch(calls: &Cell<i32>) -> impl Fn(&str) -> Result<String> + '_ {
    move |path| {
        assert_eq!(path, CATALOG_PATH);
        calls.set(calls.get() + 1);
        Ok(CATALOG_JSON.to_owned())
    }
}

fn failing_fetch(calls: &Cell<i32>) -> impl Fn(&str) -> Result<String> + '_ {
    move |_| {
        calls.set(calls.get() + 1);
        fail(Exit::Api, "offline")
    }
}

fn write_stale_cache(state_dir: &Path) {
    ensure_private_dir(state_dir).expect("the state directory");
    let document = format!(r#"{{"fetched_at": "{STALE_TIME}", "body": {CATALOG_JSON}}}"#);
    atomic_write(&state_dir.join("catalog.json"), document.as_bytes()).expect("the cache");
}

fn alias_to(alias: &str, model_id: &str) -> BTreeMap<String, AliasEntry> {
    BTreeMap::from([(
        alias.to_owned(),
        AliasEntry {
            model_id: model_id.to_owned(),
            saved: STALE_TIME.to_owned(),
        },
    )])
}

fn found_id(resolution: &Resolution) -> &str {
    match resolution {
        Resolution::Found(model) => &model.id,
        other => panic!("expected a found model, got {other:?}"),
    }
}

#[test]
fn parse_catalog_keeps_models_with_string_ids_and_drops_batch_rows() {
    let models = test_catalog();
    assert_eq!(models.len(), CATALOG_SIZE);
    assert!(models.iter().all(|model| !model.id.ends_with(":batch")));
}

#[test]
fn exact_model_ids_cannot_be_shadowed_by_saved_aliases() {
    let aliases = alias_to("google-gemini-4-argon", "openai/gpt-6-sol");
    let resolved = resolve("google/gemini-4-argon", &test_catalog(), &aliases);
    assert_eq!(found_id(&resolved), "google/gemini-4-argon");
}

#[test]
fn forced_refresh_and_interruption_never_silently_use_a_cached_catalog() {
    let temp = TempState::new();
    let calls = Cell::new(0);
    assert!(load_catalog(&temp.state(), DAY, &counting_fetch(&calls), false).is_ok());
    let failure = |_: &str| -> Result<String> { fail(Exit::Api, "offline") };
    assert!(load_catalog(&temp.state(), DAY, &failure, true).is_err());
    let stale = load_catalog(&temp.state(), Duration::ZERO, &failure, false).expect("stale");
    assert!(stale.stale);
    let interrupted = |_: &str| -> Result<String> { fail(Exit::Interrupted, "interrupted") };
    let stopped = load_catalog(&temp.state(), Duration::ZERO, &interrupted, false);
    assert_eq!(stopped.expect_err("interrupted").code, Exit::Interrupted);
}

#[test]
fn model_metadata_preserves_unicode_but_cannot_emit_terminal_controls() {
    let mut model = priced("0");
    model.name = "Caf\u{e9}\x1b[31m\nspoof".to_owned();
    let text = format_model(&model, "today", DEFAULT_BUDGET, &[]);
    assert!(text.contains("Caf\u{e9}"));
    assert!(!text.contains('\x1b'));
    assert!(!text.contains("\nspoof"));
}

#[test]
fn parse_catalog_maps_the_fields_of_a_complete_entry() {
    let argon = model_named(&test_catalog(), "google/gemini-4-argon");
    assert_eq!(argon.name, "Google: Gemini 4 Argon");
    assert_eq!(argon.canonical_slug, "google/gemini-4-argon-20261001");
    assert_eq!(argon.context_length, ARGON_CONTEXT);
    assert_eq!(argon.max_completion_tokens, Some(ARGON_MAX_OUTPUT));
    assert_eq!(argon.supported_parameters.len(), 2);
    assert_eq!(argon.pricing.prompt.as_deref(), Some("0.000002"));
}

#[test]
fn parse_catalog_maps_listed_reasoning_efforts_and_pricing_overrides() {
    let argon = model_named(&test_catalog(), "google/gemini-4-argon");
    assert!(argon.has_reasoning);
    assert!(argon.reasoning_mandatory);
    assert_eq!(argon.effort_support, EffortSupport::Listed);
    assert_eq!(argon.supported_efforts, ["high", "low"]);
    assert_eq!(argon.default_effort.as_deref(), Some("high"));
    assert!(argon.pricing.has_overrides);
}

#[test]
fn parse_catalog_maps_null_and_absent_supported_efforts() {
    let models = test_catalog();
    let any_effort = model_named(&models, "openai/gpt-5.6-sol");
    let no_effort = model_named(&models, "openai/gpt-6-sol");
    assert!(any_effort.has_reasoning);
    assert!(!any_effort.reasoning_mandatory);
    assert_eq!(any_effort.effort_support, EffortSupport::Any);
    assert!(no_effort.has_reasoning);
    assert_eq!(no_effort.effort_support, EffortSupport::None);
    assert_eq!(no_effort.expiration_date.as_deref(), Some("2026-12-31"));
}

#[test]
fn parse_catalog_tolerates_null_reasoning_and_missing_or_wrong_typed_fields() {
    let luna = model_named(&test_catalog(), "openai/gpt-6-luna");
    assert!(!luna.has_reasoning);
    assert_eq!(luna.effort_support, EffortSupport::None);
    assert_eq!(luna.context_length, 0);
    assert_eq!(luna.max_completion_tokens, None);
    assert_eq!(luna.pricing.prompt, None);
    assert!(luna.canonical_slug.is_empty());
}

#[test]
fn parse_catalog_reads_the_alias_target_of_a_latest_row() {
    let widget = model_named(&test_catalog(), "~acme/widget-latest");
    assert_eq!(widget.alias_target.as_deref(), Some("acme/widget-9"));
}

#[test]
fn parse_catalog_rejects_a_body_without_a_data_array() {
    for body in ["not json", r#"{"data": {}}"#, r#"{"models": []}"#, "[]"] {
        let parsed = parse_catalog(body);
        assert_eq!(parsed.expect_err(body).code, Exit::Api, "{body}");
    }
}

#[test]
fn parse_catalog_refuses_a_data_array_without_usable_models() {
    let error = parse_catalog(r#"{"data": [{"id": ""}, {"id": "a/b:batch"}, 3]}"#)
        .expect_err("no usable models");
    assert_eq!(error.code, Exit::Api);
    assert_eq!(error.message, "the model catalog has no usable models");
    assert_eq!(
        parse_catalog("{\"data\": [")
            .expect_err("truncated")
            .message,
        "the model catalog response is not valid JSON"
    );
}

#[test]
fn parse_catalog_reads_integers_only_and_keeps_the_last_of_repeated_keys() {
    let models = parse_catalog(
        r#"{"data": [{"id": "a/b", "created": 1.5, "context_length": 18446744073709551615,
            "top_provider": {"max_completion_tokens": 10, "max_completion_tokens": 20},
            "reasoning": {"supported_efforts": "high"}, "name": "first", "name": "second"}],
            "data": [{"id": "c/d", "created": -4}]}"#,
    )
    .expect("parses");
    assert_eq!(ids_of(&models), ["c/d"]);
    assert_eq!(models[0].created, -4);
    let models = parse_catalog(
        r#"{"data": [{"id": "a/b", "created": 1.5, "context_length": 18446744073709551615,
            "top_provider": {"max_completion_tokens": 10, "max_completion_tokens": 20},
            "reasoning": {"supported_efforts": "high"}, "name": "first", "name": "second"}]}"#,
    )
    .expect("parses");
    let model = &models[0];
    assert_eq!(model.created, 0);
    assert_eq!(model.context_length, 0);
    assert_eq!(model.max_completion_tokens, Some(20));
    assert_eq!(model.name, "second");
    assert!(model.has_reasoning);
    assert_eq!(model.effort_support, EffortSupport::None);
}

#[test]
fn normalize_alias_lowercases_and_joins_runs_with_single_dashes() {
    assert_eq!(normalize_alias("Gemini 4 Argon"), "gemini-4-argon");
    assert_eq!(normalize_alias("  GPT-5.6   Sol? "), "gpt-5.6-sol");
    assert_eq!(normalize_alias("openai/gpt-6"), "openai-gpt-6");
    assert!(normalize_alias("--").is_empty());
}

#[test]
fn search_matches_whole_tokens_only() {
    let catalog = test_catalog();
    assert_eq!(
        ids_of(&search("gpt 6", &catalog)),
        ["openai/gpt-6-luna", "openai/gpt-6-sol"]
    );
    assert_eq!(ids_of(&search("gpt 5.6", &catalog)), ["openai/gpt-5.6-sol"]);
    assert!(search("sol 7", &catalog).is_empty());
    assert!(search("--", &catalog).is_empty());
}

#[test]
fn search_splits_letter_and_digit_boundaries_in_the_query() {
    let catalog = test_catalog();
    assert_eq!(
        ids_of(&search("gpt6", &catalog)),
        ids_of(&search("GPT 6", &catalog))
    );
    assert_eq!(
        ids_of(&search("gpt5.6sol", &catalog)),
        ["openai/gpt-5.6-sol"]
    );
}

#[test]
fn search_finds_a_unique_model_and_hides_every_latest_row_with_a_target() {
    let catalog = test_catalog();
    assert_eq!(
        ids_of(&search("gemini 4 argon", &catalog)),
        ["google/gemini-4-argon"]
    );
    assert_eq!(
        ids_of(&search("gemini", &catalog)),
        ["google/gemini-4-argon"]
    );
    // ~acme/widget-latest points at a model that left the catalog, so no command could use it.
    assert!(search("widget", &catalog).is_empty());
}

#[test]
fn search_orders_results_by_created_newest_first() {
    assert_eq!(
        ids_of(&search("openai", &test_catalog())),
        [
            "openai/gpt-6-luna",
            "openai/gpt-6-sol",
            "openai/gpt-5.6-sol"
        ]
    );
}

#[test]
fn search_lets_a_number_match_a_longer_version_but_not_a_later_part() {
    let catalog = test_catalog();
    assert_eq!(ids_of(&search("gpt 5", &catalog)), ["openai/gpt-5.6-sol"]);
    assert!(search("gpt 6.6", &catalog).is_empty());
    assert!(search("caf\u{e9}", &catalog).is_empty());
}

#[test]
fn resolve_uses_a_saved_alias_by_normalized_or_exact_name() {
    let aliases = alias_to("argon", "google/gemini-4-argon");
    let resolution = resolve("Argon", &test_catalog(), &aliases);
    assert_eq!(found_id(&resolution), "google/gemini-4-argon");
}

#[test]
fn resolve_falls_through_when_an_alias_names_a_model_that_left_the_catalog() {
    let aliases = alias_to("gemini-4-argon", "google/gemini-3-retired");
    let resolution = resolve("gemini 4 argon", &test_catalog(), &aliases);
    assert_eq!(found_id(&resolution), "google/gemini-4-argon");
}

#[test]
fn resolve_accepts_an_exact_catalog_id() {
    let resolution = resolve("openai/gpt-6-sol", &test_catalog(), &BTreeMap::new());
    assert_eq!(found_id(&resolution), "openai/gpt-6-sol");
}

#[test]
fn resolve_follows_a_latest_alias_to_its_concrete_model() {
    let catalog = test_catalog();
    let followed = resolve("~google/gemini-pro-latest", &catalog, &BTreeMap::new());
    assert_eq!(found_id(&followed), "google/gemini-4-argon");
    let missing = resolve("~acme/widget-latest", &catalog, &BTreeMap::new());
    assert_eq!(missing, Resolution::None);
}

#[test]
fn resolve_picks_the_model_of_a_unique_search_match() {
    let resolution = resolve("Gemini 4 Argon", &test_catalog(), &BTreeMap::new());
    assert_eq!(found_id(&resolution), "google/gemini-4-argon");
}

#[test]
fn resolve_reports_ambiguous_and_unknown_names() {
    let catalog = test_catalog();
    match resolve("gpt 6", &catalog, &BTreeMap::new()) {
        Resolution::Ambiguous(candidates) => {
            assert_eq!(
                ids_of(&candidates),
                ["openai/gpt-6-luna", "openai/gpt-6-sol"]
            );
        }
        other => panic!("expected ambiguous, got {other:?}"),
    }
    assert_eq!(
        resolve("llama 9", &catalog, &BTreeMap::new()),
        Resolution::None
    );
}

#[test]
fn prices_per_million_are_converted_exactly_from_the_decimal_strings() {
    assert!(input_price("0.000002").contains("$2.00/M"));
    assert!(input_price("0.0000001875").contains("$0.1875/M"));
    assert!(input_price("0").contains("$0.00/M"));
    assert!(input_price("0.00000123456").contains("$1.2346/M"));
    assert!(input_price("0.00000999995").contains("$10.00/M"));
    assert!(input_price("-1").contains("variable"));
    assert!(input_price("0.000000000001").contains("<$0.0001/M"));
}

#[test]
fn malformed_prices_show_as_not_available() {
    for price in ["", ".", "1.2.3", "+1", "1e-6", "abc", "0.0000\u{e9}"] {
        assert_eq!(
            price_text(Some(price), PER_MILLION_SHIFT, "/M"),
            "n/a",
            "{price:?}"
        );
    }
    assert_eq!(
        price_text(Some("5"), PER_REQUEST_SHIFT, " per request"),
        "$5.00 per request"
    );
    assert_eq!(price_text(Some(".5"), PER_REQUEST_SHIFT, ""), "$0.50");
    assert_eq!(price_text(Some("007."), PER_REQUEST_SHIFT, ""), "$7.00");
    assert_eq!(price_text(Some("0.99999"), PER_REQUEST_SHIFT, ""), "$1.00");
}

#[test]
fn format_candidates_prints_one_line_per_model_with_n_a_for_absent_values() {
    let table = format_candidates(&[priced("0.000002")]);
    assert_eq!(table.matches('\n').count(), 2);
    assert!(table.contains("acme/priced"));
    assert!(table.contains("n/a"));
    assert!(!table.contains(" \n"));
}

#[test]
fn format_candidates_aligns_columns_to_the_widest_cell() {
    let table = format_candidates(&[priced("0.000002")]);
    assert_eq!(
        table,
        "ID           NAME          CONTEXT  MAX OUTPUT  INPUT    OUTPUT\n\
         acme/priced  Acme: Priced  0        n/a         $2.00/M  n/a\n"
    );
}

#[test]
fn candidate_names_use_one_column_per_accented_letter_or_replaced_control() {
    let mut model = priced("0.000002");
    model.name = "Café\u{9b}Pro".to_owned();
    assert_eq!(
        format_candidates(&[model]),
        "ID           NAME      CONTEXT  MAX OUTPUT  INPUT    OUTPUT\n\
         acme/priced  Café Pro  0        n/a         $2.00/M  n/a\n"
    );
}

#[test]
fn format_model_shows_limits_reasoning_and_catalog_prices() {
    let argon = model_named(&test_catalog(), "google/gemini-4-argon");
    let text = format_model(&argon, "2026-11-09T00:00:00Z", DEFAULT_BUDGET, &[]);
    assert!(text.contains("1,048,576 tokens"));
    assert!(text.contains("65,536"));
    assert!(text.contains("mandatory; efforts high, low; default high"));
    assert!(text.contains("$0.1875/M"));
    assert!(text.contains(
        "Prices are OpenRouter catalog rates fetched 2026-11-09T00:00:00Z; the serving \
         provider's rate can differ."
    ));
}

#[test]
fn capped_output_tokens_lowers_a_request_to_the_models_listed_maximum() {
    let catalog = test_catalog();
    let argon = model_named(&catalog, "google/gemini-4-argon");
    let luna = model_named(&catalog, "openai/gpt-6-luna");
    assert_eq!(capped_output_tokens(&argon, DEFAULT_BUDGET), DEFAULT_BUDGET);
    assert_eq!(
        capped_output_tokens(&argon, BUDGET_ABOVE_ARGON),
        ARGON_MAX_OUTPUT
    );
    assert_eq!(
        capped_output_tokens(&luna, BUDGET_ABOVE_ARGON),
        BUDGET_ABOVE_ARGON
    );
}

#[test]
fn format_model_shows_the_output_budget_a_call_sends_by_default() {
    let catalog = test_catalog();
    let argon = model_named(&catalog, "google/gemini-4-argon");
    let luna = model_named(&catalog, "openai/gpt-6-luna");
    assert!(
        format_model(&argon, "t", DEFAULT_BUDGET, &[]).contains(
            "Output budget:      64,000 tokens per answer by default, reasoning included\n"
        )
    );
    assert!(
        format_model(&argon, "t", BUDGET_ABOVE_ARGON, &[]).contains(
            "Output budget:      65,536 tokens per answer by default, reasoning included\n"
        )
    );
    assert!(format_model(&luna, "t", BUDGET_ABOVE_ARGON, &[]).contains(
        "Output budget:      100,000 tokens per answer by default, reasoning included\n"
    ));
}

#[test]
fn format_model_notes_overrides_absent_prices_and_expiration() {
    let catalog = test_catalog();
    let argon = format_model(&model_named(&catalog, "google/gemini-4-argon"), "t", 1, &[]);
    let sol = format_model(&model_named(&catalog, "openai/gpt-6-sol"), "t", 1, &[]);
    assert!(argon.contains("different catalog rates"));
    assert!(!sol.contains("different catalog rates"));
    assert!(sol.contains("n/a"));
    assert!(sol.contains("2026-12-31"));
}

#[test]
fn load_catalog_fetches_once_and_serves_a_fresh_cache() {
    let temp = TempState::new();
    let calls = Cell::new(0);
    let first = load_catalog(&temp.state(), DAY, &counting_fetch(&calls), false).expect("first");
    let second = load_catalog(&temp.state(), DAY, &counting_fetch(&calls), false).expect("second");
    assert_eq!(calls.get(), 1);
    assert_eq!(second.models.len(), CATALOG_SIZE);
    assert_eq!(second.fetched_at, first.fetched_at);
}

#[test]
fn a_reply_that_starts_with_a_byte_order_mark_still_leaves_a_readable_cache() {
    let temp = TempState::new();
    let marked = |_: &str| Ok(format!("\u{feff}{CATALOG_JSON}"));
    let first = load_catalog(&temp.state(), DAY, &marked, false).expect("first");
    assert_eq!(first.models.len(), CATALOG_SIZE);
    // The cache alone answers the next lookup: the server is not reachable any more.
    let calls = Cell::new(0);
    let second = load_catalog(&temp.state(), DAY, &failing_fetch(&calls), false).expect("cached");
    assert_eq!(calls.get(), 0);
    assert!(!second.stale);
    assert_eq!(second.models.len(), CATALOG_SIZE);
}

#[test]
fn load_catalog_refetches_on_force_refresh() {
    let temp = TempState::new();
    let calls = Cell::new(0);
    assert!(load_catalog(&temp.state(), DAY, &counting_fetch(&calls), false).is_ok());
    assert!(load_catalog(&temp.state(), DAY, &counting_fetch(&calls), true).is_ok());
    assert_eq!(calls.get(), 2);
}

#[test]
fn load_catalog_refetches_an_expired_cache() {
    let temp = TempState::new();
    write_stale_cache(&temp.state());
    let calls = Cell::new(0);
    let loaded = load_catalog(&temp.state(), DAY, &counting_fetch(&calls), false).expect("loaded");
    assert_eq!(calls.get(), 1);
    assert_ne!(loaded.fetched_at, STALE_TIME);
    assert_eq!(loaded.fetched_at.len(), UTC_LENGTH);
}

#[test]
fn load_catalog_returns_the_stale_cache_when_fetching_fails() {
    let temp = TempState::new();
    write_stale_cache(&temp.state());
    let calls = Cell::new(0);
    let loaded = load_catalog(&temp.state(), DAY, &failing_fetch(&calls), false).expect("stale");
    assert_eq!(calls.get(), 1);
    assert_eq!(loaded.fetched_at, STALE_TIME);
    assert_eq!(loaded.models.len(), CATALOG_SIZE);
}

#[test]
fn load_catalog_reports_the_fetch_error_when_there_is_no_cache() {
    let temp = TempState::new();
    let calls = Cell::new(0);
    let loaded = load_catalog(&temp.state(), DAY, &failing_fetch(&calls), false);
    assert_eq!(loaded.expect_err("no cache").code, Exit::Api);
}

#[test]
fn the_catalog_cache_embeds_the_body_verbatim_and_reads_back_in_any_key_order() {
    let temp = TempState::new();
    let calls = Cell::new(0);
    let loaded = load_catalog(&temp.state(), DAY, &counting_fetch(&calls), false).expect("load");
    let written = std::fs::read_to_string(temp.state().join("catalog.json")).expect("cache");
    assert_eq!(
        written,
        format!(
            "{{\"fetched_at\": \"{}\", \"body\": {CATALOG_JSON}}}\n",
            loaded.fetched_at
        )
    );

    let reordered = format!(
        r#"{{"body": {CATALOG_JSON}, "extra": [1], "fetched_at": "{}"}}"#,
        loaded.fetched_at
    );
    atomic_write(&temp.state().join("catalog.json"), reordered.as_bytes()).expect("write");
    let again = load_catalog(&temp.state(), DAY, &failing_fetch(&calls), false).expect("cached");
    assert_eq!(calls.get(), 1);
    assert!(!again.stale);
    assert_eq!(again.models.len(), CATALOG_SIZE);
}

#[test]
fn an_undecodable_cache_is_fetched_again() {
    for cache in [
        "not json".to_owned(),
        format!(r#"{{"fetched_at": "2000-01-01 00:00:00", "body": {CATALOG_JSON}}}"#),
        format!(r#"{{"fetched_at": "{STALE_TIME}"}}"#),
        format!(r#"{{"fetched_at": "{STALE_TIME}", "body": {{"data": []}}}}"#),
    ] {
        let temp = TempState::new();
        ensure_private_dir(&temp.state()).expect("state");
        atomic_write(&temp.state().join("catalog.json"), cache.as_bytes()).expect("write");
        let calls = Cell::new(0);
        let loaded = load_catalog(&temp.state(), DAY, &failing_fetch(&calls), false);
        assert_eq!(loaded.expect_err(&cache).code, Exit::Api);
        assert_eq!(calls.get(), 1);
    }
}

#[test]
fn a_cache_from_the_future_is_not_fresh() {
    let temp = TempState::new();
    ensure_private_dir(&temp.state()).expect("state");
    let document = format!(r#"{{"fetched_at": "9999-01-01T00:00:00Z", "body": {CATALOG_JSON}}}"#);
    atomic_write(&temp.state().join("catalog.json"), document.as_bytes()).expect("write");
    let calls = Cell::new(0);
    let loaded = load_catalog(&temp.state(), DAY, &counting_fetch(&calls), false).expect("load");
    assert_eq!(calls.get(), 1);
    assert_ne!(loaded.fetched_at, "9999-01-01T00:00:00Z");
}

#[test]
fn load_aliases_returns_an_empty_map_when_no_registry_exists() {
    let temp = TempState::new();
    assert!(load_aliases(&temp.state()).expect("empty").is_empty());
}

#[test]
fn aliases_round_trip_through_save_alias_and_load_aliases() {
    let temp = TempState::new();
    save_alias(&temp.state(), "argon", "google/gemini-4-argon").expect("argon");
    save_alias(&temp.state(), "sol", "openai/gpt-6-sol").expect("sol");
    save_alias(&temp.state(), "argon", "openai/gpt-6-luna").expect("argon again");
    let aliases = load_aliases(&temp.state()).expect("aliases");
    assert_eq!(aliases.len(), 2);
    assert_eq!(aliases["argon"].model_id, "openai/gpt-6-luna");
    assert_eq!(aliases["sol"].model_id, "openai/gpt-6-sol");
    assert_eq!(aliases["sol"].saved.len(), UTC_LENGTH);
}

#[test]
fn the_alias_registry_is_pretty_printed_with_a_trailing_newline() {
    let temp = TempState::new();
    save_alias(&temp.state(), "argon", "google/gemini-4-argon").expect("argon");
    let saved = load_aliases(&temp.state()).expect("aliases")["argon"]
        .saved
        .clone();
    let text = std::fs::read_to_string(temp.state().join("models.json")).expect("registry");
    assert_eq!(
        text,
        format!(
            "{{\n  \"aliases\": {{\n    \"argon\": {{\n      \"model_id\": \
             \"google/gemini-4-argon\",\n      \"saved\": \"{saved}\"\n    }}\n  }}\n}}\n"
        )
    );
    remove_alias(&temp.state(), "argon").expect("remove");
    let text = std::fs::read_to_string(temp.state().join("models.json")).expect("registry");
    assert_eq!(text, "{\n  \"aliases\": {}\n}\n");
}

#[test]
fn save_alias_keeps_one_alias_per_model_and_names_the_ones_it_removed() {
    let temp = TempState::new();
    let first = save_alias(&temp.state(), "gemini4", "google/gemini-4-argon").expect("first");
    assert!(first.is_empty());
    save_alias(&temp.state(), "sol", "openai/gpt-6-sol").expect("sol");

    let second = save_alias(&temp.state(), "g4", "google/gemini-4-argon").expect("second");
    assert_eq!(second, ["gemini4"]);
    let same = save_alias(&temp.state(), "g4", "google/gemini-4-argon").expect("same");
    assert!(same.is_empty());

    let aliases = load_aliases(&temp.state()).expect("aliases");
    assert_eq!(aliases.len(), 2);
    assert_eq!(aliases["g4"].model_id, "google/gemini-4-argon");
    assert_eq!(aliases["sol"].model_id, "openai/gpt-6-sol");
    assert!(!aliases.contains_key("gemini4"));
}

#[test]
fn save_alias_clears_every_extra_alias_an_older_registry_holds_for_the_model() {
    let temp = TempState::new();
    ensure_private_dir(&temp.state()).expect("state");
    atomic_write(
        &temp.state().join("models.json"),
        br#"{"aliases": {
            "g4": {"model_id": "google/gemini-4-argon", "saved": "a"},
            "gemini4": {"model_id": "google/gemini-4-argon", "saved": "b"},
            "sol": {"model_id": "openai/gpt-6-sol", "saved": "c"}}}"#,
    )
    .expect("registry");

    let removed = save_alias(&temp.state(), "argon", "google/gemini-4-argon").expect("save");
    assert_eq!(removed, ["g4", "gemini4"]);
    let aliases = load_aliases(&temp.state()).expect("aliases");
    assert_eq!(aliases.len(), 2);
    assert!(aliases.contains_key("argon"));
    assert!(aliases.contains_key("sol"));
}

#[test]
fn remove_alias_deletes_one_alias_and_reports_what_it_pointed_to() {
    let temp = TempState::new();
    assert_eq!(remove_alias(&temp.state(), "argon").expect("nothing"), None);

    save_alias(&temp.state(), "argon", "google/gemini-4-argon").expect("argon");
    save_alias(&temp.state(), "sol", "openai/gpt-6-sol").expect("sol");
    let removed = remove_alias(&temp.state(), "argon")
        .expect("removed")
        .expect("an entry");
    assert_eq!(removed.model_id, "google/gemini-4-argon");

    let aliases = load_aliases(&temp.state()).expect("aliases");
    assert_eq!(aliases.len(), 1);
    assert!(aliases.contains_key("sol"));
    assert_eq!(remove_alias(&temp.state(), "argon").expect("again"), None);
}

#[test]
fn load_aliases_reports_a_corrupt_registry_as_a_configuration_error() {
    let temp = TempState::new();
    ensure_private_dir(&temp.state()).expect("state");
    let file = temp.state().join("models.json");
    atomic_write(&file, br#"{"aliases": {"argon": {"saved": "x"}}}"#).expect("registry");
    let error = load_aliases(&temp.state()).expect_err("corrupt");
    assert_eq!(error.code, Exit::Config);
    assert!(error.message.contains(&file.display().to_string()));
}

#[test]
fn parse_endpoints_reads_tagged_endpoints_and_skips_the_rest() {
    let endpoints = parse_endpoints(ENDPOINTS_JSON).expect("endpoints");
    assert_eq!(endpoints.len(), ENDPOINT_COUNT);
    let vertex = &endpoints[0];
    assert_eq!(vertex.tag, "google-vertex/global");
    assert_eq!(vertex.provider_name, "Google");
    assert_eq!(vertex.prompt_price.as_deref(), Some("0.000002"));
    assert_eq!(vertex.context_length, ARGON_CONTEXT);
    assert_eq!(vertex.max_completion_tokens, Some(VERTEX_MAX_OUTPUT));
    assert_eq!(vertex.service_tier, None);
}

#[test]
fn parse_endpoints_tolerates_absent_prices_null_limits_and_degraded_status() {
    let endpoints = parse_endpoints(ENDPOINTS_JSON).expect("endpoints");
    assert_eq!(endpoints.len(), ENDPOINT_COUNT);
    let flex = &endpoints[1];
    assert_eq!(flex.completion_price, None);
    assert_eq!(flex.max_completion_tokens, None);
    assert_eq!(flex.service_tier.as_deref(), Some("flex"));
    assert_eq!(flex.status, Some(DEGRADED_STATUS));
    assert_eq!(flex.quantization, "unknown");
}

#[test]
fn parse_endpoints_reads_an_out_of_range_status_as_unknown() {
    let endpoints =
        parse_endpoints(r#"{"data": {"endpoints": [{"tag": "t", "status": 4294967296}]}}"#)
            .expect("endpoints");
    assert_eq!(endpoints[0].status, None);
}

#[test]
fn parse_endpoints_rejects_a_body_without_data_endpoints() {
    for body in [
        "not json",
        r#"{"data": []}"#,
        r#"{"data": {"endpoints": {}}}"#,
        r#"{"endpoints": []}"#,
    ] {
        assert_eq!(
            parse_endpoints(body).expect_err(body).code,
            Exit::Api,
            "{body}"
        );
    }
}

#[test]
fn format_endpoints_lists_each_endpoint_and_how_to_use_a_tag() {
    let table = format_endpoints(&parse_endpoints(ENDPOINTS_JSON).expect("endpoints"));
    assert!(table.contains("google-vertex/global"));
    assert!(table.contains("$2.00/M"));
    assert!(table.contains("$10.00/M"));
    assert!(table.contains("943,718"));
    assert!(table.contains("flex; status -2"));
    assert!(table.ends_with(
        "Pass a tag (or its provider prefix, e.g. google-vertex) to `pin MODEL TAG` to save it, \
         to -m MODEL:TAG for one question, or to --provider.\n"
    ));
}

#[test]
fn format_endpoints_shows_status_only_when_it_is_not_zero() {
    let table = format_endpoints(&parse_endpoints(ENDPOINTS_JSON).expect("endpoints"));
    assert_eq!(table.matches('\n').count(), ENDPOINT_TABLE_LINES);
    assert!(!table.contains("status 0"));
    assert!(!table.contains(" \n"));
}

#[test]
fn filter_endpoints_by_zdr_keeps_compatible_or_incompatible_endpoints() {
    let zdr = r#"{"data": [
        {"model_id": "google/gemini-4-argon", "tag": "google-vertex/global",
         "safety_retention": true},
        {"model_id": "other/model", "tag": "google-ai-studio/flex", "safety_retention": false}]}"#;
    let mut compatible = parse_endpoints(ENDPOINTS_JSON).expect("endpoints");
    filter_endpoints_by_zdr(&mut compatible, zdr, "google/gemini-4-argon", true).expect("on");
    assert_eq!(compatible.len(), 1);
    assert_eq!(compatible[0].tag, "google-vertex/global");
    assert!(compatible[0].safety_retention);
    assert!(format_endpoints(&compatible).contains("Safety Retention"));

    let mut other = parse_endpoints(ENDPOINTS_JSON).expect("endpoints");
    filter_endpoints_by_zdr(&mut other, zdr, "google/gemini-4-argon", false).expect("off");
    assert_eq!(other.len(), 1);
    assert_eq!(other[0].tag, "google-ai-studio/flex");
    assert!(!other[0].safety_retention);
}

#[test]
fn filter_endpoints_by_zdr_rejects_malformed_responses() {
    let cases = [
        ("not json", "the ZDR endpoints response has no data array"),
        (
            r#"{"data": {}}"#,
            "the ZDR endpoints response has no data array",
        ),
        (
            r#"{"data": [{"tag": "t"}]}"#,
            "missing model ID in the ZDR endpoints response",
        ),
        (
            r#"{"data": [{"model_id": ""}]}"#,
            "missing model ID in the ZDR endpoints response",
        ),
        (
            r#"{"data": [{"model_id": "m", "tag": "t", "safety_retention": "no"}]}"#,
            "invalid tag or safety retention in the ZDR endpoints response",
        ),
        (
            r#"{"data": [{"model_id": "m", "tag": "", "safety_retention": true}]}"#,
            "invalid tag or safety retention in the ZDR endpoints response",
        ),
    ];
    for (body, message) in cases {
        let mut endpoints = parse_endpoints(ENDPOINTS_JSON).expect("endpoints");
        let error = filter_endpoints_by_zdr(&mut endpoints, body, "m", true).expect_err(body);
        assert_eq!(error.code, Exit::Api);
        assert_eq!(error.message, message);
    }
}

fn colon_catalog() -> Vec<ModelInfo> {
    ["a/b", "a/b:free", "x/y"]
        .into_iter()
        .map(|id| ModelInfo {
            id: id.to_owned(),
            ..ModelInfo::default()
        })
        .collect()
}

#[test]
fn split_model_choice_reads_a_provider_tag_after_the_last_colon() {
    let catalog = colon_catalog();
    let split = |value: &str| split_model_choice(value, &catalog).expect(value);
    assert_eq!(split("a/b").model, "a/b");
    assert_eq!(split("a/b").provider, None);
    assert_eq!(split("a/b:tag").model, "a/b");
    assert_eq!(split("a/b:tag").provider.as_deref(), Some("tag"));
    assert_eq!(
        split("a/b:google-vertex/global").provider.as_deref(),
        Some("google-vertex/global")
    );
    assert_eq!(split("a/b:free").model, "a/b:free");
    assert_eq!(split("a/b:free").provider, None);
    assert_eq!(split("a/b:free:tag").model, "a/b:free");
    assert_eq!(split("a/b:free:tag").provider.as_deref(), Some("tag"));
    assert_eq!(
        split("gemini 4 carbon:google-ai-studio").model,
        "gemini 4 carbon"
    );
    // A saved alias is never matched against the whole colon value.
    assert_eq!(split("foo:bar").model, "foo");
    assert_eq!(
        split("a/b:futureword").provider.as_deref(),
        Some("futureword")
    );
}

#[test]
fn split_model_choice_refuses_empty_parts_variants_and_malformed_values() {
    let catalog = colon_catalog();
    for value in ["a/b:", ":tag", ":free", ":"] {
        assert_eq!(
            split_model_choice(value, &catalog).expect_err(value).code,
            Exit::Usage
        );
    }
    for value in [
        "a/b:nitro",
        "x/y:free",
        "a/b:batch",
        "a/b:exacto",
        "a/b::tag",
        "a/b:nitro:tag",
    ] {
        assert_eq!(
            split_model_choice(value, &catalog).expect_err(value).code,
            Exit::Model
        );
    }
    assert_eq!(
        split_model_choice("a/b:no such", &catalog)
            .expect_err("space")
            .code,
        Exit::Usage
    );
    assert!(
        split_model_choice("a/b:nitro", &catalog)
            .expect_err("variant")
            .message
            .contains("variants such as :nitro are not supported")
    );
}

#[test]
fn check_provider_tag_accepts_slugs_and_refuses_what_openrouter_never_uses() {
    assert!(check_provider_tag("google-vertex/global/priority").is_ok());
    assert!(check_provider_tag("Other-Cloud").is_ok());
    for tag in ["", "a b", "a:b", "a\tb", "a\x01", "a\x7f"] {
        assert_eq!(
            check_provider_tag(tag).expect_err(tag).code,
            Exit::Usage,
            "{tag:?}"
        );
    }
    let error = check_provider_tag("a\x1b[31m b").expect_err("control");
    assert!(!error.message.contains('\x1b'));
}

#[test]
fn format_model_shows_the_saved_provider_or_none() {
    let argon = test_catalog().remove(0);
    assert!(format_model(&argon, "t", 1000, &[]).contains("Saved provider:     none\n"));
    let tags = ["google-vertex".to_owned(), "google-ai-studio".to_owned()];
    assert!(
        format_model(&argon, "t", 1000, &tags)
            .contains("Saved provider:     google-vertex, google-ai-studio\n")
    );
}
