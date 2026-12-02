//! Parsing and display of OpenRouter account endpoints (shapes from
//! <https://openrouter.ai/openapi.json>). Parsers fail with `Exit::Api` naming the endpoint,
//! never echoing response text. Absent or null optional fields stay `None` and display as
//! "n/a"; amounts are USD.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::error::{Error, Exit, Result};
use crate::term::{display_metadata, sanitize_for_display};
use crate::time::{format_date, parse_date};

const KEY_PATH: &str = "/key";
const KEYS_PATH: &str = "/keys";
const CREDITS_PATH: &str = "/credits";
const ACTIVITY_PATH: &str = "/activity";
const MEMBERS_PATH: &str = "/organization/members";

const NOT_AVAILABLE: &str = "n/a";
const MIN_ACTIVITY_DAYS: i32 = 1;
const MAX_ACTIVITY_DAYS: i32 = 30;
const MONEY_DECIMALS: usize = 4;
const MAX_MONEY_DECIMALS: usize = 8;
const SMALLEST_FOUR_DECIMAL_AMOUNT: f64 = 0.0001;
const GENERAL_PRECISION: i32 = 6;
const DATE_LENGTH: usize = 10;
const DATE_PATTERN: &str = "9999-99-99";
const TIMESTAMP_PATTERN: &str = "9999-99-99 99:99:99";
const HOUR_OFFSET: usize = 11;
const MINUTE_OFFSET: usize = 14;
const SECOND_OFFSET: usize = 17;
const MAX_HOUR: u8 = 23;
const MAX_MINUTE: u8 = 59;
const MAX_SECOND: u8 = 59;
const COLUMN_GAP: usize = 2;
const LABEL_WIDTH: usize = 20;
const MAX_REASON_BYTES: usize = 400;
const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";

/// Parses a JSON document the way every reader of API replies and stored records does: a
/// leading UTF-8 byte order mark is skipped, and anything that is not one complete JSON value
/// of the wanted shape (invalid UTF-8 included) is `None`.
pub(crate) fn parse_json_as<T: DeserializeOwned>(text: &[u8]) -> Option<T> {
    serde_json::from_slice(text.strip_prefix(UTF8_BOM).unwrap_or(text)).ok()
}

pub(crate) fn parse_json(text: &[u8]) -> Option<Value> {
    parse_json_as(text)
}

/// The JSON type of a value as error messages name it.
pub(crate) const fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// A non-negative whole number that fits `i64`; anything else is `None`.
pub(crate) fn whole_count(value: &Value) -> Option<i64> {
    value.as_u64().and_then(|count| i64::try_from(count).ok())
}

/// USD with 4 decimals, more for sub-cent amounts so a small charge never prints as $0.0000.
#[must_use]
pub fn format_usd(amount: f64) -> String {
    if amount < 0.0 {
        format!("-{}", unsigned_money(-amount))
    } else {
        unsigned_money(amount)
    }
}

/// GET /key with the inference key: the calling key's own label, usage and limit.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct KeyStatus {
    pub label: String,
    pub usage: Option<f64>,
    pub usage_daily: Option<f64>,
    pub usage_weekly: Option<f64>,
    pub usage_monthly: Option<f64>,
    pub limit: Option<f64>,
    pub limit_remaining: Option<f64>,
    pub limit_reset: Option<String>,
    pub expires_at: Option<String>,
    pub is_free_tier: bool,
    pub creator_user_id: Option<String>,
    /// `None` when an individual account owns the key.
    pub organization_id: Option<String>,
    pub workspace_id: Option<String>,
    /// Required in the response: an absent value must not pass as "not a management key".
    pub is_management_key: bool,
}

/// One row of GET /keys (management key). `hash` identifies a key; no secret is ever returned.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct KeyEntry {
    pub hash: String,
    pub label: String,
    pub name: String,
    pub disabled: bool,
    pub created_at: Option<String>,
    pub expires_at: Option<String>,
    pub last_used_at: Option<String>,
    pub usage: Option<f64>,
    pub usage_daily: Option<f64>,
    pub usage_weekly: Option<f64>,
    pub usage_monthly: Option<f64>,
    pub limit: Option<f64>,
    pub limit_remaining: Option<f64>,
    pub limit_reset: Option<String>,
}

