//! The model catalog, provider endpoints, name resolution, saved aliases and their display.
//!
//! The catalog is cached under the state directory as `catalog.json`
//! (`{"fetched_at": ..., "body": <the /models response verbatim>}`) and aliases are kept in
//! `models.json`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;
use std::time::Duration;

use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::account::{parse_json, parse_json_as};
use crate::error::{Error, Exit, Result, fail};
use crate::fsutil::{
    FileLock, atomic_write, ensure_private_dir, file_present, lock_state_file, read_private_file,
};
use crate::term::display_metadata;
use crate::time::{parse_iso_utc, unix_now, utc_now_iso};

const CATALOG_FILE_NAME: &str = "catalog.json";
const ALIASES_FILE_NAME: &str = "models.json";
const ALIASES_LOCK_NAME: &str = "models.lock";
const BATCH_SUFFIX: &str = ":batch";
/// The request path of the catalog that `load_catalog` passes to its fetch function.
pub const CATALOG_PATH: &str = "/models";
// The suffixes OpenRouter's model-variants guide lists (fetched 2026-11-11): catalog variants
// (free, batch, and the deprecated thinking and extended) and routing variants (nitro, floor,
// exacto, and the deprecated online). None of them is ever a provider tag.
const VARIANT_WORDS: [&str; 8] = [
    "free", "batch", "thinking", "extended", "nitro", "floor", "exacto", "online",
];
const ASCII_DELETE: u8 = 0x7f;
const LATEST_PREFIX: char = '~';

const NOT_AVAILABLE: &str = "n/a";
// OpenRouter publishes "-1" for routers, whose charge is that of the model they pick.
const VARIABLE_PRICE: &str = "variable";
const PER_MILLION_SHIFT: usize = 6;
const PER_REQUEST_SHIFT: usize = 0;
const MAX_PRICE_DECIMALS: usize = 4;
const MIN_PRICE_DECIMALS: usize = 2;
const DIGITS_PER_GROUP: usize = 3;
const COLUMN_GAP: usize = 2;
const LABEL_WIDTH: usize = 20;

/// How a model lets a request choose its reasoning effort.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EffortSupport {
    /// No `reasoning.supported_efforts` field: effort cannot be selected.
    #[default]
    None,
    /// `supported_efforts` is null: every effort is accepted.
    Any,
    /// `supported_efforts` is a list.
    Listed,
}

/// Decimal USD per token as published; absent means not published.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Pricing {
    pub prompt: Option<String>,
    pub completion: Option<String>,
    pub input_cache_read: Option<String>,
    pub input_cache_write: Option<String>,
    pub internal_reasoning: Option<String>,
    pub request: Option<String>,
    pub has_overrides: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
    pub canonical_slug: String,
    /// The concrete slug of a `~author/family-latest` row.
    pub alias_target: Option<String>,
    pub context_length: i64,
    /// `top_provider.max_completion_tokens`
    pub max_completion_tokens: Option<i64>,
    pub open_weights: Option<bool>,
    pub has_reasoning: bool,
    pub reasoning_mandatory: bool,
    pub effort_support: EffortSupport,
    pub supported_efforts: Vec<String>,
    pub default_effort: Option<String>,
    pub supported_parameters: Vec<String>,
    pub pricing: Pricing,
    pub expiration_date: Option<String>,
    pub created: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AliasEntry {
    pub model_id: String,
    /// ISO 8601 UTC
    pub saved: String,
}

/// What a name resolves to. A found `~...-latest` alias has already been followed to its
/// concrete model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    Found(Box<ModelInfo>),
    Ambiguous(Vec<ModelInfo>),
    None,
}

/// One provider endpoint of a model, from GET /api/v1/models/{id}/endpoints.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Endpoint {
    /// Routing slug, e.g. "google-vertex/global"; accepted by --provider.
    pub tag: String,
    pub provider_name: String,
    /// Decimal USD per token as published.
    pub prompt_price: Option<String>,
    pub completion_price: Option<String>,
    pub context_length: i64,
    pub max_completion_tokens: Option<i64>,
    pub service_tier: Option<String>,
    pub quantization: String,
    pub safety_retention: bool,
    /// OpenRouter reports zero for normal service. Missing status provides no health evidence.
    pub status: Option<i32>,
    pub uptime_last_5m: Option<f64>,
    pub uptime_last_30m: Option<f64>,
    pub uptime_last_1d: Option<f64>,
    pub latency_last_30m: Percentiles,
    pub throughput_last_30m: Percentiles,
    pub zdr: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize)]
pub struct Percentiles {
    pub p50: Option<f64>,
    pub p75: Option<f64>,
    pub p90: Option<f64>,
    pub p99: Option<f64>,
}

/// `-m MODEL:TAG`: the model reference and the provider tag after its last colon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelChoice {
    pub model: String,
    pub provider: Option<String>,
}

/// Fetches one API path (such as `/models`) and returns the body of a successful GET.
pub type FetchText<'a> = dyn Fn(&str) -> Result<String> + 'a;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Catalog {
    pub models: Vec<ModelInfo>,
    /// ISO 8601 UTC
    pub fetched_at: String,
    pub stale: bool,
}

// ---------------------------------------------------------------------------------------------
// JSON access that tolerates missing and wrong-typed fields.
// ---------------------------------------------------------------------------------------------

fn string_member(object: &Value, key: &str) -> Option<String> {
    object.get(key)?.as_str().map(str::to_owned)
}

/// Integers only: a float or a value outside i64 counts as absent.
fn integer_member(object: &Value, key: &str) -> Option<i64> {
    object.get(key)?.as_i64()
}

