//! Loopback stand-in for the OpenRouter API under /api/v1, speaking just enough HTTP/1.1 for
//! the CLI: keep-alive, Content-Length or chunked request bodies, `Expect: 100-continue`, JSON
//! replies with a length and event streams sent chunked.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

/// What POST /api/v1/chat/completions answers with when no route override is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scenario {
    /// "Hello", " world", stop, usage with cost 0.0042, [DONE]
    Success,
    /// as Success, but usage.cost is null
    SuccessNoCost,
    /// HTTP 402 with a JSON error body that echoes a key-shaped string
    HttpError,
    /// HTTP 200, Content-Type application/json, JSON error body
    ErrorIn200,
    /// "Partial", an error chunk, usage with cost 0.0031, then EOF without [DONE]
    MidstreamError,
    /// "Hello", then EOF without a finish reason or [DONE]
    EarlyEof,
    /// finish_reason "length", no text, all 8000 output tokens spent on reasoning
    LengthEmpty,
    /// "Hello", then silence for the hold time
    Slow,
    /// keepalive comments for the hold time, then as Success
    Drip,
    /// "Hello", keepalives until release_gate(), then as Success
    Gated,
    /// Reasoning deltas, then wait for release_gate() before sending the answer.
    ReasoningGated,
    /// LARGE_ANSWER_BYTES of "x" in many chunks, then stop, usage, [DONE]
    Large,
    /// as Success, with the provider named before any answer text
    ProviderFirst,
    /// as Success, then the connection stays open for the hold time
    HoldAfterDone,
}

pub const LARGE_ANSWER_BYTES: usize = 16384;
pub const CREATOR_USER_ID: &str = "user_test_1";
pub const MASKED_KEY_LABEL: &str = "sk-or-v1-0e6...1c96";

const HTTP_OK: u16 = 200;
const HTTP_PAYMENT_REQUIRED: u16 = 402;
const HTTP_NOT_FOUND: u16 = 404;
const HEX_REPEATS: usize = 4;
const KEY_HEX_DIGITS: usize = 64;
const LARGE_CHUNK_BYTES: usize = 512;
const KEYS_FIRST_PAGE_ROWS: i64 = 2;
const KEEP_ALIVE: Duration = Duration::from_secs(1);
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(5);
const KEEPALIVE_INTERVAL: Duration = Duration::from_millis(200);
const CHECK_INTERVAL: Duration = Duration::from_millis(50);
const MAX_HEAD_BYTES: usize = 64 * 1024;
const JSON_TYPE: &str = "application/json";
const EVENT_STREAM_TYPE: &str = "text/event-stream";
const GENERATION_ID: &str = "gen-test-1";
const API_PREFIX: &str = "/api/v1";
const CHAT_PATH: &str = "/chat/completions";
const GENERATION_PATH: &str = "/generation";
const MODELS_PREFIX: &str = "/models/";
const ENDPOINTS_SUFFIX: &str = "/endpoints";

const CATALOG_BODY: &str = r#"{"data":[
{"id":"test/alpha-1","canonical_slug":"test/alpha-1-20261101","name":"Test: Alpha 1",
 "created":1793000000,"description":"Mock reasoning model","context_length":128000,
 "architecture":{"input_modalities":["text"],"output_modalities":["text"],"tokenizer":"Other"},
 "pricing":{"prompt":"0.0000025","completion":"0.00001","input_cache_read":"0.00000025"},
 "top_provider":{"context_length":128000,"max_completion_tokens":8000,"is_moderated":false},
 "per_request_limits":null,
 "supported_parameters":["max_tokens","reasoning","include_reasoning","temperature","top_p"],
 "reasoning":{"mandatory":false,"supported_efforts":["high","medium","low"]},
 "expiration_date":null},
{"id":"test/beta-2","canonical_slug":"test/beta-2","name":"Beta 2","created":1792000000,
 "description":"Mock model","context_length":32000,
 "architecture":{"input_modalities":["text"],"output_modalities":["text"],"tokenizer":"Other"},
 "pricing":{"prompt":"0.000001","completion":"0.000002"},
 "top_provider":{"context_length":32000,"max_completion_tokens":4000,"is_moderated":false},
 "per_request_limits":null,"supported_parameters":["max_tokens","temperature","top_p"],
 "expiration_date":null},
{"id":"test/beta-3","canonical_slug":"test/beta-3","name":"Beta 3","created":1792500000,
 "description":"Mock model","context_length":32000,
 "architecture":{"input_modalities":["text"],"output_modalities":["text"],"tokenizer":"Other"},
 "pricing":{"prompt":"0.000001","completion":"0.000002"},
 "top_provider":{"context_length":32000,"max_completion_tokens":4000,"is_moderated":false},
 "per_request_limits":null,"supported_parameters":["max_tokens","temperature","top_p"],
 "expiration_date":null},
{"id":"anthropic/claude-test","canonical_slug":"anthropic/claude-test-20261001",
 "name":"Anthropic: Claude Test","created":1791000000,
 "description":"Mock model that always reasons",
 "context_length":200000,
 "architecture":{"input_modalities":["text"],"output_modalities":["text"],"tokenizer":"Claude"},
 "pricing":{"prompt":"0.000003","completion":"0.000015","input_cache_read":"0.0000003",
            "input_cache_write":"0.00000375"},
 "top_provider":{"context_length":200000,"max_completion_tokens":16000,"is_moderated":false},
 "per_request_limits":null,
 "supported_parameters":["max_tokens","reasoning","include_reasoning"],
 "reasoning":{"mandatory":true,"supported_efforts":["high","medium","low"]},
 "expiration_date":null}
]}"#;