/// One row of GET /organization/members (management key).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MemberEntry {
    pub id: String,
    pub email: String,
    pub first_name: Option<String>,
    pub last_name: Option<String>,
    /// For example "org:admin"; new roles are passed through unchanged.
    pub role: String,
}

/// GET /credits (management key).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Credits {
    pub total_credits: f64,
    pub total_usage: f64,
}

/// GET /activity (management key): rows per UTC date, model and endpoint for the last 30
/// completed UTC days.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ActivityRow {
    /// YYYY-MM-DD
    pub date: String,
    pub model: String,
    pub provider: String,
    pub requests: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    /// Shown beside completion tokens, never added to them.
    pub reasoning_tokens: i64,
    pub usage: f64,
}

// Response text is never quoted: an error body can echo what was sent. `detail` names only
// fields, JSON types and row numbers.
fn malformed(path: &str, detail: &str) -> Error {
    Error::new(
        Exit::Api,
        format!("unexpected response from GET {path}: {detail}"),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DataShape {
    Object,
    Array,
}

// The response's `data` member, which must have the given JSON type.
fn response_data(json_text: &[u8], shape: DataShape, path: &str) -> Result<Value> {
    let missing = || malformed(path, "the reply is not a JSON object with a data member");
    let Some(Value::Object(mut document)) = parse_json(json_text) else {
        return Err(missing());
    };
    let data = document.remove("data").ok_or_else(missing)?;
    let matches = match shape {
        DataShape::Object => data.is_object(),
        DataShape::Array => data.is_array(),
    };
    if !matches {
        let expected = if shape == DataShape::Array {
            "an array"
        } else {
            "an object"
        };
        return Err(malformed(
            path,
            &format!("data is {}, expected {expected}", type_name(&data)),
        ));
    }
    Ok(data)
}

/// Reads typed fields from one JSON object. Absent and null fields are `None`; a present field
/// of the wrong type, or a missing required field, marks the object invalid so the caller
/// rejects the whole response instead of showing a guessed value. The first such problem is
/// kept for the error message.
struct FieldReader<'a> {
    object: &'a Map<String, Value>,
    problem: Option<String>,
}

impl<'a> FieldReader<'a> {
    const fn new(object: &'a Map<String, Value>) -> Self {
        Self {
            object,
            problem: None,
        }
    }

    fn finish<T>(self, value: T) -> std::result::Result<T, String> {
        match self.problem {
            None => Ok(value),
            Some(problem) => Err(problem),
        }
    }

    fn lookup(&self, key: &str) -> Option<&'a Value> {
        self.object.get(key).filter(|value| !value.is_null())
    }

    fn optional_text(&mut self, key: &str) -> Option<String> {
        let value = self.lookup(key)?;
        match value {
            Value::String(text) => Some(text.clone()),
            _ => self.wrong_type(key, value, "a string"),
        }
    }

    fn optional_number(&mut self, key: &str) -> Option<f64> {
        let value = self.lookup(key)?;
        match value.as_f64() {
            Some(number) => Some(number),
            None => self.wrong_type(key, value, "a number"),
        }
    }

    fn optional_count(&mut self, key: &str) -> Option<i64> {
        let value = self.lookup(key)?;
        if value.is_u64() {
            if let Some(count) = whole_count(value) {
                return Some(count);
            }
            self.note(format!("field {key} is out of range"));
            return None;
        }
        if value.is_i64() {
            self.note(format!("field {key} is negative"));
            return None;
        }
        self.wrong_type(key, value, "a whole number")
    }

    fn optional_flag(&mut self, key: &str) -> Option<bool> {
        let value = self.lookup(key)?;
        match value {
            Value::Bool(flag) => Some(*flag),
            _ => self.wrong_type(key, value, "a boolean"),
        }
    }

    fn text(&mut self, key: &str) -> String {
        let value = self.optional_text(key);
        self.required(key, value)
    }

    fn number(&mut self, key: &str) -> f64 {
        let value = self.optional_number(key);
        self.required(key, value)
    }

    fn count(&mut self, key: &str) -> i64 {
        let value = self.optional_count(key);
        self.required(key, value)
    }

    fn flag(&mut self, key: &str) -> bool {
        let value = self.optional_flag(key);
        self.required(key, value)
    }

    // A wrong type found by the optional reader is kept over this later "missing".
    fn required<T: Default>(&mut self, key: &str, value: Option<T>) -> T {
        value.unwrap_or_else(|| {
            self.note(format!("field {key} is null or missing"));
            T::default()
        })
    }

    fn wrong_type<T>(&mut self, key: &str, value: &Value, expected: &str) -> Option<T> {
        self.note(format!(
            "field {key} is {}, expected {expected}",
            type_name(value)
        ));
        None
    }

    fn note(&mut self, problem: String) {
        self.problem.get_or_insert(problem);
    }
}