fn string_array(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------
// Catalog parsing. The catalog is several megabytes and parsed on every run, so it is read in
// one pass: each entry keeps only the fields below and skips the rest unparsed. Any value of
// the wrong shape is read as absent, and a repeated key keeps its last value.
// ---------------------------------------------------------------------------------------------

const MODEL_FIELDS: [&str; 12] = [
    "id",
    "name",
    "canonical_slug",
    "created",
    "context_length",
    "top_provider",
    "alias_target",
    "hugging_face_id",
    "supported_parameters",
    "expiration_date",
    "pricing",
    "reasoning",
];

fn skip_seq<'de, A: SeqAccess<'de>>(seq: A) -> std::result::Result<(), A::Error> {
    IgnoredAny.visit_seq(seq).map(|_| ())
}

fn skip_map<'de, A: MapAccess<'de>>(map: A) -> std::result::Result<(), A::Error> {
    IgnoredAny.visit_map(map).map(|_| ())
}

/// Accepts every scalar a visitor does not want, yielding `$value`.
macro_rules! accept_scalars {
    ($value:expr) => {
        fn visit_bool<E: de::Error>(self, _: bool) -> std::result::Result<Self::Value, E> {
            Ok($value)
        }
        fn visit_i64<E: de::Error>(self, _: i64) -> std::result::Result<Self::Value, E> {
            Ok($value)
        }
        fn visit_u64<E: de::Error>(self, _: u64) -> std::result::Result<Self::Value, E> {
            Ok($value)
        }
        fn visit_f64<E: de::Error>(self, _: f64) -> std::result::Result<Self::Value, E> {
            Ok($value)
        }
        fn visit_str<E: de::Error>(self, _: &str) -> std::result::Result<Self::Value, E> {
            Ok($value)
        }
        fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
            Ok($value)
        }
    };
}

/// One element of the `data` array: a model when it is an object with a non-empty string id.
struct ModelEntry(Option<ModelInfo>);

impl<'de> Deserialize<'de> for ModelEntry {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        deserializer
            .deserialize_any(ModelEntryVisitor)
            .map(ModelEntry)
    }
}

struct ModelEntryVisitor;

impl<'de> Visitor<'de> for ModelEntryVisitor {
    type Value = Option<ModelInfo>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a model entry")
    }

    accept_scalars!(None);

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> std::result::Result<Self::Value, A::Error> {
        skip_seq(seq).map(|()| None)
    }

    fn visit_map<A: MapAccess<'de>>(
        self,
        mut map: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        let mut kept = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if MODEL_FIELDS.contains(&key.as_str()) {
                let value: Value = map.next_value()?;
                kept.insert(key, value);
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(parse_model(&Value::Object(kept)))
    }
}

/// The value of `data`: its usable models when it is an array, `None` otherwise.
struct DataField(Option<Vec<ModelInfo>>);

impl<'de> Deserialize<'de> for DataField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        deserializer.deserialize_any(DataVisitor).map(DataField)
    }
}

struct DataVisitor;

impl<'de> Visitor<'de> for DataVisitor {
    type Value = Option<Vec<ModelInfo>>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a data array")
    }

    accept_scalars!(None);

    fn visit_seq<A: SeqAccess<'de>>(
        self,
        mut seq: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        let mut models = Vec::with_capacity(seq.size_hint().unwrap_or(0));
        while let Some(ModelEntry(entry)) = seq.next_element()? {
            // ":batch" rows duplicate a model for the Batch API, which this tool never calls.
            if let Some(model) = entry.filter(|model| !model.id.ends_with(BATCH_SUFFIX)) {
                models.push(model);
            }
        }
        Ok(Some(models))
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> std::result::Result<Self::Value, A::Error> {
        skip_map(map).map(|()| None)
    }
}

/// A catalog document: the models of its `data` array, or `None` when it has none.
struct CatalogDocument(Option<Vec<ModelInfo>>);

impl<'de> Deserialize<'de> for CatalogDocument {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        deserializer
            .deserialize_any(DocumentVisitor)
            .map(CatalogDocument)
    }
}

struct DocumentVisitor;

impl<'de> Visitor<'de> for DocumentVisitor {
    type Value = Option<Vec<ModelInfo>>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a model catalog")
    }

    accept_scalars!(None);

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> std::result::Result<Self::Value, A::Error> {
        skip_seq(seq).map(|()| None)
    }

    fn visit_map<A: MapAccess<'de>>(
        self,
        mut map: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        let mut data = None;
        while let Some(key) = map.next_key::<String>()? {
            if key == "data" {
                data = map.next_value::<DataField>()?.0;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(data)
    }
}

/// `catalog.json`: the fetch time as written and the cached body, when each is present.
#[derive(Default)]
struct CacheDocument {
    fetched_at: Option<Value>,
    body: Option<Option<Vec<ModelInfo>>>,
}

impl<'de> Deserialize<'de> for CacheDocument {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        deserializer.deserialize_any(CacheVisitor)
    }
}

struct CacheVisitor;

impl<'de> Visitor<'de> for CacheVisitor {
    type Value = CacheDocument;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a cached model catalog")
    }

    accept_scalars!(CacheDocument::default());

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> std::result::Result<Self::Value, A::Error> {
        skip_seq(seq).map(|()| CacheDocument::default())
    }

    fn visit_map<A: MapAccess<'de>>(
        self,
        mut map: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        let mut cache = CacheDocument::default();
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "fetched_at" => cache.fetched_at = Some(map.next_value()?),
                "body" => cache.body = Some(map.next_value::<CatalogDocument>()?.0),
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(cache)
    }
}