const GENERATION_BODY: &str = concat!(
    r#"{"data":{"id":"gen-test-1","total_cost":0.0123,"provider_name":"MockProvider","#,
    r#""model":"test/alpha-1","native_tokens_prompt":10,"native_tokens_completion":5,"#,
    r#""finish_reason":"stop","service_tier":"flex"}}"#
);

const GENERATION_MISSING_BODY: &str = r#"{"error":{"code":404,"message":"Generation not found"}}"#;

const PROVIDER_ERROR_BODY: &str = concat!(
    r#"{"error":{"code":502,"message":"Upstream provider failed","#,
    r#""metadata":{"error_type":"provider_error"}}}"#
);

const PROCESSING: &str = ": OPENROUTER PROCESSING\n\n";

const HELLO_CHUNK: &str = concat!(
    r#"data: {"id":"gen-test-1","model":"test/alpha-1","choices":[{"index":0,"#,
    r#""delta":{"role":"assistant","content":"Hello"},"finish_reason":null}]}"#,
    "\n\n"
);

const ROUTED_CHUNK: &str = concat!(
    r#"data: {"id":"gen-test-1","model":"test/alpha-1","choices":[],"#,
    r#""openrouter_metadata":{"endpoints":{"available":["#,
    r#"{"provider":"MockProvider","selected":true}]}}}"#,
    "\n\n"
);

const WORLD_CHUNK: &str = concat!(
    r#"data: {"id":"gen-test-1","model":"test/alpha-1","choices":[{"index":0,"#,
    r#""delta":{"content":" world"},"finish_reason":null}]}"#,
    "\n\n"
);

const PARTIAL_CHUNK: &str = concat!(
    r#"data: {"id":"gen-test-1","model":"test/alpha-1","choices":[{"index":0,"#,
    r#""delta":{"role":"assistant","content":"Partial"},"finish_reason":null}]}"#,
    "\n\n"
);

const STOP_CHUNK: &str = concat!(
    r#"data: {"id":"gen-test-1","model":"test/alpha-1","choices":[{"index":0,"delta":{},"#,
    r#""finish_reason":"stop","native_finish_reason":"stop"}]}"#,
    "\n\n"
);

const USAGE_CHUNK: &str = concat!(
    r#"data: {"id":"gen-test-1","model":"test/alpha-1","choices":[],"usage":{"#,
    r#""prompt_tokens":10,"prompt_tokens_details":{"cached_tokens":0},"completion_tokens":5,"#,
    r#""completion_tokens_details":{"reasoning_tokens":0},"cost":0.0042},"service_tier":"default","#,
    r#""openrouter_metadata":{"endpoints":{"available":["#,
    r#"{"provider":"MockProvider","selected":true}]}}}"#,
    "\n\n"
);

const USAGE_NO_COST_CHUNK: &str = concat!(
    r#"data: {"id":"gen-test-1","model":"test/alpha-1","choices":[],"usage":{"#,
    r#""prompt_tokens":10,"prompt_tokens_details":{"cached_tokens":0},"completion_tokens":5,"#,
    r#""completion_tokens_details":{"reasoning_tokens":0},"cost":null},"#,
    r#""openrouter_metadata":{"endpoints":{"available":["#,
    r#"{"provider":"MockProvider","selected":true}]}}}"#,
    "\n\n"
);

const ERROR_CHUNK: &str = concat!(
    r#"data: {"id":"gen-test-1","model":"test/alpha-1","choices":[{"index":0,"#,
    r#""delta":{"content":""},"finish_reason":"error"}],"#,
    r#""error":{"code":502,"message":"Upstream provider failed","#,
    r#""metadata":{"error_type":"provider_error"}}}"#,
    "\n\n"
);

const USAGE_AFTER_ERROR_CHUNK: &str = concat!(
    r#"data: {"id":"gen-test-1","model":"test/alpha-1","choices":[],"usage":{"#,
    r#""prompt_tokens":10,"completion_tokens":1,"cost":0.0031}}"#,
    "\n\n"
);

const LENGTH_CHUNK: &str = concat!(
    r#"data: {"id":"gen-test-1","model":"test/alpha-1","choices":[{"index":0,"#,
    r#""delta":{"role":"assistant","content":""},"finish_reason":"length","#,
    r#""native_finish_reason":"max_tokens"}]}"#,
    "\n\n"
);