// -------------------------------------------------------------------------------------------
// Display helpers.
// -------------------------------------------------------------------------------------------

/// Digits grouped in threes with commas, sign kept: 1234567 becomes "1,234,567".
pub(crate) fn with_commas(value: i64) -> String {
    let digits = value.to_string();
    let sign = usize::from(digits.starts_with('-'));
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.char_indices() {
        if index > sign && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

// Non-finite values print as the "C" locale's printf does, sign included for a NaN whose sign
// bit is set.
fn non_finite_text(amount: f64) -> Option<&'static str> {
    if amount.is_nan() {
        return Some(if amount.is_sign_negative() {
            "-nan"
        } else {
            "nan"
        });
    }
    if amount.is_infinite() {
        return Some(if amount < 0.0 { "-inf" } else { "inf" });
    }
    None
}

// Fixed notation rounded from the exact binary value, ties to even, like printf's "%.*f".
fn dollars(amount: f64, decimals: usize) -> String {
    match non_finite_text(amount) {
        Some(text) => format!("${text}"),
        None => format!("${amount:.decimals$}"),
    }
}

fn strip_fraction_zeros(text: &str) -> &str {
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.')
    } else {
        text
    }
}

/// printf's "%g": six significant digits, exponent form when the exponent is below -4 or at
/// least 6, trailing zeros removed.
fn general_text(amount: f64) -> String {
    if let Some(text) = non_finite_text(amount) {
        return text.to_owned();
    }
    if amount == 0.0 {
        return if amount.is_sign_negative() { "-0" } else { "0" }.to_owned();
    }
    let sign = if amount < 0.0 { "-" } else { "" };
    let magnitude = amount.abs();
    let digits = (GENERAL_PRECISION - 1).unsigned_abs() as usize;
    let scientific = format!("{magnitude:.digits$e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    if (-4..GENERAL_PRECISION).contains(&exponent) {
        let decimals = (GENERAL_PRECISION - 1 - exponent).unsigned_abs() as usize;
        let fixed = format!("{magnitude:.decimals$}");
        return format!("{sign}{}", strip_fraction_zeros(&fixed));
    }
    let exponent_sign = if exponent < 0 { '-' } else { '+' };
    format!(
        "{sign}{}e{exponent_sign}{:02}",
        strip_fraction_zeros(mantissa),
        exponent.unsigned_abs()
    )
}

fn has_nonzero_digit(text: &str) -> bool {
    text.bytes().any(|byte| (b'1'..=b'9').contains(&byte))
}

// Sub-cent amounts are common with cheap models, so a tiny charge must not print as $0.0000.
fn unsigned_money(amount: f64) -> String {
    if amount <= 0.0 || amount >= SMALLEST_FOUR_DECIMAL_AMOUNT {
        return dollars(amount, MONEY_DECIMALS);
    }
    (MONEY_DECIMALS + 1..=MAX_MONEY_DECIMALS)
        .map(|decimals| dollars(amount, decimals))
        .find(|text| has_nonzero_digit(text))
        .unwrap_or_else(|| format!("${}", general_text(amount)))
}

fn money_text(amount: Option<f64>) -> String {
    amount.map_or_else(|| NOT_AVAILABLE.to_owned(), format_usd)
}

fn text_or_na(text: Option<&String>) -> String {
    text.map_or_else(|| NOT_AVAILABLE.to_owned(), Clone::clone)
}

