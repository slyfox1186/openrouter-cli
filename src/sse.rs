//! Server-sent events framing and the OpenRouter Chat Completions stream read from it.

use serde_json::Value;

use crate::account::{parse_json, whole_count};
use crate::error::{Exit, Result, fail};
use crate::types::{Usage, valid_generation_id};

pub const DEFAULT_MAX_EVENT_BYTES: usize = 16 << 20;

const DATA_FIELD: &[u8] = b"data";
const DONE_MARKER: &[u8] = b"[DONE]";

/// Server-sent events decoder. Accepts bytes split anywhere (inside UTF-8 sequences, line
/// endings or field names), LF, CRLF or lone CR line endings, multi-line `data` fields and `:`
/// comment lines. Payloads are bytes: whether they are valid UTF-8 is for the JSON reader to
/// decide.
#[derive(Debug, Clone)]
pub struct SseParser {
    max_event_bytes: usize,
    line: Vec<u8>,
    data: Vec<u8>,
    has_data: bool,
    pending_cr: bool,
    comments: usize,
}

impl Default for SseParser {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_EVENT_BYTES)
    }
}

// Value of a `data` field line, or `None` for any other field.
fn data_value(line: &[u8]) -> Option<&[u8]> {
    match line.iter().position(|byte| *byte == b':') {
        None => (line == DATA_FIELD).then_some(&[][..]),
        Some(colon) => {
            let (name, rest) = line.split_at(colon);
            if name != DATA_FIELD {
                return None;
            }
            let value = rest.get(1..).unwrap_or_default();
            Some(value.strip_prefix(b" ").unwrap_or(value))
        }
    }
}

impl SseParser {
    #[must_use]
    pub const fn new(max_event_bytes: usize) -> Self {
        Self {
            max_event_bytes,
            line: Vec::new(),
            data: Vec::new(),
            has_data: false,
            pending_cr: false,
            comments: 0,
        }
    }

    pub(crate) const fn comments(&self) -> usize {
        self.comments
    }

    /// CR already ends a line. A possible following LF does not imply an unfinished frame.
    pub(crate) const fn has_pending_input(&self) -> bool {
        self.has_data || !self.line.is_empty()
    }