const USAGE_LENGTH_CHUNK: &str = concat!(
    r#"data: {"id":"gen-test-1","model":"test/alpha-1","choices":[],"usage":{"#,
    r#""prompt_tokens":10,"completion_tokens":8000,"#,
    r#""completion_tokens_details":{"reasoning_tokens":8000},"cost":0.0042}}"#,
    "\n\n"
);

const DONE_EVENT: &str = "data: [DONE]\n\n";
const CREDITS_BODY: &str = r#"{"data":{"total_credits":20,"total_usage":7.5}}"#;
const EMPTY_PAGE: &str = r#"{"data":[]}"#;
const NOT_FOUND_BODY: &str = r#"{"error":{"code":404,"message":"Not Found"}}"#;

/// A well-formed but fake OpenRouter key ("sk-or-v1-" and 64 hex digits), assembled at run
/// time so no key-shaped literal sits in the source for secret scanners to flag.
pub fn fake_api_key() -> String {
    format!("sk-or-v1-{}", "0123456789abcdef".repeat(HEX_REPEATS))
}

/// The same shape with every hex digit equal to `digit`, so tests can tell keys apart.
pub fn fake_key(digit: char) -> String {
    format!("sk-or-v1-{}", String::from(digit).repeat(KEY_HEX_DIGITS))
}

/// The key POST /auth/keys hands out by default.
pub fn login_key() -> String {
    fake_key('3')
}

/// The Management key: GET /key answers with is_management_key true when it is the bearer.
pub fn management_key() -> String {
    fake_key('2')
}

/// The `data` object GET /key returns by default: a valid inference key owned by an
/// organization. Tests edit a copy to build other replies.
pub fn key_data() -> Value {
    json!({
        "label": MASKED_KEY_LABEL,
        "usage": 1.5,
        "usage_daily": 0.25,
        "usage_weekly": 0.5,
        "usage_monthly": 1.0,
        "limit": null,
        "limit_remaining": null,
        "limit_reset": null,
        "expires_at": null,
        "is_free_tier": false,
        "is_provisioning_key": false,
        "creator_user_id": CREATOR_USER_ID,
        "organization_id": "org_test_1",
        "workspace_id": "ws_test_1",
        "is_management_key": false
    })
}