fn date_part(stamp: Option<&String>) -> String {
    stamp.map_or_else(
        || NOT_AVAILABLE.to_owned(),
        |stamp| stamp[..stamp.floor_char_boundary(DATE_LENGTH)].to_owned(),
    )
}

/// Left-aligned columns sized to their widest cell in bytes; the first row is the header.
fn render_table(rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = Vec::new();
    for row in rows {
        if widths.len() < row.len() {
            widths.resize(row.len(), 0);
        }
        for (cell, width) in row.iter().zip(widths.iter_mut()) {
            *width = (*width).max(cell.len());
        }
    }
    let mut table = String::new();
    for row in rows {
        let mut line = String::new();
        for (cell, width) in row.iter().zip(&widths) {
            let end = line.len() + cell.len().max(width + COLUMN_GAP);
            line.push_str(&display_metadata(cell));
            while line.len() < end {
                line.push(' ');
            }
        }
        table.push_str(line.trim_end_matches(' '));
        table.push('\n');
    }
    table
}

fn render_fields(fields: &[(&str, String)]) -> String {
    fields
        .iter()
        .fold(String::new(), |mut text, (label, value)| {
            let label = format!("{label}:");
            text.push_str(&format!("{label:<LABEL_WIDTH$}"));
            text.push_str(&display_metadata(value));
            text.push('\n');
            text
        })
}

// -------------------------------------------------------------------------------------------
// Dates.
// -------------------------------------------------------------------------------------------

// '9' stands for one ASCII digit; every other character must match exactly.
fn matches_pattern(text: &str, pattern: &str) -> bool {
    text.len() == pattern.len()
        && text.bytes().zip(pattern.bytes()).all(|(got, want)| {
            if want == b'9' {
                got.is_ascii_digit()
            } else {
                got == want
            }
        })
}

// The two digits at `first`, already known to be ASCII digits, read as a number no greater
// than `max`.
fn two_digits_within(text: &[u8], first: usize, max: u8) -> bool {
    match text.get(first..first + 2) {
        Some(&[tens, ones]) => (tens - b'0') * 10 + (ones - b'0') <= max,
        _ => false,
    }
}

// The UTC day of an activity row. OpenRouter's API reference gives `date` as YYYY-MM-DD, but
// the live API (seen 2026-11-11) sends YYYY-MM-DD HH:MM:SS; both are accepted. Rows are totals
// per UTC day, so the day is the date part whatever the time, but the time must be a real one.
fn activity_day(text: &str) -> Option<String> {
    let mut day = text;
    if matches_pattern(text, TIMESTAMP_PATTERN) {
        let bytes = text.as_bytes();
        if !two_digits_within(bytes, HOUR_OFFSET, MAX_HOUR)
            || !two_digits_within(bytes, MINUTE_OFFSET, MAX_MINUTE)
            || !two_digits_within(bytes, SECOND_OFFSET, MAX_SECOND)
        {
            return None;
        }
        day = &text[..DATE_LENGTH];
    }
    (matches_pattern(day, DATE_PATTERN) && parse_date(day).is_some()).then(|| day.to_owned())
}

// -------------------------------------------------------------------------------------------
// Parsing of list rows. Each parser gets a JSON object and returns the row or the problem,
// which names a field but never quotes a value.
// -------------------------------------------------------------------------------------------

type RowParser<Row> = fn(&Map<String, Value>) -> std::result::Result<Row, String>;

fn parse_rows<Row>(json_text: &[u8], path: &str, parse_row: RowParser<Row>) -> Result<Vec<Row>> {
    let data = response_data(json_text, DataShape::Array, path)?;
    data.as_array()
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let number = index + 1;
            let object = item
                .as_object()
                .ok_or_else(|| malformed(path, &format!("row {number} is not an object")))?;
            parse_row(object)
                .map_err(|problem| malformed(path, &format!("row {number}: {problem}")))
        })
        .collect()
}