fn parse_pricing(object: &Value) -> Pricing {
    Pricing {
        prompt: string_member(object, "prompt"),
        completion: string_member(object, "completion"),
        input_cache_read: string_member(object, "input_cache_read"),
        input_cache_write: string_member(object, "input_cache_write"),
        internal_reasoning: string_member(object, "internal_reasoning"),
        request: string_member(object, "request"),
        has_overrides: object
            .get("overrides")
            .and_then(Value::as_array)
            .is_some_and(|overrides| !overrides.is_empty()),
    }
}

fn apply_reasoning(reasoning: &Value, model: &mut ModelInfo) {
    model.has_reasoning = true;
    model.reasoning_mandatory = reasoning.get("mandatory").and_then(Value::as_bool) == Some(true);
    match reasoning.get("supported_efforts") {
        Some(Value::Null) => model.effort_support = EffortSupport::Any,
        Some(efforts @ Value::Array(_)) => {
            model.effort_support = EffortSupport::Listed;
            model.supported_efforts = string_array(Some(efforts));
        }
        _ => {}
    }
    model.default_effort = string_member(reasoning, "default_effort");
}

fn parse_model(entry: &Value) -> Option<ModelInfo> {
    let id = string_member(entry, "id").filter(|id| !id.is_empty())?;
    let mut model = ModelInfo {
        id,
        name: string_member(entry, "name").unwrap_or_default(),
        open_weights: match entry.get("hugging_face_id") {
            Some(Value::String(id)) => Some(!id.is_empty()),
            Some(Value::Null) => Some(false),
            _ => None,
        },
        canonical_slug: string_member(entry, "canonical_slug").unwrap_or_default(),
        created: integer_member(entry, "created").unwrap_or(0),
        context_length: integer_member(entry, "context_length").unwrap_or(0),
        max_completion_tokens: entry
            .get("top_provider")
            .and_then(|top| integer_member(top, "max_completion_tokens")),
        alias_target: entry
            .get("alias_target")
            .and_then(|target| string_member(target, "slug")),
        supported_parameters: string_array(entry.get("supported_parameters")),
        expiration_date: string_member(entry, "expiration_date"),
        pricing: entry.get("pricing").map(parse_pricing).unwrap_or_default(),
        ..ModelInfo::default()
    };
    if let Some(reasoning @ Value::Object(_)) = entry.get("reasoning") {
        apply_reasoning(reasoning, &mut model);
    }
    Some(model)
}

fn finish_catalog(data: Option<Vec<ModelInfo>>) -> Result<Vec<ModelInfo>> {
    let Some(models) = data else {
        return fail(Exit::Api, "the model catalog response has no data array");
    };
    // An empty list would replace a good cache and make every model lookup fail.
    if models.is_empty() {
        return fail(Exit::Api, "the model catalog has no usable models");
    }
    Ok(models)
}

fn uptime(object: &Value, key: &str) -> Option<f64> {
    object
        .get(key)?
        .as_f64()
        .filter(|value| (0.0..=100.0).contains(value))
}

fn percentiles(object: &Value, key: &str) -> Percentiles {
    let number = |field: &str| object.get(key)?.get(field)?.as_f64().filter(|v| *v >= 0.0);
    Percentiles {
        p50: number("p50"),
        p75: number("p75"),
        p90: number("p90"),
        p99: number("p99"),
    }
}

fn parse_endpoint(entry: &Value) -> Option<Endpoint> {
    let tag = string_member(entry, "tag")?;
    let pricing = entry.get("pricing");
    Some(Endpoint {
        tag,
        provider_name: string_member(entry, "provider_name").unwrap_or_default(),
        prompt_price: pricing.and_then(|prices| string_member(prices, "prompt")),
        completion_price: pricing.and_then(|prices| string_member(prices, "completion")),
        context_length: integer_member(entry, "context_length").unwrap_or(0),
        max_completion_tokens: integer_member(entry, "max_completion_tokens"),
        quantization: string_member(entry, "quantization").unwrap_or_else(|| "unknown".to_owned()),
        service_tier: string_member(entry, "service_tier"),
        safety_retention: false,
        status: integer_member(entry, "status").and_then(|value| i32::try_from(value).ok()),
        uptime_last_5m: uptime(entry, "uptime_last_5m"),
        uptime_last_30m: uptime(entry, "uptime_last_30m"),
        uptime_last_1d: uptime(entry, "uptime_last_1d"),
        latency_last_30m: percentiles(entry, "latency_last_30m"),
        throughput_last_30m: percentiles(entry, "throughput_last_30m"),
        zdr: None,
    })
}

// ---------------------------------------------------------------------------------------------
// Search and resolution.
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Letter,
    Digit,
    Other,
}

fn class_at(text: &[u8], index: usize, previous: CharClass) -> CharClass {
    let lower = text.get(index).map_or(b' ', u8::to_ascii_lowercase);
    if lower.is_ascii_lowercase() {
        return CharClass::Letter;
    }
    if lower.is_ascii_digit() {
        return CharClass::Digit;
    }
    // A dot between digits stays inside the number, so "5.6" is one version token and a
    // query for "6" cannot match it.
    let next_is_digit = text.get(index + 1).is_some_and(u8::is_ascii_digit);
    if lower == b'.' && previous == CharClass::Digit && next_is_digit {
        return CharClass::Digit;
    }
    CharClass::Other
}