/// One row of GET /organization/members.
pub fn member(id: &str, email: &str) -> Value {
    json!({
        "id": id,
        "email": email,
        "first_name": "Pat",
        "last_name": "Lee",
        "role": "org:admin"
    })
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reply {
    pub status: u16,
    /// served as application/json
    pub body: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecordedRequest {
    pub method: String,
    /// after /api/v1, e.g. "/key"
    pub path: String,
    /// Sorted by name; values of one name keep their order in the query.
    pub params: Vec<(String, String)>,
    /// Every request header as sent, names as the client spelled them.
    pub headers: Vec<(String, String)>,
    /// empty when the header was absent
    pub authorization: String,
    pub body: String,
}

impl RecordedRequest {
    /// The first value of the query parameter, or "".
    pub fn param(&self, name: &str) -> String {
        self.params
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
            .unwrap_or_default()
    }
}

pub type Responder = Arc<dyn Fn(&RecordedRequest) -> Reply + Send + Sync>;

struct State {
    scenario: Scenario,
    hold: Duration,
    generation_leading: Vec<u16>,
    generation_otherwise: u16,
    generation_served: usize,
    routes: HashMap<String, Responder>,
    model_scenarios: HashMap<String, Scenario>,
    requests: Vec<RecordedRequest>,
    connections: Vec<TcpStream>,
    workers: Vec<JoinHandle<()>>,
}

struct Shared {
    state: Mutex<State>,
    chat_posts: AtomicI32,
    hold_posts: AtomicI32,
    // Let a provider waiting out a hold or a gate return as soon as it can.
    gate_open: AtomicBool,
    stopping: AtomicBool,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Loopback stand-in for the OpenRouter API under /api/v1. Every request is recorded.
/// Built-in replies: GET models, models/{id}/endpoints, key, generation, keys (two pages),
/// credits, activity (dates relative to today, UTC), organization/members (empty), POST
/// auth/keys, and POST chat/completions per Scenario. `set_route` replaces any of them. Serves
/// until dropped.
pub struct MockServer {
    shared: Arc<Shared>,
    address: SocketAddr,
    listener: Option<JoinHandle<()>>,
}

impl MockServer {
    pub fn new() -> Self {
        let socket = TcpListener::bind("127.0.0.1:0").expect("mock server binds a loopback port");
        let address = socket.local_addr().expect("mock server knows its port");
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                scenario: Scenario::Success,
                hold: Duration::ZERO,
                generation_leading: Vec::new(),
                generation_otherwise: HTTP_OK,
                generation_served: 0,
                routes: HashMap::new(),
                model_scenarios: HashMap::new(),
                requests: Vec::new(),
                connections: Vec::new(),
                workers: Vec::new(),
            }),
            chat_posts: AtomicI32::new(0),
            hold_posts: AtomicI32::new(0),
            gate_open: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
        });
        let accepting = Arc::clone(&shared);
        let listener = thread::spawn(move || accept_loop(&accepting, &socket));
        Self {
            shared,
            address,
            listener: Some(listener),
        }
    }

    pub fn port(&self) -> u16 {
        self.address.port()
    }

    pub fn set_scenario(&self, scenario: Scenario) {
        self.shared.state().scenario = scenario;
    }

    /// The scenario for chat requests naming model_id, overriding set_scenario for them.
    pub fn set_model_scenario(&self, model_id: &str, scenario: Scenario) {
        self.shared
            .state()
            .model_scenarios
            .insert(model_id.to_owned(), scenario);
    }

    /// Streams send only keepalives until this many chat requests have arrived, so a test
    /// proves the requests overlap without timing anything.
    pub fn hold_until_posts(&self, count: i32) {
        self.shared.hold_posts.store(count, Ordering::SeqCst);
    }

    /// How long `Slow` stays silent after its first chunk and how long `Drip` sends keepalives.
    pub fn set_hold(&self, hold: Duration) {
        self.shared.state().hold = hold;
    }

    /// HTTP statuses for successive built-in GET /generation replies; `otherwise` answers
    /// every later call.
    pub fn set_generation_statuses(&self, leading: Vec<u16>, otherwise: u16) {
        let mut state = self.shared.state();
        state.generation_leading = leading;
        state.generation_otherwise = otherwise;
    }

    /// Answers every request to `path` (after /api/v1) with the responder instead.
    pub fn set_route<F>(&self, path: &str, responder: F)
    where
        F: Fn(&RecordedRequest) -> Reply + Send + Sync + 'static,
    {
        self.shared
            .state()
            .routes
            .insert(path.to_owned(), Arc::new(responder));
    }

    /// The same, with a responder already shared (for example one taken from a table).
    pub fn set_route_shared(&self, path: &str, responder: Responder) {
        self.shared
            .state()
            .routes
            .insert(path.to_owned(), responder);
    }

    pub fn release_gate(&self) {
        self.shared.gate_open.store(true, Ordering::SeqCst);
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.shared.state().requests.clone()
    }

    pub fn requests_to(&self, path: &str) -> Vec<RecordedRequest> {
        let state = self.shared.state();
        state
            .requests
            .iter()
            .filter(|request| request.path == path)
            .cloned()
            .collect()
    }

    /// POST /chat/completions
    pub fn post_count(&self) -> usize {
        self.requests_to(CHAT_PATH).len()
    }

    pub fn generation_count(&self) -> usize {
        self.requests_to(GENERATION_PATH).len()
    }

    /// Parsed completion bodies; a body that is not JSON is `Value::Null`.
    pub fn posts(&self) -> Vec<Value> {
        self.requests_to(CHAT_PATH)
            .iter()
            .map(|request| serde_json::from_str(&request.body).unwrap_or(Value::Null))
            .collect()
    }

    /// `Value::Null` before the first POST.
    pub fn last_post(&self) -> Value {
        self.posts().pop().unwrap_or(Value::Null)
    }

    /// Of the last completion POST.
    pub fn last_authorization(&self) -> String {
        self.requests_to(CHAT_PATH)
            .pop()
            .map(|request| request.authorization)
            .unwrap_or_default()
    }

    pub fn last_generation_id(&self) -> String {
        self.requests_to(GENERATION_PATH)
            .pop()
            .map(|request| request.param("id"))
            .unwrap_or_default()
    }
}

impl Default for MockServer {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.shared.stopping.store(true, Ordering::SeqCst);
        let connections = std::mem::take(&mut self.shared.state().connections);
        for connection in connections {
            let _ = connection.shutdown(Shutdown::Both);
        }
        // The accept loop blocks in accept(); one connection wakes it to see `stopping`.
        let _ = TcpStream::connect(self.address);
        if let Some(listener) = self.listener.take() {
            let _ = listener.join();
        }
        let workers = std::mem::take(&mut self.shared.state().workers);
        for worker in workers {
            let _ = worker.join();
        }
    }
}

fn accept_loop(shared: &Arc<Shared>, socket: &TcpListener) {
    for incoming in socket.incoming() {
        if shared.stopping.load(Ordering::SeqCst) {
            return;
        }
        let Ok(stream) = incoming else {
            continue;
        };
        let Ok(handle) = stream.try_clone() else {
            continue;
        };
        let serving = Arc::clone(shared);
        let worker = thread::spawn(move || serve_connection(&serving, stream));
        let mut state = shared.state();
        state.connections.push(handle);
        state.workers.push(worker);
    }
}

fn header_in<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

struct Head {
    method: String,
    target: String,
    version: String,
    headers: Vec<(String, String)>,
}

/// `None` when the client closed the connection or went quiet before a new request.
fn read_head(reader: &mut BufReader<TcpStream>) -> Option<Head> {
    let mut lines = Vec::new();
    let mut total = 0;
    loop {
        let mut line = Vec::new();
        let count = reader.read_until(b'\n', &mut line).ok()?;
        if count == 0 {
            return None;
        }
        total += count;
        if total > MAX_HEAD_BYTES {
            return None;
        }
        let text = String::from_utf8_lossy(&line)
            .trim_end_matches(['\r', '\n'])
            .to_owned();
        if text.is_empty() {
            if lines.is_empty() {
                continue;
            }
            break;
        }
        lines.push(text);
    }
    let mut request_line = lines.first()?.split(' ');
    let method = request_line.next()?.to_owned();
    let target = request_line.next()?.to_owned();
    let version = request_line.next().unwrap_or("HTTP/1.1").to_owned();
    let headers = lines
        .iter()
        .skip(1)
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
        .collect();
    Some(Head {
        method,
        target,
        version,
        headers,
    })
}

