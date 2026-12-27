//! The cost log: one JSON record per line in `costs.jsonl`, appended as a call progresses and
//! folded by call id into one call and one cost. Every record carries "v": 1, "type" and
//! "call_id"; absent values are JSON null so unknown is never confused with zero.

use std::collections::{BTreeMap, HashMap};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::account::{format_usd, parse_json, whole_count, with_commas};
use crate::error::{Exit, Result, fail};
use crate::fsutil::{
    AppendPaths, FileLock, LockDeadline, append_record, check_private_file, ensure_private_dir,
    random_hex, read_private_regular_file,
};
use crate::term::display_metadata;
use crate::time::{parse_iso_utc, utc_now_iso};
use crate::types::{Usage, valid_generation_id};

const RECORD_VERSION: i64 = 1;
const CALL_ID_BYTES: usize = 16;
const ISO_DATE_LENGTH: usize = 10;
const OUTCOMES: [&str; 4] = ["complete", "incomplete", "error", "interrupted"];

/// 32 lowercase hex characters; shared by the answer file name and every cost record of one
/// call.
#[must_use]
pub fn new_call_id() -> String {
    random_hex(CALL_ID_BYTES)
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PendingInfo {
    pub call_id: String,
    pub time: String,
    pub cwd: String,
    pub requested_model: String,
    pub model_id: String,
    /// "zdr" or "no-training"
    pub privacy: String,
    pub effort: Option<String>,
    pub session: Option<String>,
    pub answer_path: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ResultInfo {
    pub call_id: String,
    /// "complete", "incomplete", "error" or "interrupted"
    pub outcome: String,
    pub served_model: Option<String>,
    pub provider: Option<String>,
    pub service_tier: Option<String>,
    pub usage: Usage,
    pub finish_reason: Option<String>,
    pub error_type: Option<String>,
    pub latency_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct GenerationStats {
    pub total_cost: Option<f64>,
    pub provider: Option<String>,
    pub service_tier: Option<String>,
    pub model: Option<String>,
    pub finish_reason: Option<String>,
    /// native_tokens_* mapped onto `Usage`; cost left empty.
    pub usage: Usage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GenerationInfo<'a> {
    pub call_id: &'a str,
    pub generation_id: &'a str,
}

fn string_at<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    object.get(key).and_then(Value::as_str)
}

fn owned_string_at(object: &Map<String, Value>, key: &str) -> Option<String> {
    string_at(object, key).map(str::to_owned)
}

// A charge is a finite amount of at least zero; anything else is unknown.
fn number_at(object: &Map<String, Value>, key: &str) -> Option<f64> {
    object
        .get(key)
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value >= 0.0)
}

fn integer_at(object: &Map<String, Value>, key: &str) -> Option<i64> {
    object.get(key).and_then(whole_count)
}

fn record_header(kind: &str, call_id: &str, time: &str) -> Map<String, Value> {
    let mut record = Map::new();
    record.insert("v".to_owned(), RECORD_VERSION.into());
    record.insert("type".to_owned(), kind.into());
    record.insert("call_id".to_owned(), call_id.into());
    record.insert("time".to_owned(), time.into());
    record
}

fn put(record: &mut Map<String, Value>, key: &str, value: impl Into<Value>) {
    record.insert(key.to_owned(), value.into());
}

fn put_tokens(record: &mut Map<String, Value>, usage: &Usage) {
    put(record, "prompt_tokens", usage.prompt_tokens);
    put(record, "cached_tokens", usage.cached_tokens);
    put(record, "cache_write_tokens", usage.cache_write_tokens);
    put(record, "completion_tokens", usage.completion_tokens);
    put(record, "reasoning_tokens", usage.reasoning_tokens);
}

#[must_use]
pub fn pending_record(info: &PendingInfo) -> Value {
    let mut record = record_header("pending", &info.call_id, &info.time);
    put(&mut record, "cwd", info.cwd.as_str());
    put(
        &mut record,
        "requested_model",
        info.requested_model.as_str(),
    );
    put(&mut record, "model_id", info.model_id.as_str());
    put(&mut record, "privacy", info.privacy.as_str());
    put(&mut record, "effort", info.effort.as_deref());
    put(&mut record, "session", info.session.as_deref());
    put(&mut record, "answer_path", info.answer_path.as_str());
    Value::Object(record)
}

pub(crate) fn probe_pending_record(call_id: &str, model: &str, tag: &str, privacy: &str) -> Value {
    let mut record = record_header("pending", call_id, &utc_now_iso());
    put(&mut record, "purpose", "health_probe");
    put(&mut record, "model_id", model);
    put(&mut record, "requested_provider", tag);
    put(&mut record, "privacy", privacy);
    Value::Object(record)
}

#[must_use]
pub fn generation_record(info: &GenerationInfo<'_>) -> Value {
    let mut record = record_header("generation", info.call_id, &utc_now_iso());
    put(&mut record, "generation_id", info.generation_id);
    Value::Object(record)
}

#[must_use]
pub fn result_record(info: &ResultInfo) -> Value {
    let mut record = record_header("result", &info.call_id, &utc_now_iso());
    put(&mut record, "outcome", info.outcome.as_str());
    put(&mut record, "served_model", info.served_model.as_deref());
    put(&mut record, "provider", info.provider.as_deref());
    put(&mut record, "service_tier", info.service_tier.as_deref());
    put_tokens(&mut record, &info.usage);
    put(&mut record, "cost", info.usage.cost);
    put(&mut record, "finish_reason", info.finish_reason.as_deref());
    put(&mut record, "error_type", info.error_type.as_deref());
    put(&mut record, "latency_ms", info.latency_ms);
    Value::Object(record)
}

#[must_use]
pub fn resolved_record(call_id: &str, stats: &GenerationStats) -> Value {
    let mut record = record_header("resolved", call_id, &utc_now_iso());
    put(&mut record, "total_cost", stats.total_cost);
    put(&mut record, "provider", stats.provider.as_deref());
    put(&mut record, "service_tier", stats.service_tier.as_deref());
    put(&mut record, "model", stats.model.as_deref());
    put(&mut record, "finish_reason", stats.finish_reason.as_deref());
    put_tokens(&mut record, &stats.usage);
    Value::Object(record)
}

/// Maps a GET /api/v1/generation response body (data.total_cost, data.provider_name,
/// data.model, data.native_tokens_prompt/completion/cached/reasoning, data.finish_reason).
pub fn parse_generation(json_text: impl AsRef<[u8]>) -> Result<GenerationStats> {
    let Some(Value::Object(root)) = parse_json(json_text.as_ref()) else {
        return fail(
            Exit::Api,
            "the generation lookup returned a body that is not a JSON object",
        );
    };
    let Some(Value::Object(data)) = root.get("data") else {
        return fail(
            Exit::Api,
            "the generation lookup response has no data object",
        );
    };
    Ok(GenerationStats {
        total_cost: number_at(data, "total_cost"),
        provider: owned_string_at(data, "provider_name"),
        service_tier: owned_string_at(data, "service_tier"),
        model: owned_string_at(data, "model"),
        finish_reason: owned_string_at(data, "finish_reason"),
        usage: Usage {
            prompt_tokens: integer_at(data, "native_tokens_prompt"),
            completion_tokens: integer_at(data, "native_tokens_completion"),
            cached_tokens: integer_at(data, "native_tokens_cached"),
            reasoning_tokens: integer_at(data, "native_tokens_reasoning"),
            ..Usage::default()
        },
    })
}

/// One JSON line per append, through `fsutil::append_record`.
#[derive(Debug, Clone)]
pub struct CostLog {
    file: PathBuf,
    lock_file: PathBuf,
}

fn directory_of(file: &Path) -> &Path {
    match file.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

impl CostLog {
    #[must_use]
    pub const fn new(file: PathBuf, lock_file: PathBuf) -> Self {
        Self { file, lock_file }
    }

    pub fn append(&self, record: &Value, deadline: LockDeadline) -> Result<()> {
        self.write_record(record, true, deadline)
    }

    /// One attempt at the lock (`Exit::Refused` when another process holds it), for callers
    /// that must not block, such as a transfer callback.
    pub fn try_append(&self, record: &Value) -> Result<()> {
        self.write_record(record, false, None)
    }

    /// The whole log under its lock; empty when its directory does not exist yet.
    pub fn read_snapshot(&self) -> Result<Vec<u8>> {
        match std::fs::symlink_metadata(directory_of(&self.file)) {
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(_) => return fail(Exit::Config, "cannot inspect the cost log directory"),
        }
        let _lock = FileLock::acquire(&self.lock_file, true, None)?;
        check_private_file(&self.file)?;
        read_private_regular_file(&self.file, usize::MAX, true)
    }

    #[must_use]
    pub fn file(&self) -> &Path {
        &self.file
    }

    fn write_record(&self, record: &Value, wait: bool, deadline: LockDeadline) -> Result<()> {
        ensure_private_dir(directory_of(&self.file))?;
        let mut line = record.to_string();
        line.push('\n');
        let paths = AppendPaths {
            file: self.file.clone(),
            lock_file: self.lock_file.clone(),
            wait,
        };
        append_record(&paths, line.as_bytes(), deadline)
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct CallSummary {
    pub call_id: String,
    pub time: String,
    pub model: String,
    pub provider: Option<String>,
    /// From the `generation` record; lets `spend --resolve` look up an unknown cost later.
    pub generation_id: Option<String>,
    /// The result's cost if numeric, else the resolved cost, else unknown.
    pub cost: Option<f64>,
    /// "complete", "incomplete", "error", "interrupted" or "pending"
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SpendReport {
    /// In log order, filtered by `since_iso`.
    pub calls: Vec<CallSummary>,
    pub cost_by_day: BTreeMap<String, f64>,
    pub cost_by_model: BTreeMap<String, f64>,
    pub known_total: f64,
    /// Pending with no result, or cost unknown.
    pub unresolved: Vec<CallSummary>,
    /// 1-based line numbers that are not valid records.
    pub corrupt_lines: Vec<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SpendQuery<'a> {
    /// The log as stored; a line that is not valid UTF-8 is one corrupt line.
    pub contents: &'a [u8],
    /// Inclusive, compared on the pending record's time; empty for all records.
    pub since_iso: &'a str,
}

// Everything known about one call_id, gathered from its records in log order.
#[derive(Default)]
struct CallRecords {
    call_id: String,
    earliest_time: String,
    pending_time: Option<String>,
    model_id: Option<String>,
    generation_id: Option<String>,
    has_result: bool,
    outcome: Option<String>,
    served_model: Option<String>,
    result_provider: Option<String>,
    result_cost: Option<f64>,
    resolved_provider: Option<String>,
    resolved_cost: Option<f64>,
}

fn nonempty_string(record: &Map<String, Value>, key: &str) -> bool {
    string_at(record, key).is_some_and(|value| !value.is_empty())
}

fn optional_string(record: &Map<String, Value>, key: &str) -> bool {
    record
        .get(key)
        .is_none_or(|value| value.is_null() || value.is_string())
}

fn optional_cost(record: &Map<String, Value>, key: &str) -> bool {
    record.get(key).is_none_or(Value::is_null) || number_at(record, key).is_some()
}

fn valid_record_fields(record: &Map<String, Value>, kind: &str) -> bool {
    if string_at(record, "time").and_then(parse_iso_utc).is_none() {
        return false;
    }
    if !["served_model", "provider", "model"]
        .iter()
        .all(|key| optional_string(record, key))
    {
        return false;
    }
    match kind {
        "pending" => nonempty_string(record, "model_id"),
        "generation" => string_at(record, "generation_id").is_some_and(valid_generation_id),
        "resolved" => optional_cost(record, "total_cost"),
        "result" => {
            string_at(record, "outcome").is_some_and(|outcome| OUTCOMES.contains(&outcome))
                && optional_cost(record, "cost")
        }
        _ => false,
    }
}

fn parse_record(line: &[u8]) -> Option<Map<String, Value>> {
    let Value::Object(record) = parse_json(line)? else {
        return None;
    };
    let valid = integer_at(&record, "v") == Some(RECORD_VERSION)
        && nonempty_string(&record, "call_id")
        && string_at(&record, "type").is_some_and(|kind| valid_record_fields(&record, kind));
    valid.then_some(record)
}

impl CallRecords {
    fn absorb(&mut self, record: &Map<String, Value>) {
        if let Some(time) = string_at(record, "time")
            && (self.earliest_time.is_empty() || time < self.earliest_time.as_str())
        {
            time.clone_into(&mut self.earliest_time);
        }
        match string_at(record, "type").unwrap_or_default() {
            "pending" => self.absorb_pending(record),
            "generation" => self.absorb_generation(record),
            "result" => self.absorb_result(record),
            "resolved" => self.absorb_resolved(record),
            _ => {}
        }
    }

    fn absorb_pending(&mut self, record: &Map<String, Value>) {
        if self.pending_time.is_some() {
            return;
        }
        self.pending_time = owned_string_at(record, "time");
        self.model_id = owned_string_at(record, "model_id");
    }

    fn absorb_generation(&mut self, record: &Map<String, Value>) {
        if self.generation_id.is_none() {
            self.generation_id =
                owned_string_at(record, "generation_id").filter(|id| !id.is_empty());
        }
    }

    fn absorb_result(&mut self, record: &Map<String, Value>) {
        if self.has_result {
            return;
        }
        self.has_result = true;
        self.outcome = owned_string_at(record, "outcome");
        self.served_model = owned_string_at(record, "served_model");
        self.result_provider = owned_string_at(record, "provider");
        self.result_cost = number_at(record, "cost");
    }

    // A charge may be resolved more than once (retried lookups); only the first counts.
    fn absorb_resolved(&mut self, record: &Map<String, Value>) {
        if self.resolved_cost.is_some() {
            return;
        }
        self.resolved_cost = number_at(record, "total_cost");
        if self.resolved_provider.is_none() {
            self.resolved_provider = owned_string_at(record, "provider");
        }
    }

    fn summarize(self) -> CallSummary {
        let state = if self.has_result {
            self.outcome.unwrap_or_else(|| "unknown".to_owned())
        } else {
            "pending".to_owned()
        };
        CallSummary {
            call_id: self.call_id,
            time: self.pending_time.unwrap_or(self.earliest_time),
            model: self
                .model_id
                .or(self.served_model)
                .unwrap_or_else(|| "unknown".to_owned()),
            provider: self.result_provider.or(self.resolved_provider),
            generation_id: self.generation_id,
            // The stream's cost and the looked-up charge describe the same call; never add both.
            cost: self.result_cost.or(self.resolved_cost),
            state,
        }
    }
}

impl SpendReport {
    fn add_call(&mut self, call: CallSummary) {
        if let Some(cost) = call.cost {
            self.known_total += cost;
            let day = call.time.get(..ISO_DATE_LENGTH).unwrap_or(&call.time);
            *self.cost_by_day.entry(day.to_owned()).or_default() += cost;
            *self.cost_by_model.entry(call.model.clone()).or_default() += cost;
        }
        if call.state == "pending" || call.cost.is_none() {
            self.unresolved.push(call.clone());
        }
        self.calls.push(call);
    }
}

/// Folds records by call_id into one call and one cost.
#[must_use]
pub fn fold_log(query: &SpendQuery<'_>) -> SpendReport {
    let mut report = SpendReport::default();
    let mut calls: Vec<CallRecords> = Vec::new();
    let mut index_by_id: HashMap<String, usize> = HashMap::new();
    for (index, line) in query.contents.split(|byte| *byte == b'\n').enumerate() {
        if line.is_empty() {
            continue;
        }
        let Some(record) = parse_record(line) else {
            report.corrupt_lines.push(index + 1);
            continue;
        };
        let call_id = string_at(&record, "call_id").unwrap_or_default();
        let position = *index_by_id.entry(call_id.to_owned()).or_insert_with(|| {
            calls.push(CallRecords {
                call_id: call_id.to_owned(),
                ..CallRecords::default()
            });
            calls.len() - 1
        });
        if let Some(call) = calls.get_mut(position) {
            call.absorb(&record);
        }
    }
    for call in calls {
        let summary = call.summarize();
        if !query.since_iso.is_empty() && summary.time.as_str() < query.since_iso {
            continue;
        }
        report.add_call(summary);
    }
    report
}

#[must_use]
pub fn format_spend(report: &SpendReport) -> String {
    let mut text = format!(
        "Known spend: {} across {} calls ({} unresolved)\n",
        format_usd(report.known_total),
        report.calls.len(),
        report.unresolved.len()
    );
    if !report.cost_by_day.is_empty() {
        text.push_str("\nBy day:\n");
        for (day, cost) in &report.cost_by_day {
            text.push_str(&format!(
                "  {}  {}\n",
                display_metadata(day),
                format_usd(*cost)
            ));
        }
    }
    if !report.cost_by_model.is_empty() {
        text.push_str("\nBy model:\n");
        for (model, cost) in &report.cost_by_model {
            text.push_str(&format!(
                "  {}  {}\n",
                display_metadata(model),
                format_usd(*cost)
            ));
        }
    }
    if !report.unresolved.is_empty() {
        text.push_str("\nUnresolved calls (no result yet, or cost unknown):\n");
        for call in &report.unresolved {
            text.push_str(&format!(
                "  {}  {}  {}  {}\n",
                display_metadata(&call.call_id),
                display_metadata(&call.time),
                display_metadata(&call.model),
                display_metadata(&call.state)
            ));
        }
    }
    if !report.corrupt_lines.is_empty() {
        let numbers: Vec<String> = report.corrupt_lines.iter().map(usize::to_string).collect();
        text.push_str(&format!(
            "\nCorrupt log lines (not valid records, not counted): {}\n",
            numbers.join(", ")
        ));
    }
    text
}

fn count_text(count: Option<i64>) -> String {
    count.map_or_else(|| "unknown".to_owned(), with_commas)
}

// " (LABEL N)" for a count above zero; a zero or unknown breakdown tells the reader nothing.
fn detail_text(label: &str, count: Option<i64>) -> String {
    count
        .filter(|count| *count > 0)
        .map_or_else(String::new, |count| {
            format!(" ({label} {})", with_commas(count))
        })
}

/// The final stderr line, for example "cost $0.0412 | google/gemini-4-argon via Google Vertex
/// | in 18,204 (cached 12,000) | out 3,911 (reasoning 2,870)". An unknown cost or total prints
/// as "unknown"; the cached and reasoning counts appear only when above zero. The caller prints
/// the answer file on its own line, so this one stays short enough to read without wrapping.
#[must_use]
pub fn format_cost_line(result: &ResultInfo, model_id: &str) -> String {
    let usage = &result.usage;
    let tier = result
        .service_tier
        .as_deref()
        .filter(|tier| !tier.is_empty())
        .map_or_else(String::new, |tier| format!(" ({})", display_metadata(tier)));
    format!(
        "cost {} | {} via {}{tier} | in {}{} | out {}{}",
        usage.cost.map_or_else(|| "unknown".to_owned(), format_usd),
        display_metadata(result.served_model.as_deref().unwrap_or(model_id)),
        display_metadata(result.provider.as_deref().unwrap_or("unknown provider")),
        count_text(usage.prompt_tokens),
        detail_text("cached", usage.cached_tokens),
        count_text(usage.completion_tokens),
        detail_text("reasoning", usage.reasoning_tokens)
    )
}

#[cfg(test)]
mod tests;