/// Lowercase runs of letters and of numbers; a letter/digit boundary starts a new token, so
/// "gpt6" gives "gpt" and "6".
fn tokenize(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut current_class = CharClass::Other;
    for (index, byte) in bytes.iter().enumerate() {
        let kind = class_at(bytes, index, current_class);
        if kind != current_class && !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
        }
        if kind != CharClass::Other {
            current.push(char::from(byte.to_ascii_lowercase()));
        }
        current_class = kind;
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// A number in the query also matches a longer version it begins: "6" matches "6.1".
fn token_matches(wanted: &str, candidate: &str) -> bool {
    if candidate == wanted {
        return true;
    }
    wanted.starts_with(|symbol: char| symbol.is_ascii_digit())
        && candidate
            .strip_prefix(wanted)
            .is_some_and(|rest| rest.starts_with('.'))
}

fn matches_all(wanted: &[String], model: &ModelInfo) -> bool {
    let mut tokens = tokenize(&model.id);
    tokens.extend(tokenize(&model.name));
    wanted.iter().all(|token| {
        tokens
            .iter()
            .any(|candidate| token_matches(token, candidate))
    })
}

fn find_by_id<'a>(catalog: &'a [ModelInfo], model_id: &str) -> Option<&'a ModelInfo> {
    catalog.iter().find(|model| model.id == model_id)
}

/// A "~...-latest" row either duplicates its target or, when the target left the catalog,
/// names a model no command can resolve; search lists neither.
fn hidden_latest(model: &ModelInfo) -> bool {
    model.id.starts_with(LATEST_PREFIX) && model.alias_target.is_some()
}

fn concrete_resolution(model: &ModelInfo, catalog: &[ModelInfo]) -> Resolution {
    let target = match &model.alias_target {
        Some(target) => find_by_id(catalog, target),
        None => Some(model),
    };
    target.map_or(Resolution::None, |found| {
        Resolution::Found(Box::new(found.clone()))
    })
}

// ---------------------------------------------------------------------------------------------
// Display.
// ---------------------------------------------------------------------------------------------

fn with_commas(value: i64) -> String {
    let digits = value.to_string();
    let sign = usize::from(digits.starts_with('-'));
    let mut grouped = String::with_capacity(digits.len() + digits.len() / DIGITS_PER_GROUP);
    for (index, digit) in digits.chars().enumerate() {
        if index > sign && (digits.len() - index).is_multiple_of(DIGITS_PER_GROUP) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

fn optional_count(count: Option<i64>) -> String {
    count.map_or_else(|| NOT_AVAILABLE.to_owned(), with_commas)
}

fn all_digits(text: &str) -> bool {
    text.bytes().all(|byte| byte.is_ascii_digit())
}

fn increment_digits(digits: &mut Vec<u8>) {
    for digit in digits.iter_mut().rev() {
        if *digit != b'9' {
            *digit += 1;
            return;
        }
        *digit = b'0';
    }
    digits.insert(0, b'1');
}

/// Multiplies a published decimal string by 10^shift with string arithmetic, so a price such
/// as "0.0000001875" prints exactly; rounds half up to `MAX_PRICE_DECIMALS`.
fn scale_decimal(text: &str, shift: usize) -> Option<String> {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    if (whole.is_empty() && fraction.is_empty()) || !all_digits(whole) || !all_digits(fraction) {
        return None;
    }
    let mut digits: Vec<u8> = whole.bytes().chain(fraction.bytes()).collect();
    let mut decimals = fraction.len();
    if decimals >= shift {
        decimals -= shift;
    } else {
        digits.resize(digits.len() + (shift - decimals), b'0');
        decimals = 0;
    }
    if decimals > MAX_PRICE_DECIMALS {
        let keep = digits.len() - (decimals - MAX_PRICE_DECIMALS);
        let round_up = digits.get(keep).is_some_and(|digit| *digit >= b'5');
        digits.truncate(keep);
        decimals = MAX_PRICE_DECIMALS;
        if round_up {
            increment_digits(&mut digits);
        }
    }
    if digits.len() <= decimals {
        let padding = decimals + 1 - digits.len();
        digits.splice(0..0, std::iter::repeat_n(b'0', padding));
    }
    let (integer, fractional) = digits.split_at(digits.len() - decimals);
    let integer = String::from_utf8_lossy(integer);
    let integer = match integer.trim_start_matches('0') {
        "" => "0",
        significant => significant,
    };
    let mut fractional = String::from_utf8_lossy(fractional).into_owned();
    while fractional.len() > MIN_PRICE_DECIMALS && fractional.ends_with('0') {
        fractional.pop();
    }
    while fractional.len() < MIN_PRICE_DECIMALS {
        fractional.push('0');
    }
    Some(format!("{integer}.{fractional}"))
}

fn has_nonzero_digit(text: &str) -> bool {
    text.bytes().any(|byte| (b'1'..=b'9').contains(&byte))
}

fn price_text(price: Option<&str>, shift: usize, unit: &str) -> String {
    let Some(price) = price else {
        return NOT_AVAILABLE.to_owned();
    };
    if price.starts_with('-') {
        return VARIABLE_PRICE.to_owned();
    }
    let Some(amount) = scale_decimal(price, shift) else {
        return NOT_AVAILABLE.to_owned();
    };
    if !has_nonzero_digit(&amount) && has_nonzero_digit(price) {
        return format!("<$0.{}1{unit}", "0".repeat(MAX_PRICE_DECIMALS - 1));
    }
    format!("${amount}{unit}")
}

fn per_million(price: Option<&String>) -> String {
    price_text(price.map(String::as_str), PER_MILLION_SHIFT, "/M")
}

fn per_request(price: Option<&String>) -> String {
    price_text(price.map(String::as_str), PER_REQUEST_SHIFT, " per request")
}

/// Cells are padded by their byte length before control characters are neutralized, so a
/// column lines up the same whatever the cell held.
fn render_row<const COLUMNS: usize>(row: &[String; COLUMNS], widths: &[usize; COLUMNS]) -> String {
    let mut line = String::new();
    for (cell, width) in row.iter().zip(widths) {
        let end = line.len() + cell.len().max(width + COLUMN_GAP);
        line.push_str(&display_metadata(cell));
        let padding = end.saturating_sub(line.len());
        line.extend(std::iter::repeat_n(' ', padding));
    }
    line.truncate(line.trim_end_matches(' ').len());
    line.push('\n');
    line
}

/// Left-aligned columns sized to their widest cell; the first row is the header.
pub(crate) fn render_table<const COLUMNS: usize>(rows: &[[String; COLUMNS]]) -> String {
    let mut widths = [0_usize; COLUMNS];
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.len());
        }
    }
    rows.iter().map(|row| render_row(row, &widths)).collect()
}