fn read_chunked(reader: &mut BufReader<TcpStream>) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let mut size_line = String::new();
        reader.read_line(&mut size_line).ok()?;
        let digits = size_line.trim().split(';').next()?;
        let size = usize::from_str_radix(digits, 16).ok()?;
        if size == 0 {
            loop {
                let mut trailer = String::new();
                if reader.read_line(&mut trailer).ok()? == 0 || trailer.trim().is_empty() {
                    return Some(body);
                }
            }
        }
        let start = body.len();
        body.resize(start + size, 0);
        reader.read_exact(&mut body[start..]).ok()?;
        let mut crlf = [0_u8; 2];
        reader.read_exact(&mut crlf).ok()?;
    }
}

fn read_body(reader: &mut BufReader<TcpStream>, headers: &[(String, String)]) -> Option<Vec<u8>> {
    let chunked = header_in(headers, "Transfer-Encoding")
        .is_some_and(|value| value.to_ascii_lowercase().contains("chunked"));
    if chunked {
        return read_chunked(reader);
    }
    let length = match header_in(headers, "Content-Length") {
        Some(text) => text.parse::<usize>().ok()?,
        None => 0,
    };
    let mut body = vec![0_u8; length];
    reader.read_exact(&mut body).ok()?;
    Some(body)
}

fn hex_value(byte: u8) -> Option<u8> {
    char::from(byte)
        .to_digit(16)
        .and_then(|digit| u8::try_from(digit).ok())
}

fn percent_decode(text: &str, plus_is_space: bool) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'%'
            && index + 2 < bytes.len()
            && let Some(high) = hex_value(bytes[index + 1])
            && let Some(low) = hex_value(bytes[index + 2])
        {
            decoded.push(high * 16 + low);
            index += 3;
            continue;
        }
        decoded.push(if plus_is_space && byte == b'+' {
            b' '
        } else {
            byte
        });
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn parse_query(query: &str) -> Vec<(String, String)> {
    let mut params: Vec<(String, String)> = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            (percent_decode(name, true), percent_decode(value, true))
        })
        .collect();
    params.sort_by(|left, right| left.0.cmp(&right.0));
    params
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        402 => "Payment Required",
        403 => "Forbidden",
        404 => "Not Found",
        408 => "Request Timeout",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Unknown",
    }
}

fn write_reply(stream: &mut TcpStream, reply: &Reply, keep_alive: bool) -> bool {
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {JSON_TYPE}\r\nContent-Length: {}\r\n\
         Connection: {}\r\n\r\n",
        reply.status,
        reason_phrase(reply.status),
        reply.body.len(),
        if keep_alive { "keep-alive" } else { "close" },
    );
    stream.write_all(head.as_bytes()).is_ok()
        && stream.write_all(reply.body.as_bytes()).is_ok()
        && stream.flush().is_ok()
}

fn serve_connection(shared: &Arc<Shared>, stream: TcpStream) {
    let _ = stream.set_nodelay(true);
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    serve_requests(shared, &mut reader, &mut writer);
    // The server keeps a duplicate of every connection so that dropping it can end them all;
    // only a shutdown, not closing this thread's descriptors, makes the client see the close.
    let _ = writer.shutdown(Shutdown::Both);
}

/// Answers requests on one connection until it closes, goes quiet or must be dropped.
fn serve_requests(shared: &Arc<Shared>, reader: &mut BufReader<TcpStream>, writer: &mut TcpStream) {
    loop {
        if shared.stopping.load(Ordering::SeqCst)
            || reader.get_ref().set_read_timeout(Some(KEEP_ALIVE)).is_err()
        {
            return;
        }
        let Some(head) = read_head(reader) else {
            return;
        };
        if reader
            .get_ref()
            .set_read_timeout(Some(REQUEST_READ_TIMEOUT))
            .is_err()
        {
            return;
        }
        let expects_continue = header_in(&head.headers, "Expect")
            .is_some_and(|value| value.eq_ignore_ascii_case("100-continue"));
        if expects_continue && writer.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").is_err() {
            return;
        }
        let Some(body) = read_body(reader, &head.headers) else {
            return;
        };
        let keep_alive = head.version != "HTTP/1.0"
            && !header_in(&head.headers, "Connection")
                .is_some_and(|value| value.eq_ignore_ascii_case("close"));
        if !handle(shared, &head, body, writer, keep_alive) || !keep_alive {
            return;
        }
    }
}