    /// Appends the joined `data` payload of every event this call completes. `Exit::Api` when
    /// one event grows past the size limit or a line holds a NUL; events completed earlier in
    /// the same call are still appended.
    pub fn feed(&mut self, bytes: &[u8], events: &mut Vec<Vec<u8>>) -> Result<()> {
        let mut rest = bytes;
        while let Some((&first, after_first)) = rest.split_first() {
            // A CR ending the previous piece and an LF starting this one form one CRLF line
            // break.
            if std::mem::take(&mut self.pending_cr) && first == b'\n' {
                rest = after_first;
                continue;
            }
            let end = rest
                .iter()
                .position(|byte| *byte == b'\r' || *byte == b'\n');
            let (piece, tail) = rest.split_at(end.unwrap_or(rest.len()));
            // Checked per line, so events completed before a bad byte are still returned.
            if piece.contains(&0) {
                return fail(Exit::Api, "invalid control byte in server-sent event");
            }
            self.line.extend_from_slice(piece);
            if self.line.len() + self.data.len() > self.max_event_bytes {
                return fail(Exit::Api, "server-sent event exceeds the size limit");
            }
            let Some((&line_break, after_break)) = tail.split_first() else {
                break;
            };
            self.pending_cr = line_break == b'\r';
            rest = after_break;
            if self.line.is_empty() {
                if self.has_data {
                    events.push(std::mem::take(&mut self.data));
                    self.has_data = false;
                }
            } else if self.line.starts_with(b":") {
                self.comments = self.comments.saturating_add(1);
            } else if let Some(value) = data_value(&self.line) {
                if self.has_data {
                    self.data.push(b'\n');
                }
                self.data.extend_from_slice(value);
                self.has_data = true;
            }
            self.line.clear();
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct StreamOutcome {
    pub text: String,
    pub finish_reason: Option<String>,
    pub native_finish_reason: Option<String>,
    pub generation_id: Option<String>,
    pub served_model: Option<String>,
    pub provider: Option<String>,
    pub service_tier: Option<String>,
    pub error_code: Option<String>,
    pub error_type: Option<String>,
    /// OpenRouter's message, or a fallback when it had none.
    pub error_message: Option<String>,
    pub usage: Usage,
    pub done: bool,
}

/// Non-empty text, finish_reason "stop", [DONE] received and no error.
#[must_use]
pub fn stream_complete(outcome: &StreamOutcome) -> bool {
    !outcome.text.is_empty()
        && outcome.finish_reason.as_deref() == Some("stop")
        && outcome.done
        && outcome.error_code.is_none()
        && outcome.error_type.is_none()
        && outcome.error_message.is_none()
}

// Chunk fields are read defensively: a missing key or a value of an unexpected type yields
// nothing instead of failing, so one odd chunk never aborts a paid stream.
static ABSENT: Value = Value::Null;

fn member<'a>(object: &'a Value, key: &str) -> &'a Value {
    object.get(key).unwrap_or(&ABSENT)
}

fn string_member(object: &Value, key: &str) -> Option<String> {
    member(object, key).as_str().map(str::to_owned)
}

fn count_member(object: &Value, key: &str) -> Option<i64> {
    whole_count(member(object, key))
}

fn number_member(object: &Value, key: &str) -> Option<f64> {
    member(object, key)
        .as_f64()
        .filter(|number| number.is_finite() && *number >= 0.0)
}

// Chat Completions error codes are HTTP status numbers.
fn code_member(object: &Value, key: &str) -> Option<String> {
    let value = member(object, key);
    (value.is_i64() || value.is_u64()).then(|| value.to_string())
}

// Keeps the previous value when the chunk has none, because later chunks carry null finish
// reasons and omit fields already sent.
fn record_known<T>(target: &mut Option<T>, value: Option<T>) {
    if value.is_some() {
        *target = value;
    }
}

fn record_string(target: &mut Option<String>, object: &Value, key: &str) {
    record_known(target, string_member(object, key));
}

fn record_provider(body: &Value, outcome: &mut StreamOutcome) {
    let available = member(
        member(member(body, "openrouter_metadata"), "endpoints"),
        "available",
    );
    let Some(endpoints) = available.as_array() else {
        return;
    };
    if let Some(endpoint) = endpoints
        .iter()
        .find(|endpoint| member(endpoint, "selected").as_bool() == Some(true))
    {
        record_string(&mut outcome.provider, endpoint, "provider");
    }
}

// The first error is the cause; a later error object or error finish must not replace its
// code or message. error_type stays a local classification because it is persisted in the
// cost log.
fn record_error(error: &Value, outcome: &mut StreamOutcome) {
    if outcome.error_code.is_none() {
        outcome.error_code = code_member(error, "code");
    }
    outcome.error_type = Some("provider_error".to_owned());
    if outcome.error_message.is_none() {
        let message = string_member(error, "message").filter(|message| !message.is_empty());
        outcome.error_message =
            Some(message.unwrap_or_else(|| "OpenRouter reported an error".to_owned()));
    }
}

pub(crate) fn record_usage(usage: &Value, totals: &mut Usage) {
    let prompt_details = member(usage, "prompt_tokens_details");
    let completion_details = member(usage, "completion_tokens_details");
    record_known(
        &mut totals.prompt_tokens,
        count_member(usage, "prompt_tokens"),
    );
    record_known(
        &mut totals.cached_tokens,
        count_member(prompt_details, "cached_tokens"),
    );
    record_known(
        &mut totals.cache_write_tokens,
        count_member(prompt_details, "cache_write_tokens"),
    );
    record_known(
        &mut totals.completion_tokens,
        count_member(usage, "completion_tokens"),
    );
    record_known(
        &mut totals.reasoning_tokens,
        count_member(completion_details, "reasoning_tokens"),
    );
    record_known(&mut totals.cost, number_member(usage, "cost"));
}

fn record_chunk(chunk: &Value, outcome: &mut StreamOutcome) {
    if outcome.generation_id.is_none() {
        outcome.generation_id = string_member(chunk, "id").filter(|id| valid_generation_id(id));
    }
    record_string(&mut outcome.served_model, chunk, "model");
    record_provider(chunk, outcome);
    record_string(&mut outcome.service_tier, chunk, "service_tier");
    let error = member(chunk, "error");
    if error.is_object() {
        record_error(error, outcome);
    }
    let usage = member(chunk, "usage");
    if usage.is_object() {
        record_usage(usage, &mut outcome.usage);
    }
}

fn record_choice(
    chunk: &Value,
    outcome: &mut StreamOutcome,
    show_reasoning: bool,
) -> (String, String) {
    let Some(choice) = member(chunk, "choices")
        .as_array()
        .and_then(|choices| choices.first())
    else {
        return (String::new(), String::new());
    };
    record_string(&mut outcome.finish_reason, choice, "finish_reason");
    record_string(
        &mut outcome.native_finish_reason,
        choice,
        "native_finish_reason",
    );
    if outcome.finish_reason.as_deref() == Some("error") && outcome.error_type.is_none() {
        outcome.error_type = Some("provider_error".to_owned());
        outcome.error_message = Some("the provider stopped the answer with an error".to_owned());
    }
    if outcome.error_type.is_some() {
        return (String::new(), String::new());
    }
    let delta = member(choice, "delta");
    let answer = string_member(delta, "content").unwrap_or_default();
    outcome.text.push_str(&answer);
    let reasoning = if show_reasoning {
        reasoning_text(delta)
    } else {
        String::new()
    };
    (answer, reasoning)
}

fn reasoning_text(delta: &Value) -> String {
    // The flat field can repeat the same text as the structured blocks.
    if let Some(text) = delta["reasoning"].as_str().filter(|text| !text.is_empty()) {
        return text.to_owned();
    }
    delta["reasoning_details"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|detail| match detail["type"].as_str() {
            Some("reasoning.text") => detail["text"].as_str(),
            Some("reasoning.summary") => detail["summary"].as_str(),
            _ => None,
        })
        .collect()
}

/// Interprets OpenRouter Chat Completions stream payloads.
#[derive(Debug, Clone, Default)]
pub struct ChatStream {
    outcome: StreamOutcome,
}

impl ChatStream {
    /// Applies one `data` payload ("[DONE]" or a JSON chunk) and returns the answer text it
    /// added. A chunk with a top-level `error` records the error; later chunks are still read
    /// so trailing usage is captured. `Exit::Api` only for a payload that is not a JSON object
    /// (invalid UTF-8 included).
    pub fn on_data(&mut self, payload: impl AsRef<[u8]>) -> Result<String> {
        self.on_data_with_reasoning(payload, false)
            .map(|(answer, _)| answer)
    }