fn parse_key_entry(item: &Map<String, Value>) -> std::result::Result<KeyEntry, String> {
    let mut fields = FieldReader::new(item);
    let key = KeyEntry {
        hash: fields.text("hash"),
        label: fields.text("label"),
        name: fields.text("name"),
        disabled: fields.flag("disabled"),
        created_at: fields.optional_text("created_at"),
        expires_at: fields.optional_text("expires_at"),
        last_used_at: fields.optional_text("last_used_at"),
        usage: fields.optional_number("usage"),
        usage_daily: fields.optional_number("usage_daily"),
        usage_weekly: fields.optional_number("usage_weekly"),
        usage_monthly: fields.optional_number("usage_monthly"),
        limit: fields.optional_number("limit"),
        limit_remaining: fields.optional_number("limit_remaining"),
        limit_reset: fields.optional_text("limit_reset"),
    };
    fields.finish(key)
}

fn parse_member(item: &Map<String, Value>) -> std::result::Result<MemberEntry, String> {
    let mut fields = FieldReader::new(item);
    let member = MemberEntry {
        id: fields.text("id"),
        email: fields.text("email"),
        first_name: fields.optional_text("first_name"),
        last_name: fields.optional_text("last_name"),
        role: fields.text("role"),
    };
    fields.finish(member)
}

fn parse_activity_row(item: &Map<String, Value>) -> std::result::Result<ActivityRow, String> {
    let mut fields = FieldReader::new(item);
    let row = ActivityRow {
        date: fields.text("date"),
        model: fields.text("model"),
        provider: fields.text("provider_name"),
        requests: fields.count("requests"),
        prompt_tokens: fields.count("prompt_tokens"),
        completion_tokens: fields.count("completion_tokens"),
        reasoning_tokens: fields.count("reasoning_tokens"),
        usage: fields.number("usage"),
    };
    let row = fields.finish(row)?;
    let date = activity_day(&row.date).ok_or("field date is not a YYYY-MM-DD date")?;
    Ok(ActivityRow { date, ..row })
}

// -------------------------------------------------------------------------------------------
// Activity window.
// -------------------------------------------------------------------------------------------

// The CLI validates --days; clamping keeps a bad value from widening or emptying the window
// silently in other callers.
fn clamp_days(days: i32) -> i32 {
    days.clamp(MIN_ACTIVITY_DAYS, MAX_ACTIVITY_DAYS)
}

fn add_into(total: &mut ActivityRow, row: &ActivityRow) {
    total.requests = total.requests.saturating_add(row.requests);
    total.prompt_tokens = total.prompt_tokens.saturating_add(row.prompt_tokens);
    total.completion_tokens = total
        .completion_tokens
        .saturating_add(row.completion_tokens);
    total.reasoning_tokens = total.reasoning_tokens.saturating_add(row.reasoning_tokens);
    total.usage += row.usage;
}

// A total order, so sorting never sees an inconsistent comparison: zero and negative zero are
// one amount, and a NaN sum sorts consistently instead of comparing unequal to everything.
fn usage_order(left: f64, right: f64) -> Ordering {
    let normal = |usage: f64| if usage == 0.0 { 0.0 } else { usage };
    normal(left).total_cmp(&normal(right))
}

fn newest_then_costliest(left: &ActivityRow, right: &ActivityRow) -> Ordering {
    right
        .date
        .cmp(&left.date)
        .then_with(|| usage_order(right.usage, left.usage))
        .then_with(|| (&left.model, &left.provider).cmp(&(&right.model, &right.provider)))
}

fn activity_cells(row: &ActivityRow) -> Vec<String> {
    vec![
        row.date.clone(),
        row.model.clone(),
        row.provider.clone(),
        with_commas(row.requests),
        with_commas(row.prompt_tokens),
        with_commas(row.completion_tokens),
        with_commas(row.reasoning_tokens),
        format_usd(row.usage),
    ]
}

fn activity_range(days: i32, today_utc: &str) -> String {
    match parse_date(today_utc) {
        None => format!("OpenRouter activity for the {days} completed UTC days before {today_utc}"),
        Some(today) => format!(
            "OpenRouter activity from {} to {} UTC ({days} completed days; today, {}, is not \
             included)",
            format_date(today - i64::from(days)),
            format_date(today - 1),
            format_date(today)
        ),
    }
}