/// False when the connection has to be dropped.
fn handle(
    shared: &Arc<Shared>,
    head: &Head,
    body: Vec<u8>,
    writer: &mut TcpStream,
    keep_alive: bool,
) -> bool {
    let (raw_path, query) = head
        .target
        .split_once('?')
        .unwrap_or((head.target.as_str(), ""));
    let path = percent_decode(raw_path, false);
    let routed = (head.method == "GET" || head.method == "POST") && path.starts_with("/api/v1/");
    if !routed {
        let reply = Reply {
            status: HTTP_NOT_FOUND,
            body: String::new(),
        };
        return write_reply(writer, &reply, keep_alive);
    }
    let recorded = RecordedRequest {
        method: head.method.clone(),
        path: path[API_PREFIX.len()..].to_owned(),
        params: parse_query(query),
        headers: head.headers.clone(),
        authorization: header_in(&head.headers, "Authorization")
            .unwrap_or_default()
            .to_owned(),
        body: String::from_utf8_lossy(&body).into_owned(),
    };
    let responder = {
        let mut state = shared.state();
        state.requests.push(recorded.clone());
        state.routes.get(&recorded.path).cloned()
    };
    if let Some(responder) = responder {
        return write_reply(writer, &responder(&recorded), keep_alive);
    }
    if recorded.method == "POST" && recorded.path == CHAT_PATH {
        return handle_chat(shared, &recorded, writer, keep_alive);
    }
    let reply = built_in(shared, &recorded);
    write_reply(writer, &reply, keep_alive)
}

fn content_chunk(text: &str) -> String {
    format!(
        concat!(
            r#"data: {{"id":"gen-test-1","model":"test/alpha-1","choices":[{{"index":0,"#,
            r#""delta":{{"content":"{}"}},"finish_reason":null}}]}}"#,
            "\n\n"
        ),
        text
    )
}

fn owned(events: &[&str]) -> Vec<String> {
    events.iter().map(|event| (*event).to_owned()).collect()
}

fn large_events() -> Vec<String> {
    let mut events = vec![PROCESSING.to_owned()];
    let chunk = content_chunk(&"x".repeat(LARGE_CHUNK_BYTES));
    events.extend(std::iter::repeat_n(
        chunk,
        LARGE_ANSWER_BYTES.div_ceil(LARGE_CHUNK_BYTES),
    ));
    events.extend(owned(&[STOP_CHUNK, USAGE_CHUNK, DONE_EVENT]));
    events
}

/// The events sent after any drip or gate phase.
fn events_for(scenario: Scenario) -> Vec<String> {
    match scenario {
        Scenario::Success | Scenario::Drip | Scenario::HoldAfterDone | Scenario::ReasoningGated => {
            owned(&[
                PROCESSING,
                HELLO_CHUNK,
                WORLD_CHUNK,
                STOP_CHUNK,
                USAGE_CHUNK,
                DONE_EVENT,
            ])
        }
        Scenario::ProviderFirst => owned(&[
            PROCESSING,
            ROUTED_CHUNK,
            HELLO_CHUNK,
            WORLD_CHUNK,
            STOP_CHUNK,
            USAGE_CHUNK,
            DONE_EVENT,
        ]),
        Scenario::Gated => owned(&[WORLD_CHUNK, STOP_CHUNK, USAGE_CHUNK, DONE_EVENT]),
        Scenario::SuccessNoCost => owned(&[
            PROCESSING,
            HELLO_CHUNK,
            WORLD_CHUNK,
            STOP_CHUNK,
            USAGE_NO_COST_CHUNK,
            DONE_EVENT,
        ]),
        Scenario::MidstreamError => owned(&[
            PROCESSING,
            PARTIAL_CHUNK,
            ERROR_CHUNK,
            USAGE_AFTER_ERROR_CHUNK,
        ]),
        Scenario::EarlyEof | Scenario::Slow => owned(&[PROCESSING, HELLO_CHUNK]),
        Scenario::LengthEmpty => owned(&[PROCESSING, LENGTH_CHUNK, USAGE_LENGTH_CHUNK, DONE_EVENT]),
        Scenario::Large => large_events(),
        Scenario::HttpError | Scenario::ErrorIn200 => Vec::new(),
    }
}

fn payment_error_body() -> String {
    format!(
        concat!(
            r#"{{"error":{{"code":402,"message":"Insufficient credits for {}","#,
            r#""metadata":{{"error_type":"payment_required"}}}}}}"#
        ),
        fake_api_key()
    )
}

fn offset_of(request: &RecordedRequest) -> i64 {
    request.param("offset").parse().unwrap_or(0)
}

fn endpoint(tag: &str, provider: &str) -> Value {
    json!({
        "name": format!("{provider} endpoint"),
        "tag": tag,
        "provider_name": provider,
        "pricing": {"prompt": "0.0000025", "completion": "0.00001"},
        "context_length": 128000,
        "max_completion_tokens": 8000,
        "service_tier": "standard",
        "status": 0
    })
}

fn endpoints_body(path: &str) -> String {
    let model_id = &path[MODELS_PREFIX.len()..path.len() - ENDPOINTS_SUFFIX.len()];
    let endpoints = json!([
        endpoint("mockcloud/fp8", "MockCloud"),
        endpoint("othercloud", "OtherCloud")
    ]);
    json!({"data": {"id": model_id, "name": model_id, "endpoints": endpoints}}).to_string()
}