    /// Returns the answer and displayable reasoning from this event. Only the answer becomes
    /// part of the stream outcome.
    pub(crate) fn on_data_with_reasoning(
        &mut self,
        payload: impl AsRef<[u8]>,
        show_reasoning: bool,
    ) -> Result<(String, String)> {
        let payload = payload.as_ref();
        // [DONE] ends the answer; nothing after it may add text, usage or an error.
        if self.outcome.done {
            return Ok((String::new(), String::new()));
        }
        if payload == DONE_MARKER {
            self.outcome.done = true;
            return Ok((String::new(), String::new()));
        }
        // An empty data event carries nothing; failing on it would abort a call that is being
        // billed.
        if payload.is_empty() {
            return Ok((String::new(), String::new()));
        }
        let Some(chunk) = parse_json(payload).filter(Value::is_object) else {
            return fail(Exit::Api, "invalid JSON object in stream");
        };
        record_chunk(&chunk, &mut self.outcome);
        Ok(record_choice(&chunk, &mut self.outcome, show_reasoning))
    }

    #[must_use]
    pub const fn outcome(&self) -> &StreamOutcome {
        &self.outcome
    }
}

/// Reads a non-streamed error body (HTTP error status or a JSON body without SSE framing) into
/// the error fields of an outcome. False when the body is not a recognizable error.
pub fn parse_error_body(body: impl AsRef<[u8]>, outcome: &mut StreamOutcome) -> bool {
    let Some(parsed) = parse_json(body.as_ref()) else {
        return false;
    };
    let error = member(&parsed, "error");
    if !error.is_object() {
        return false;
    }
    record_error(error, outcome);
    record_provider(&parsed, outcome);
    true
}

#[cfg(test)]
mod tests;