pub fn parse_key_status(json_text: impl AsRef<[u8]>) -> Result<KeyStatus> {
    let data = response_data(json_text.as_ref(), DataShape::Object, KEY_PATH)?;
    let empty = Map::new();
    let mut fields = FieldReader::new(data.as_object().unwrap_or(&empty));
    let status = KeyStatus {
        label: fields.text("label"),
        usage: fields.optional_number("usage"),
        usage_daily: fields.optional_number("usage_daily"),
        usage_weekly: fields.optional_number("usage_weekly"),
        usage_monthly: fields.optional_number("usage_monthly"),
        limit: fields.optional_number("limit"),
        limit_remaining: fields.optional_number("limit_remaining"),
        limit_reset: fields.optional_text("limit_reset"),
        expires_at: fields.optional_text("expires_at"),
        is_free_tier: fields.optional_flag("is_free_tier").unwrap_or(false),
        creator_user_id: fields.optional_text("creator_user_id"),
        organization_id: fields.optional_text("organization_id"),
        workspace_id: fields.optional_text("workspace_id"),
        is_management_key: fields.flag("is_management_key"),
    };
    fields
        .finish(status)
        .map_err(|problem| malformed(KEY_PATH, &problem))
}

#[must_use]
pub fn format_key_status(status: &KeyStatus) -> String {
    let fields = [
        ("Key", status.label.clone()),
        (
            "Free tier",
            if status.is_free_tier { "yes" } else { "no" }.to_owned(),
        ),
        ("Used today (UTC)", money_text(status.usage_daily)),
        ("Used this week", money_text(status.usage_weekly)),
        ("Used this month", money_text(status.usage_monthly)),
        ("Used in total", money_text(status.usage)),
        ("Limit", money_text(status.limit)),
        ("Limit remaining", money_text(status.limit_remaining)),
        ("Limit reset", text_or_na(status.limit_reset.as_ref())),
        ("Expires", text_or_na(status.expires_at.as_ref())),
    ];
    render_fields(&fields)
        + "Weeks run Monday to Sunday and months by calendar month, both in UTC.\n"
}

/// One page: the `data` array. An empty vector marks the end of paging.
pub fn parse_keys_page(json_text: impl AsRef<[u8]>) -> Result<Vec<KeyEntry>> {
    parse_rows(json_text.as_ref(), KEYS_PATH, parse_key_entry)
}

/// Table with a first line stating the scope.
#[must_use]
pub fn format_keys(keys: &[KeyEntry]) -> String {
    let text = "API keys in this management key's workspace (an organization-scoped key lists its \
                default workspace), disabled and expired included:\n";
    if keys.is_empty() {
        return format!("{text}No API keys.\n");
    }
    let header = [
        "NAME",
        "LABEL",
        "STATUS",
        "CREATED",
        "EXPIRES",
        "TODAY",
        "WEEK",
        "MONTH",
        "TOTAL",
        "LIMIT",
        "REMAINING",
    ];
    let mut rows = vec![header.map(str::to_owned).to_vec()];
    rows.extend(keys.iter().map(|key| {
        vec![
            key.name.clone(),
            key.label.clone(),
            if key.disabled { "disabled" } else { "enabled" }.to_owned(),
            date_part(key.created_at.as_ref()),
            date_part(key.expires_at.as_ref()),
            money_text(key.usage_daily),
            money_text(key.usage_weekly),
            money_text(key.usage_monthly),
            money_text(key.usage),
            money_text(key.limit),
            money_text(key.limit_remaining),
        ]
    }));
    text.to_owned() + &render_table(&rows)
}

/// One page: the `data` array (total_count is ignored). An empty vector marks the end of paging.
pub fn parse_members_page(json_text: impl AsRef<[u8]>) -> Result<Vec<MemberEntry>> {
    parse_rows(json_text.as_ref(), MEMBERS_PATH, parse_member)
}

pub fn parse_credits(json_text: impl AsRef<[u8]>) -> Result<Credits> {
    let data = response_data(json_text.as_ref(), DataShape::Object, CREDITS_PATH)?;
    let empty = Map::new();
    let mut fields = FieldReader::new(data.as_object().unwrap_or(&empty));
    let credits = Credits {
        total_credits: fields.number("total_credits"),
        total_usage: fields.number("total_usage"),
    };
    fields
        .finish(credits)
        .map_err(|problem| malformed(CREDITS_PATH, &problem))
}