fn key_entry(name: &str, disabled: bool) -> Value {
    json!({
        "hash": format!("hash-{name}"),
        "name": name,
        "label": format!("sk-or-v1-{name}...0000"),
        "disabled": disabled,
        "limit": null,
        "limit_remaining": null,
        "limit_reset": null,
        "usage": 1.25,
        "usage_daily": 0.25,
        "usage_weekly": 0.5,
        "usage_monthly": 1.0,
        "created_at": "2026-10-01T12:00:00Z",
        "updated_at": null,
        "expires_at": null
    })
}

/// Two pages, so a client that stops after the first page misses "old-key".
fn keys_page(offset: i64) -> String {
    if offset == 0 {
        return json!({"data": [key_entry("ci-runner", false), key_entry("laptop", false)]})
            .to_string();
    }
    if offset == KEYS_FIRST_PAGE_ROWS {
        return json!({"data": [key_entry("old-key", true)]}).to_string();
    }
    EMPTY_PAGE.to_owned()
}

/// The live API's row shape (2026-11-11): the date carries a time, and cached_tokens and
/// byok_requests are present.
fn activity_row(
    date: &str,
    model: &str,
    endpoint_id: &str,
    requests: i64,
    prompt_tokens: i64,
    usage: f64,
) -> Value {
    json!({
        "date": format!("{date} 00:00:00"),
        "model": model,
        "model_permaslug": model,
        "endpoint_id": endpoint_id,
        "provider_name": "MockCloud",
        "usage": usage,
        "byok_usage_inference": 0,
        "requests": requests,
        "prompt_tokens": prompt_tokens,
        "completion_tokens": 50,
        "reasoning_tokens": 10,
        "cached_tokens": 0,
        "byok_requests": 0
    })
}

/// `YYYY-MM-DD` of the UTC day `days_back` days before today.
fn utc_date_before(days_back: i64) -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0);
    // Days to a civil date, after Howard Hinnant's days_from_civil inverse.
    let shifted = seconds.div_euclid(86_400) - days_back + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Yesterday has two endpoint rows for one model and provider (requests 30 + 12 = 42, prompt
/// tokens 1,000 + 234 = 1,234); five days ago has one test/beta-2 row.
fn activity_body() -> String {
    let yesterday = utc_date_before(1);
    let five_days_ago = utc_date_before(5);
    json!({"data": [
        activity_row(&yesterday, "test/alpha-1", "ep-1", 30, 1000, 0.01),
        activity_row(&yesterday, "test/alpha-1", "ep-2", 12, 234, 0.02),
        activity_row(&five_days_ago, "test/beta-2", "ep-3", 2, 50, 0.005),
    ]})
    .to_string()
}

fn ok(body: String) -> Reply {
    Reply {
        status: HTTP_OK,
        body,
    }
}

fn built_in(shared: &Shared, request: &RecordedRequest) -> Reply {
    let path = request.path.as_str();
    if path == "/models" {
        return ok(CATALOG_BODY.to_owned());
    }
    if path.starts_with(MODELS_PREFIX)
        && path.ends_with(ENDPOINTS_SUFFIX)
        && path.len() >= MODELS_PREFIX.len() + ENDPOINTS_SUFFIX.len()
    {
        return ok(endpoints_body(path));
    }
    if path == "/key" {
        let mut data = key_data();
        data["is_management_key"] =
            Value::Bool(request.authorization == format!("Bearer {}", management_key()));
        return ok(json!({"data": data}).to_string());
    }
    if path == GENERATION_PATH {
        let status = {
            let mut state = shared.state();
            let status = state
                .generation_leading
                .get(state.generation_served)
                .copied()
                .unwrap_or(state.generation_otherwise);
            state.generation_served += 1;
            status
        };
        let body = if status == HTTP_OK {
            GENERATION_BODY
        } else {
            GENERATION_MISSING_BODY
        };
        return Reply {
            status,
            body: body.to_owned(),
        };
    }
    if path == "/keys" {
        return ok(keys_page(offset_of(request)));
    }
    if path == "/credits" {
        return ok(CREDITS_BODY.to_owned());
    }
    if path == "/activity" {
        return ok(activity_body());
    }
    if path == "/organization/members" {
        return ok(EMPTY_PAGE.to_owned());
    }
    if path == "/auth/keys" {
        return ok(json!({"key": login_key(), "user_id": CREATOR_USER_ID}).to_string());
    }
    Reply {
        status: HTTP_NOT_FOUND,
        body: NOT_FOUND_BODY.to_owned(),
    }
}

fn handle_chat(
    shared: &Arc<Shared>,
    request: &RecordedRequest,
    writer: &mut TcpStream,
    keep_alive: bool,
) -> bool {
    let body: Value = serde_json::from_str(&request.body).unwrap_or(Value::Null);
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let (scenario, hold) = {
        let state = shared.state();
        let scenario = state
            .model_scenarios
            .get(&model)
            .copied()
            .unwrap_or(state.scenario);
        (scenario, state.hold)
    };
    shared.chat_posts.fetch_add(1, Ordering::SeqCst);
    if scenario == Scenario::HttpError {
        let reply = Reply {
            status: HTTP_PAYMENT_REQUIRED,
            body: payment_error_body(),
        };
        return write_reply(writer, &reply, keep_alive);
    }
    if scenario == Scenario::ErrorIn200 {
        let reply = Reply {
            status: HTTP_OK,
            body: PROVIDER_ERROR_BODY.to_owned(),
        };
        return write_reply(writer, &reply, keep_alive);
    }
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {EVENT_STREAM_TYPE}\r\nTransfer-Encoding: chunked\r\n\
         X-Generation-Id: {GENERATION_ID}\r\nConnection: {}\r\n\r\n",
        if keep_alive { "keep-alive" } else { "close" },
    );
    if writer.write_all(head.as_bytes()).is_err() {
        return false;
    }
    let mut sink = Sink {
        stream: writer,
        shared,
    };
    sink.stream_scenario(scenario, hold)
}