fn header<const COLUMNS: usize>(names: [&str; COLUMNS]) -> [String; COLUMNS] {
    names.map(str::to_owned)
}

fn candidate_row(model: &ModelInfo) -> [String; 6] {
    [
        model.id.clone(),
        model.name.clone(),
        with_commas(model.context_length),
        optional_count(model.max_completion_tokens),
        per_million(model.pricing.prompt.as_ref()),
        per_million(model.pricing.completion.as_ref()),
    ]
}

fn endpoint_notes(endpoint: &Endpoint) -> String {
    let mut notes = endpoint.service_tier.clone().unwrap_or_default();
    if endpoint.safety_retention {
        notes += if notes.is_empty() {
            "Safety Retention"
        } else {
            "; Safety Retention"
        };
    }
    if let Some(status) = endpoint.status.filter(|status| *status != 0) {
        let separator = if notes.is_empty() { "" } else { "; " };
        notes += &format!("{separator}status {status}");
    }
    notes
}

fn endpoint_row(endpoint: &Endpoint) -> [String; 8] {
    [
        endpoint.tag.clone(),
        endpoint.provider_name.clone(),
        per_million(endpoint.prompt_price.as_ref()),
        per_million(endpoint.completion_price.as_ref()),
        with_commas(endpoint.context_length),
        optional_count(endpoint.max_completion_tokens),
        endpoint.quantization.clone(),
        endpoint_notes(endpoint),
    ]
}

fn describe_reasoning(model: &ModelInfo) -> String {
    if !model.has_reasoning {
        return "not supported".to_owned();
    }
    let mut text = if model.reasoning_mandatory {
        "mandatory"
    } else {
        "optional"
    }
    .to_owned();
    match model.effort_support {
        EffortSupport::None => text += "; effort not selectable",
        EffortSupport::Any => text += "; any effort",
        EffortSupport::Listed => {
            text += &format!("; efforts {}", model.supported_efforts.join(", "));
        }
    }
    if let Some(effort) = &model.default_effort {
        text += &format!("; default {effort}");
    }
    text
}