/// Credits bought minus used, with floating-point cancellation noise near zero removed.
#[must_use]
pub fn remaining_credit(credits: &Credits) -> f64 {
    let difference = credits.total_credits - credits.total_usage;
    // Subtraction of near-equal doubles leaves noise of a few ulps (10 - 10.000000000000002),
    // which would print as -$1.77636e-15; real balances are far larger than that tolerance.
    const ULPS: f64 = 8.0;
    let tolerance =
        ULPS * f64::EPSILON * credits.total_credits.abs().max(credits.total_usage.abs());
    if difference.abs() <= tolerance {
        0.0
    } else {
        difference
    }
}

/// Purchased, used and remaining.
#[must_use]
pub fn format_credits(credits: &Credits) -> String {
    render_fields(&[
        ("Purchased", format_usd(credits.total_credits)),
        ("Used", format_usd(credits.total_usage)),
        ("Remaining", format_usd(remaining_credit(credits))),
    ])
}

pub fn parse_activity(json_text: impl AsRef<[u8]>) -> Result<Vec<ActivityRow>> {
    parse_rows(json_text.as_ref(), ACTIVITY_PATH, parse_activity_row)
}

/// Keeps rows whose date is one of the `days` completed UTC days before `today_utc`
/// (YYYY-MM-DD), sums rows sharing date, model and provider, and sorts by date (newest first),
/// then usage (largest first). `days` is clamped to 1 to 30.
#[must_use]
pub fn summarize_activity(rows: &[ActivityRow], days: i32, today_utc: &str) -> Vec<ActivityRow> {
    let Some(today) = parse_date(today_utc) else {
        return Vec::new();
    };
    let first = today - i64::from(clamp_days(days));
    // Activity is reported per endpoint, so one model and provider can have several rows a day.
    let mut merged: BTreeMap<(&str, &str, &str), ActivityRow> = BTreeMap::new();
    for row in rows {
        if !parse_date(&row.date).is_some_and(|day| (first..today).contains(&day)) {
            continue;
        }
        merged
            .entry((&row.date, &row.model, &row.provider))
            .and_modify(|total| add_into(total, row))
            .or_insert_with(|| row.clone());
    }
    let mut summary: Vec<ActivityRow> = merged.into_values().collect();
    summary.sort_by(newest_then_costliest);
    summary
}

/// Table plus a total line; states the date range shown.
#[must_use]
pub fn format_activity(rows: &[ActivityRow], days: i32, today_utc: &str) -> String {
    let shown_days = clamp_days(days);
    let summary = summarize_activity(rows, shown_days, today_utc);
    let mut text = activity_range(shown_days, today_utc) + "\n";
    let mut total = ActivityRow::default();
    if summary.is_empty() {
        text.push_str("No activity in this range.\n");
    } else {
        let header = [
            "DATE",
            "MODEL",
            "PROVIDER",
            "REQUESTS",
            "PROMPT",
            "COMPLETION",
            "REASONING",
            "COST",
        ];
        let mut table = vec![header.map(str::to_owned).to_vec()];
        for row in &summary {
            table.push(activity_cells(row));
            add_into(&mut total, row);
        }
        text.push_str(&render_table(&table));
    }
    text.push_str(&format!(
        "Total: {} requests; {} prompt, {} completion and {} reasoning tokens; {}\n",
        with_commas(total.requests),
        with_commas(total.prompt_tokens),
        with_commas(total.completion_tokens),
        with_commas(total.reasoning_tokens),
        format_usd(total.usage)
    ));
    text
}

/// The non-empty `error.message` string of an OpenRouter error body. The HTTP status, not the
/// body's `error.code`, decides what a refusal means.
#[must_use]
pub fn api_error_message(body: impl AsRef<[u8]>) -> Option<String> {
    let document = parse_json(body.as_ref())?;
    match document.get("error")?.as_object()?.get("message")? {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        _ => None,
    }
}

/// That message as one terminal-safe line of at most 400 bytes, for an error report.
#[must_use]
pub fn provider_reason(body: impl AsRef<[u8]>) -> Option<String> {
    api_error_message(body)
        .map(|message| sanitize_for_display(&display_metadata(&message), MAX_REASON_BYTES))
}

#[cfg(test)]
mod tests;