/// The chunked body of one event stream.
struct Sink<'a> {
    stream: &'a mut TcpStream,
    shared: &'a Shared,
}

impl Sink<'_> {
    /// Whether the client is still there: a peek that finds the end of the stream means it
    /// closed its side.
    fn is_writable(&self) -> bool {
        if self.stream.set_nonblocking(true).is_err() {
            return false;
        }
        let mut probe = [0_u8; 1];
        let alive = match self.stream.peek(&mut probe) {
            Ok(0) => false,
            Ok(_) => true,
            Err(error) => error.kind() == io::ErrorKind::WouldBlock,
        };
        self.stream.set_nonblocking(false).is_ok() && alive
    }

    fn send_event(&mut self, text: &str) -> bool {
        if !self.is_writable() {
            return false;
        }
        let chunk = format!("{:x}\r\n{text}\r\n", text.len());
        self.stream.write_all(chunk.as_bytes()).is_ok() && self.stream.flush().is_ok()
    }

    fn send_all(&mut self, events: &[String]) -> bool {
        events.iter().all(|event| self.send_event(event))
    }

    fn done(&mut self) -> bool {
        self.stream.write_all(b"0\r\n\r\n").is_ok() && self.stream.flush().is_ok()
    }

    /// Writes the whole scenario. Returning false drops the connection, which is how a client
    /// disconnect or server shutdown ends a held stream; `done` ends it cleanly so "EOF
    /// without [DONE]" scenarios reach the client as a normal end of body.
    fn stream_scenario(&mut self, scenario: Scenario, hold: Duration) -> bool {
        if !self.wait_for_posts() {
            return false;
        }
        if scenario == Scenario::Drip && !self.drip(hold) {
            return false;
        }
        if scenario == Scenario::Gated
            && !(self.send_all(&owned(&[PROCESSING, HELLO_CHUNK])) && self.wait_for_gate())
        {
            return false;
        }
        if scenario == Scenario::ReasoningGated
            && !(self.send_event(concat!(
                r#"data: {"choices":[{"delta":{"reasoning":"Think ","reasoning_details":[{"type":"reasoning.text","text":"Think "}]}}]}"#,
                "\n\n",
                r#"data: {"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.encrypted","data":"SECRET"},{"type":"reasoning.summary","summary":"carefully"}]}}]}"#,
                "\n\n"
            )) && self.wait_for_gate())
        {
            return false;
        }
        if !self.send_all(&events_for(scenario)) {
            return false;
        }
        if matches!(scenario, Scenario::Slow | Scenario::HoldAfterDone)
            && !self.wait_while_connected(hold)
        {
            return false;
        }
        self.done()
    }

    fn drip(&mut self, hold: Duration) -> bool {
        let deadline = Instant::now() + hold;
        while Instant::now() < deadline {
            if !self.send_event(PROCESSING) || !self.wait_while_connected(KEEPALIVE_INTERVAL) {
                return false;
            }
        }
        true
    }

    fn wait_for_posts(&mut self) -> bool {
        while self.shared.chat_posts.load(Ordering::SeqCst)
            < self.shared.hold_posts.load(Ordering::SeqCst)
        {
            if !self.send_event(PROCESSING) || !self.wait_while_connected(KEEPALIVE_INTERVAL) {
                return false;
            }
        }
        true
    }

    /// Keepalives while waiting keep the client's idle timeout from firing, however long the
    /// test takes to act on the partial answer.
    fn wait_for_gate(&mut self) -> bool {
        while !self.shared.gate_open.load(Ordering::SeqCst) {
            if !self.send_event(PROCESSING) || !self.wait_while_connected(KEEPALIVE_INTERVAL) {
                return false;
            }
        }
        true
    }

    fn wait_while_connected(&self, duration: Duration) -> bool {
        let deadline = Instant::now() + duration;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return true;
            }
            if self.shared.stopping.load(Ordering::SeqCst) || !self.is_writable() {
                return false;
            }
            thread::sleep(CHECK_INTERVAL.min(deadline - now));
        }
    }
}