fn render_fields(fields: &[(&str, String)]) -> String {
    fields
        .iter()
        .map(|(label, value)| {
            format!(
                "{:<LABEL_WIDTH$}{}\n",
                format!("{label}:"),
                display_metadata(value)
            )
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// State files.
// ---------------------------------------------------------------------------------------------

struct CachedCatalog {
    catalog: Catalog,
    /// Seconds since the epoch.
    fetched: i64,
}

fn decode_catalog_cache(text: &[u8]) -> Option<CachedCatalog> {
    let cache: CacheDocument = parse_json_as(text)?;
    let fetched_at = cache.fetched_at?.as_str()?.to_owned();
    let fetched = parse_iso_utc(&fetched_at)?;
    let models = finish_catalog(cache.body?).ok()?;
    Some(CachedCatalog {
        catalog: Catalog {
            models,
            fetched_at,
            stale: false,
        },
        fetched,
    })
}

/// A missing or undecodable cache is fetched again; a cache that cannot be read (permissions,
/// privacy, I/O) is reported, because refetching would hide the problem.
fn read_catalog_cache(file: &Path) -> Result<Option<CachedCatalog>> {
    if !file_present(file)? {
        return Ok(None);
    }
    Ok(decode_catalog_cache(&read_private_file(file)?))
}

/// Compared in whole seconds, so a large TTL or a distant timestamp cannot overflow.
fn is_fresh(fetched: i64, ttl: Duration) -> bool {
    u64::try_from(unix_now().saturating_sub(fetched)).is_ok_and(|age| age < ttl.as_secs())
}

fn stale_or(cached: Option<CachedCatalog>, error: Error) -> Result<Catalog> {
    match cached {
        Some(cached) if error.code != Exit::Interrupted => Ok(Catalog {
            stale: true,
            ..cached.catalog
        }),
        _ => Err(error),
    }
}

fn store_catalog(state_dir: &Path, body: &str, models: Vec<ModelInfo>) -> Result<Catalog> {
    ensure_private_dir(state_dir)?;
    let fetched_at = utc_now_iso();
    // The body was validated by parse_catalog, so it is embedded verbatim rather than
    // re-serialized.
    let document = format!("{{\"fetched_at\": \"{fetched_at}\", \"body\": {body}}}\n");
    atomic_write(&state_dir.join(CATALOG_FILE_NAME), document.as_bytes())?;
    Ok(Catalog {
        models,
        fetched_at,
        stale: false,
    })
}

fn decode_aliases(text: &[u8]) -> Option<BTreeMap<String, AliasEntry>> {
    let document = parse_json(text)?;
    document
        .get("aliases")?
        .as_object()?
        .iter()
        .map(|(alias, entry)| {
            let model_id = string_member(entry, "model_id")?;
            let saved = string_member(entry, "saved").unwrap_or_default();
            Some((alias.clone(), AliasEntry { model_id, saved }))
        })
        .collect()
}

fn encode_aliases(aliases: &BTreeMap<String, AliasEntry>) -> String {
    let entries: Map<String, Value> = aliases
        .iter()
        .map(|(alias, entry)| {
            (
                alias.clone(),
                json!({"model_id": entry.model_id, "saved": entry.saved}),
            )
        })
        .collect();
    let document = json!({ "aliases": entries });
    let mut text = serde_json::to_string_pretty(&document).unwrap_or_default();
    text.push('\n');
    text
}

/// Every change to models.json is a read, an edit and an atomic write under this lock.
fn lock_aliases(state_dir: &Path) -> Result<FileLock> {
    lock_state_file(state_dir, ALIASES_LOCK_NAME, true)
}

fn write_aliases(state_dir: &Path, aliases: &BTreeMap<String, AliasEntry>) -> Result<()> {
    atomic_write(
        &state_dir.join(ALIASES_FILE_NAME),
        encode_aliases(aliases).as_bytes(),
    )
}

// ---------------------------------------------------------------------------------------------
// Public functions.
// ---------------------------------------------------------------------------------------------

pub fn parse_catalog(json_text: &str) -> Result<Vec<ModelInfo>> {
    match parse_json_as::<CatalogDocument>(json_text.as_bytes()) {
        Some(CatalogDocument(data)) => finish_catalog(data),
        None => fail(Exit::Api, "the model catalog response is not valid JSON"),
    }
}

pub fn parse_endpoints(json_text: &str) -> Result<Vec<Endpoint>> {
    read_endpoints(json_text.as_bytes(), None)
}

/// Health decisions require every routing tag. An unreadable row could hide another route
/// matched by the same provider prefix. `show` can still display the rows it understands.
pub(crate) fn read_endpoints(bytes: &[u8], model_id: Option<&str>) -> Result<Vec<Endpoint>> {
    let document = parse_json(bytes);
    let entries = document
        .as_ref()
        .and_then(|document| document.get("data"))
        .and_then(|data| data.get("endpoints"))
        .and_then(Value::as_array);
    let Some(entries) = entries else {
        return fail(
            Exit::Api,
            "the model endpoints response has no data.endpoints array",
        );
    };
    if let Some(model_id) = model_id {
        if document
            .as_ref()
            .and_then(|d| d["data"]["id"].as_str())
            .is_some_and(|id| id != model_id)
        {
            return fail(
                Exit::Api,
                "the endpoints response describes a different model",
            );
        }
        return entries
            .iter()
            .map(|entry| {
                parse_endpoint(entry)
                    .filter(|e| {
                        check_provider_tag(&e.tag).is_ok()
                            && e.tag.split('/').all(|segment| !segment.is_empty())
                            && e.tag.chars().all(|c| !c.is_whitespace() && !c.is_control())
                    })
                    .ok_or_else(|| {
                        Error::new(
                            Exit::Api,
                            "invalid provider tag in the model endpoints response",
                        )
                    })
            })
            .collect();
    }
    Ok(entries.iter().filter_map(parse_endpoint).collect())
}

/// Marks each endpoint's Safety Retention from the GET /endpoints/zdr body, then keeps the
/// endpoints that are ZDR compatible (`compatible`) or the ones that are not.
pub fn filter_endpoints_by_zdr(
    endpoints: &mut Vec<Endpoint>,
    json_text: &str,
    model_id: &str,
    compatible: bool,
) -> Result<()> {
    mark_endpoints_by_zdr(endpoints, json_text.as_bytes(), model_id)?;
    endpoints.retain(|endpoint| endpoint.zdr == Some(compatible));
    Ok(())
}

pub(crate) fn mark_endpoints_by_zdr(
    endpoints: &mut [Endpoint],
    bytes: &[u8],
    model_id: &str,
) -> Result<()> {
    let document = parse_json(bytes);
    let Some(entries) = document
        .as_ref()
        .and_then(|document| document.get("data"))
        .and_then(Value::as_array)
    else {
        return fail(Exit::Api, "the ZDR endpoints response has no data array");
    };
    let mut safety_retention_by_tag = BTreeMap::new();
    for entry in entries {
        let Some(id) = string_member(entry, "model_id").filter(|id| !id.is_empty()) else {
            return fail(Exit::Api, "missing model ID in the ZDR endpoints response");
        };
        if id != model_id {
            continue;
        }
        let tag = string_member(entry, "tag").filter(|tag| !tag.is_empty());
        let safety = entry.get("safety_retention").and_then(Value::as_bool);
        let (Some(tag), Some(safety)) = (tag, safety) else {
            return fail(
                Exit::Api,
                "invalid tag or safety retention in the ZDR endpoints response",
            );
        };
        *safety_retention_by_tag.entry(tag).or_insert(false) |= safety;
    }
    for endpoint in endpoints.iter_mut() {
        endpoint.zdr = Some(safety_retention_by_tag.contains_key(&endpoint.tag));
        endpoint.safety_retention = safety_retention_by_tag
            .get(&endpoint.tag)
            .copied()
            .unwrap_or(false);
    }
    Ok(())
}

pub fn normalize_alias(name: &str) -> String {
    let mut alias = String::new();
    let mut separator_pending = false;
    for byte in name.bytes() {
        let lower = byte.to_ascii_lowercase();
        if !lower.is_ascii_lowercase() && !lower.is_ascii_digit() && lower != b'.' {
            separator_pending = true;
            continue;
        }
        if separator_pending && !alias.is_empty() {
            alias.push('-');
        }
        separator_pending = false;
        alias.push(char::from(lower));
    }
    alias
}

/// A provider tag as `-m MODEL:TAG` and `pin` accept it: non-empty, with no colon, space or
/// control character (`Exit::Usage`).
pub fn check_provider_tag(tag: &str) -> Result<()> {
    if tag.is_empty() {
        return fail(
            Exit::Usage,
            "a provider tag cannot be empty; copy one from the TAG column of \
             `openrouter-cli show MODEL`",
        );
    }
    let malformed = tag
        .bytes()
        .any(|byte| byte == b':' || byte == b' ' || byte < b' ' || byte == ASCII_DELETE);
    if malformed {
        return fail(
            Exit::Usage,
            format!(
                "\"{}\" is not a provider tag: tags contain no colon, space or control \
                 character; copy one from `openrouter-cli show MODEL`",
                display_metadata(tag)
            ),
        );
    }
    Ok(())
}

/// Splits a `-m` value at its last colon unless the whole value is an exact catalog id (so
/// "author/model:free" stays whole). An OpenRouter variant word after the colon is refused
/// (`Exit::Model`) rather than read as a tag; empty parts and malformed tags are `Exit::Usage`.
pub fn split_model_choice(value: &str, catalog: &[ModelInfo]) -> Result<ModelChoice> {
    let whole = || ModelChoice {
        model: value.to_owned(),
        provider: None,
    };
    if find_by_id(catalog, value).is_some() {
        return Ok(whole());
    }
    let Some((model, tag)) = value.rsplit_once(':') else {
        return Ok(whole());
    };
    if model.is_empty() || tag.is_empty() {
        return fail(
            Exit::Usage,
            "-m MODEL:TAG needs a model before the colon and a provider tag after it",
        );
    }
    if VARIANT_WORDS.contains(&tag) {
        return fail(
            Exit::Model,
            format!(
                "\"{}\" is not a model id in the catalog; OpenRouter variants such as :{} are \
                 not supported, and :free works only where `openrouter-cli find` lists a :free id",
                display_metadata(value),
                display_metadata(tag)
            ),
        );
    }
    // Only an exact id may keep a colon, so a malformed value never reaches the word search.
    if model.contains(':') && find_by_id(catalog, model).is_none() {
        return fail(
            Exit::Model,
            format!(
                "\"{}\" is not a model id in the catalog; only an exact id such as \
                 AUTHOR/MODEL:free may contain a colon before :TAG",
                display_metadata(model)
            ),
        );
    }
    check_provider_tag(tag)?;
    Ok(ModelChoice {
        model: model.to_owned(),
        provider: Some(tag.to_owned()),
    })
}

/// Models whose id and name tokens contain every query token, newest first.
pub fn search(query: &str, catalog: &[ModelInfo]) -> Vec<ModelInfo> {
    let wanted = tokenize(query);
    if wanted.is_empty() {
        return Vec::new();
    }
    let mut results: Vec<ModelInfo> = catalog
        .iter()
        .filter(|model| !hidden_latest(model) && matches_all(&wanted, model))
        .cloned()
        .collect();
    results.sort_by_key(|model| std::cmp::Reverse(model.created));
    results
}

pub fn resolve(
    name: &str,
    catalog: &[ModelInfo],
    aliases: &BTreeMap<String, AliasEntry>,
) -> Resolution {
    if let Some(exact) = find_by_id(catalog, name) {
        return concrete_resolution(exact, catalog);
    }
    let alias = normalize_alias(name);
    for key in [alias.as_str(), name] {
        // An alias whose model left the catalog falls through to the other lookups.
        let saved = aliases
            .get(key)
            .and_then(|entry| find_by_id(catalog, &entry.model_id));
        if let Some(saved) = saved {
            return concrete_resolution(saved, catalog);
        }
    }
    let mut matches = search(name, catalog);
    match matches.len() {
        0 => Resolution::None,
        1 => concrete_resolution(&matches.remove(0), catalog),
        _ => Resolution::Ambiguous(matches),
    }
}

pub fn format_candidates(models: &[ModelInfo]) -> String {
    let mut rows = vec![header([
        "ID",
        "NAME",
        "CONTEXT",
        "MAX OUTPUT",
        "INPUT",
        "OUTPUT",
    ])];
    rows.extend(models.iter().map(candidate_row));
    render_table(&rows)
}

pub fn format_endpoints(endpoints: &[Endpoint]) -> String {
    let mut rows = vec![header([
        "TAG",
        "PROVIDER",
        "INPUT",
        "OUTPUT",
        "CONTEXT",
        "MAX OUTPUT",
        "QUANTIZATION",
        "NOTES",
    ])];
    rows.extend(endpoints.iter().map(endpoint_row));
    render_table(&rows)
        + "Pass a tag (or its provider prefix, e.g. google-vertex) to `pin MODEL TAG` to save \
           it, to -m MODEL:TAG for one question, or to --provider.\n"
}

/// The output budget a request sends: requested, lowered to the model's listed maximum.
#[must_use]
pub fn capped_output_tokens(model: &ModelInfo, requested: i64) -> i64 {
    requested.min(model.max_completion_tokens.unwrap_or(requested))
}

/// `default_output_tokens` is the configured budget used when --max-output-tokens is not
/// given; `saved_provider` holds the tags `pin` saved for this model (none when empty).
pub fn format_model(
    model: &ModelInfo,
    catalog_fetched_at: &str,
    default_output_tokens: i64,
    saved_provider: &[String],
) -> String {
    let mut fields: Vec<(&str, String)> = vec![
        ("ID", model.id.clone()),
        ("Name", model.name.clone()),
        (
            "Canonical slug",
            if model.canonical_slug.is_empty() {
                NOT_AVAILABLE.to_owned()
            } else {
                model.canonical_slug.clone()
            },
        ),
    ];
    if let Some(target) = &model.alias_target {
        fields.push(("Alias for", target.clone()));
    }
    fields.push((
        "Context",
        format!("{} tokens", with_commas(model.context_length)),
    ));
    fields.push(("Max output", optional_count(model.max_completion_tokens)));
    fields.push((
        "Output budget",
        format!(
            "{} tokens per answer by default, reasoning included",
            with_commas(capped_output_tokens(model, default_output_tokens))
        ),
    ));
    let saved_tags = if saved_provider.is_empty() {
        "none".to_owned()
    } else {
        saved_provider.join(", ")
    };
    fields.push(("Saved provider", saved_tags));
    fields.push(("Reasoning", describe_reasoning(model)));
    let pricing = &model.pricing;
    fields.push(("Input", per_million(pricing.prompt.as_ref())));
    fields.push((
        "Cached input",
        per_million(pricing.input_cache_read.as_ref()),
    ));
    fields.push((
        "Cache write",
        per_million(pricing.input_cache_write.as_ref()),
    ));
    fields.push(("Output", per_million(pricing.completion.as_ref())));
    fields.push((
        "Internal reasoning",
        per_million(pricing.internal_reasoning.as_ref()),
    ));
    fields.push(("Request", per_request(pricing.request.as_ref())));
    if let Some(expires) = &model.expiration_date {
        fields.push(("Expires", expires.clone()));
    }
    let mut text = render_fields(&fields);
    if pricing.has_overrides {
        text += "Some requests, such as very long prompts, are billed at different catalog \
                 rates than these.\n";
    }
    text += &format!(
        "Prices are OpenRouter catalog rates fetched {catalog_fetched_at}; the serving \
         provider's rate can differ.\n"
    );
    text
}

/// The catalog from `state_dir/catalog.json` while it is younger than `ttl`, otherwise from
/// `fetch(CATALOG_PATH)`, which replaces the cache. When a fetch or its parse fails, a cached
/// copy is returned marked stale, except on `force_refresh` or an interrupt.
pub fn load_catalog(
    state_dir: &Path,
    ttl: Duration,
    fetch: &FetchText<'_>,
    force_refresh: bool,
) -> Result<Catalog> {
    let cached = read_catalog_cache(&state_dir.join(CATALOG_FILE_NAME))?;
    if let Some(cached) = &cached
        && !force_refresh
        && is_fresh(cached.fetched, ttl)
    {
        return Ok(cached.catalog.clone());
    }
    let fetched =
        fetch(CATALOG_PATH).and_then(|text| parse_catalog(&text).map(|models| (text, models)));
    match fetched {
        // The cache wraps the body in an object, where a byte order mark would be invalid.
        Ok((text, models)) => store_catalog(
            state_dir,
            text.strip_prefix('\u{feff}').unwrap_or(&text),
            models,
        ),
        Err(error) if force_refresh => Err(error),
        Err(error) => stale_or(cached, error),
    }
}

pub fn load_aliases(state_dir: &Path) -> Result<BTreeMap<String, AliasEntry>> {
    let file = state_dir.join(ALIASES_FILE_NAME);
    if !file_present(&file)? {
        return Ok(BTreeMap::new());
    }
    let text = read_private_file(&file)?;
    decode_aliases(&text).ok_or_else(|| {
        Error::new(
            Exit::Config,
            format!(
                "model alias registry {} is corrupt; fix or remove the bad entry",
                file.display()
            ),
        )
    })
}

/// A model has one alias at a time: saving removes every other alias of `model_id` and returns
/// their names, so the caller can say what was replaced.
pub fn save_alias(state_dir: &Path, alias: &str, model_id: &str) -> Result<Vec<String>> {
    let _lock = lock_aliases(state_dir)?;
    let mut aliases = load_aliases(state_dir)?;
    let replaced: Vec<String> = aliases
        .iter()
        .filter(|(name, entry)| entry.model_id == model_id && name.as_str() != alias)
        .map(|(name, _)| name.clone())
        .collect();
    let removed: BTreeSet<&String> = replaced.iter().collect();
    aliases.retain(|name, _| !removed.contains(name));
    aliases.insert(
        alias.to_owned(),
        AliasEntry {
            model_id: model_id.to_owned(),
            saved: utc_now_iso(),
        },
    );
    write_aliases(state_dir, &aliases)?;
    Ok(replaced)
}

/// Removes one alias and returns what it pointed to, or nothing when no alias has that name.
pub fn remove_alias(state_dir: &Path, alias: &str) -> Result<Option<AliasEntry>> {
    let _lock = lock_aliases(state_dir)?;
    let mut aliases = load_aliases(state_dir)?;
    let Some(removed) = aliases.remove(alias) else {
        return Ok(None);
    };
    write_aliases(state_dir, &aliases)?;
    Ok(Some(removed))
}

#[cfg(test)]
mod tests;
