//! The HTTP client. Callers see blocking methods. Each transfer runs on a thread of its own
//! and reports back over a channel, so the caller can keep watching the clocks and the stop
//! flag while a read is blocked.
//!
//! Two rules shape it. A POST is never sent twice, by this code or by the library under it,
//! because a completion may be billed and a login code is single-use. And every wait is
//! sliced, so a stop signal, the idle limit and the total limit are noticed within a moment.

use std::cell::OnceCell;
use std::io::{ErrorKind, Read};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::time::{Duration, Instant};

use ureq::config::AutoHeaderValue;
use ureq::http::header::{
    ACCEPT, AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue,
    RETRY_AFTER,
};
use ureq::http::{Method, Request, Uri};
use ureq::tls::{RootCerts, TlsConfig};
use ureq::{Agent, Proxy, SendBody, Timeout};
use zeroize::{Zeroize, Zeroizing};

use crate::config::Config;
use crate::error::{Error, Exit, Result, fail, os_message};
use crate::proxy::{ProxyChoice, proxy_choice};
use crate::secret::SecretString;
use crate::signals::interrupt_requested;
use crate::time;
use crate::types::valid_generation_id;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const GET_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_GET_RETRIES: u32 = 3;
const FIRST_BACKOFF: Duration = Duration::from_secs(1);
const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);
const SLEEP_SLICE: Duration = Duration::from_millis(200);
/// How long a transfer waits between looks at the stop flag and the clocks.
const TICK: Duration = Duration::from_millis(100);
const MAX_GET_BODY_BYTES: usize = 64 << 20;
const MAX_ERROR_BODY_BYTES: usize = 1 << 20;
/// The login exchange answers with a key and a user id; far below this.
const MAX_JSON_POST_BODY_BYTES: usize = 64 << 10;
const READ_CHUNK_BYTES: usize = 16 << 10;
/// Chunks a transfer may have read ahead of the caller before it waits.
const EVENT_QUEUE: usize = 32;
const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:160.0) Gecko/20100101 Firefox/160.0";
const JSON_TYPE: HeaderValue = HeaderValue::from_static("application/json");
const TITLE_HEADER: HeaderName = HeaderName::from_static("x-openrouter-title");
const CATEGORIES_HEADER: HeaderName = HeaderName::from_static("x-openrouter-categories");
const METADATA_HEADER: HeaderName = HeaderName::from_static("x-openrouter-metadata");
const REFERER_HEADER: HeaderName = HeaderName::from_static("http-referer");
const GENERATION_HEADER: HeaderName = HeaderName::from_static("x-generation-id");
/// How long past its caller's limit a transfer thread may live before it ends by itself.
const BACKSTOP_MARGIN: Duration = Duration::from_secs(30);
const LOOKUP_LIMIT_REACHED: &str = "generation lookup time limit reached";

/// Which stored key a request carries. Each call site names its kind: none for public
/// metadata and the login exchange, inference for completions, /generation and /key,
/// management for /keys, /credits, /activity and the /key check of a Management key. A
/// Management key is never sent to a completion or /generation request because each request
/// names its kind and `Http` holds both separately.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Auth {
    None,
    Inference,
    Management,
}

/// Keys loaded by this process. An empty key means that kind was not loaded, and a request
/// needing it fails with `Exit::Config` naming the command that stores one.
#[derive(Debug, Default)]
pub struct HttpKeys {
    pub inference: SecretString,
    pub management: SecretString,
}

#[derive(Debug, Clone, Copy)]
pub struct GetOptions {
    pub auth: Auth,
    /// A positive value bounds the whole lookup, including its first attempt, retries and
    /// waits. Within this window a 404 is retryable; the last complete response survives the
    /// window closing.
    pub retry_404_for: Duration,
}

impl GetOptions {
    #[must_use]
    pub const fn with_auth(auth: Auth) -> Self {
        Self {
            auth,
            retry_404_for: Duration::ZERO,
        }
    }
}

/// A completed HTTP exchange, whatever its status. Callers that must tell 401 from 403/404
/// from 5xx branch on `status`, never on message text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    /// The bytes as received, so a reader that expects JSON rejects text that is not UTF-8
    /// instead of reading a repaired copy of it.
    pub body: Vec<u8>,
}

#[must_use]
pub const fn http_success(status: u16) -> bool {
    status >= 200 && status <= 299
}

/// One provider probe. Headers received before a broken body remain available for accounting.
#[derive(Debug, Default)]
pub struct HealthResponse {
    pub status: Option<u16>,
    pub body: Vec<u8>,
    pub generation_id: Option<String>,
    pub cache_status: Option<String>,
    pub retry_after: Option<u64>,
    pub timed_out: bool,
    pub error: Option<Error>,
}

/// A snapshot from the same clock and byte counter that enforce the transfer limits.
#[derive(Debug, Default, Clone, Copy)]
pub struct TransferProgress {
    /// Zero until final response headers arrive.
    pub status: u16,
    pub event_stream: bool,
    pub received: usize,
    pub last_activity: Option<Instant>,
}

/// What a streamed call reports while it runs.
pub trait StreamHandler {
    /// The `X-Generation-Id` response header, when it is a valid identifier.
    fn on_generation_id(&mut self, id: &str);
    /// Raw event-stream bytes, split wherever the network split them.
    fn on_body_bytes(&mut self, bytes: &[u8]);
    /// False after a parsing or persistence failure, or once the answer is complete.
    fn should_continue(&mut self) -> bool;
    /// Called often while the call runs; for status lines only.
    fn on_progress(&mut self, now: Instant, transfer: TransferProgress);
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct StreamResult {
    pub status: u16,
    /// The response was 2xx with exactly one Content-Type, `text/event-stream`.
    pub event_stream: bool,
    /// The body (bounded) when the status is not 2xx or the body is not an event stream.
    pub error_body: Vec<u8>,
    pub interrupted: bool,
    pub idle_timeout: bool,
    pub total_timeout: bool,
    /// Why the transfer failed; empty when it completed.
    pub transport_error: String,
}

/// Idle detection for a streamed call. Activity is a received byte or an advance of the upload
/// total, so a large request on a slow link is not mistaken for a silent server; an upload
/// that stops advancing still becomes idle.
#[derive(Debug, Clone, Copy)]
pub struct ActivityClock {
    last: Instant,
    limit: Duration,
    uploaded: u64,
}

impl ActivityClock {
    #[must_use]
    pub const fn new(start: Instant, limit: Duration) -> Self {
        Self {
            last: start,
            limit,
            uploaded: 0,
        }
    }

    pub const fn received(&mut self, now: Instant) {
        self.last = now;
    }

    /// `total` is the count of request bytes handed to the connection so far.
    pub const fn uploaded(&mut self, total: u64, now: Instant) {
        if total > self.uploaded {
            self.uploaded = total;
            self.last = now;
        }
    }

    #[must_use]
    pub fn idle(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.last) > self.limit
    }
}

/// A request body that counts what the connection has taken, so the idle clock can see an
/// upload advance.
struct CountedBody {
    data: std::io::Cursor<Vec<u8>>,
    sent: Arc<AtomicU64>,
}

impl Read for CountedBody {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = self.data.read(buffer)?;
        self.sent.fetch_add(count as u64, Ordering::Relaxed);
        Ok(count)
    }
}

fn interrupted() -> Error {
    Error::new(Exit::Interrupted, "interrupted")
}

/// Sleeps in short slices so a stop signal still ends a retry wait promptly.
fn interruptible_sleep(duration: Duration) -> bool {
    let deadline = Instant::now() + duration;
    loop {
        if interrupt_requested() {
            return false;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return true;
        }
        std::thread::sleep(remaining.min(SLEEP_SLICE));
    }
}

fn io_is_tls(error: &std::io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.is::<rustls::Error>())
}

fn is_tls_failure(error: &ureq::Error) -> bool {
    match error {
        ureq::Error::Rustls(_) | ureq::Error::Tls(_) | ureq::Error::TlsRequired => true,
        ureq::Error::Io(error) => io_is_tls(error),
        _ => false,
    }
}

/// One line saying why a request failed before its response arrived. It never holds the URL
/// or any header.
fn describe(error: &ureq::Error) -> String {
    match error {
        ureq::Error::Timeout(Timeout::Connect | Timeout::Resolve) => {
            "could not connect: the connection attempt timed out".to_owned()
        }
        ureq::Error::Timeout(_) => "the transfer timed out".to_owned(),
        ureq::Error::Rustls(cause) => format!("TLS failure: {cause}"),
        ureq::Error::Tls(cause) => format!("TLS failure: {cause}"),
        ureq::Error::Io(cause) if io_is_tls(cause) => format!("TLS failure: {cause}"),
        ureq::Error::HostNotFound => "could not resolve the server's host name".to_owned(),
        ureq::Error::ConnectionFailed => "could not connect to the server".to_owned(),
        ureq::Error::Io(cause) => match cause.kind() {
            ErrorKind::ConnectionRefused
            | ErrorKind::HostUnreachable
            | ErrorKind::NetworkUnreachable
            | ErrorKind::AddrNotAvailable => {
                format!("could not connect to the server: {}", os_message(cause))
            }
            ErrorKind::UnexpectedEof
            | ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
            | ErrorKind::BrokenPipe => format!("the response ended early: {}", os_message(cause)),
            _ => format!("the transfer failed: {}", os_message(cause)),
        },
        ureq::Error::Protocol(cause) => format!("the response ended early: {cause}"),
        other => format!("the transfer failed: {other}"),
    }
}

/// Why reading a response body stopped.
fn describe_body(error: &std::io::Error) -> String {
    if error.kind() == ErrorKind::TimedOut {
        return "the transfer timed out".to_owned();
    }
    if io_is_tls(error) {
        return format!("TLS failure: {error}");
    }
    let cause = match error.get_ref() {
        Some(inner) => inner.to_string(),
        None => os_message(error),
    };
    format!("the response ended early: {cause}")
}

/// A transfer that might succeed when simply sent again: the name did not resolve, the
/// connection could not be made, timed out or broke. A reply that is not HTTP, a refused
/// certificate or a refusing proxy would fail the same way again. Only GETs are ever sent again.
fn retryable_failure(error: &ureq::Error) -> bool {
    !is_tls_failure(error)
        && matches!(
            error,
            ureq::Error::Io(_)
                | ureq::Error::Timeout(_)
                | ureq::Error::HostNotFound
                | ureq::Error::ConnectionFailed
        )
}

const fn retryable_status(status: u16) -> bool {
    status == 408 || status == 429 || (status >= 500 && status <= 599)
}

/// What a transfer thread reports, in order: the response head, its body in pieces, then how
/// it ended. A failure may come at any point.
enum Event {
    Head {
        status: u16,
        event_stream: bool,
        generation_id: Option<String>,
        cache_status: Option<String>,
        retry_after: Option<u64>,
    },
    Body(Zeroizing<Vec<u8>>),
    Done,
    Failed {
        retryable: bool,
        timed_out: bool,
        message: String,
    },
}

/// Everything one request needs, in a form that can be handed to its thread.
struct Outgoing {
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    /// `None` for a GET.
    body: Option<Vec<u8>>,
    /// Counts the body bytes the connection has taken.
    sent: Arc<AtomicU64>,
    /// A bounded worker spends only the time remaining in the caller's window.
    deadline: Option<Instant>,
}

impl Outgoing {
    fn into_request(self) -> std::result::Result<Request<SendBody<'static>>, ureq::Error> {
        let mut headers = self.headers;
        let body = match self.body {
            None => SendBody::none(),
            Some(data) => {
                // A stated length keeps the request a plain Content-Length POST.
                headers.insert(CONTENT_LENGTH, HeaderValue::from(data.len() as u64));
                let data = std::io::Cursor::new(data);
                SendBody::from_owned_reader(CountedBody {
                    data,
                    sent: self.sent,
                })
            }
        };
        let mut request = Request::builder()
            .method(self.method)
            .uri(self.uri)
            .body(body)?;
        *request.headers_mut() = headers;
        Ok(request)
    }
}

/// Runs one request to its end, or until nobody is listening any more.
fn transfer(agent: &Agent, outgoing: Outgoing, events: &SyncSender<Event>) {
    let deadline = outgoing.deadline;
    let sent = outgoing.into_request().and_then(|request| match deadline {
        Some(deadline) => {
            let limit = deadline.saturating_duration_since(Instant::now());
            if limit.is_zero() {
                return Err(ureq::Error::Timeout(Timeout::Global));
            }
            agent.run(
                agent
                    .configure_request(request)
                    .timeout_global(Some(limit))
                    .build(),
            )
        }
        None => agent.run(request),
    });
    let response = match sent {
        Ok(response) => response,
        Err(error) => {
            let failed = Event::Failed {
                retryable: retryable_failure(&error),
                timed_out: matches!(error, ureq::Error::Timeout(_)),
                message: describe(&error),
            };
            let _ = events.send(failed);
            return;
        }
    };
    let status = response.status().as_u16();
    let headers = response.headers();
    let generation_id = headers
        .get_all(GENERATION_HEADER)
        .iter()
        .next_back()
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|id| valid_generation_id(id))
        .map(str::to_owned);
    let head = Event::Head {
        status,
        event_stream: is_event_stream(status, headers),
        generation_id,
        cache_status: response_cache_status(headers),
        retry_after: retry_after_seconds(headers),
    };
    if events.send(head).is_err() {
        return;
    }
    // The first excess byte tells the caller to report the size error. Stop the pooled
    // worker there too, even if the peer never finishes the body.
    let read_limit = match deadline {
        Some(_) if http_success(status) => MAX_GET_BODY_BYTES as u64 + 1,
        Some(_) => MAX_ERROR_BODY_BYTES as u64 + 1,
        None => u64::MAX,
    };
    let mut reader = response.into_body().into_reader().take(read_limit);
    let mut buffer = Zeroizing::new(vec![0_u8; READ_CHUNK_BYTES]);
    loop {
        let event = match reader.read(&mut buffer) {
            Ok(0) => Event::Done,
            Ok(count) => Event::Body(Zeroizing::new(buffer[..count].to_vec())),
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => Event::Failed {
                retryable: true,
                timed_out: error.kind() == ErrorKind::TimedOut,
                message: describe_body(&error),
            },
        };
        let last = !matches!(event, Event::Body(_));
        if events.send(event).is_err() || last {
            return;
        }
    }
}

/// Which connections a transfer uses.
enum Connection<'a> {
    /// The shared agent: the connection is kept for the next GET.
    Pooled(&'a Agent),
    /// An agent of its own, shut down when the caller stops listening. That closes this side's
    /// connection, so a request that may be billed is not kept open after the caller gave up
    /// on it; whether the provider then stops working on it is the provider's choice.
    Own(Agent),
}

/// A request running on its own thread. Dropping this stops listening. A transfer with its
/// own agent is cut off at once; a pooled one ends at its next report, at its GET deadline,
/// or on reaching the body limit.
struct Transfer {
    events: Receiver<Event>,
    own_agent: Option<Agent>,
}

impl Transfer {
    fn start(connection: Connection<'_>, outgoing: Outgoing) -> std::io::Result<Self> {
        let (sender, events) = sync_channel(EVENT_QUEUE);
        let (agent, own_agent) = match connection {
            Connection::Pooled(agent) => (agent.clone(), None),
            Connection::Own(agent) => (agent.clone(), Some(agent)),
        };
        std::thread::Builder::new()
            .name("transfer".to_owned())
            .spawn(move || transfer(&agent, outgoing, &sender))?;
        Ok(Self { events, own_agent })
    }

    /// The next report, or `None` when `wait` passed without one.
    fn next(&self, wait: Duration) -> Option<Event> {
        match self.events.recv_timeout(wait) {
            Ok(event) => Some(event),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => Some(Event::Failed {
                retryable: false,
                timed_out: false,
                message: "the transfer stopped without a result".to_owned(),
            }),
        }
    }
}

impl Drop for Transfer {
    fn drop(&mut self) {
        if let Some(agent) = self.own_agent.take() {
            agent.shutdown();
        }
    }
}

/// Multiple or unrecognized cache headers cannot establish a fresh provider response.
fn response_cache_status(headers: &HeaderMap) -> Option<String> {
    if headers.contains_key("x-openrouter-cache-age")
        || headers.contains_key("x-openrouter-cache-source-id")
    {
        return Some("HIT".into());
    }
    let mut values = headers.get_all("x-openrouter-cache-status").iter();
    let first = values.next()?;
    let value = first.as_bytes().trim_ascii();
    let status = if values.next().is_some() {
        "UNKNOWN"
    } else if value.eq_ignore_ascii_case(b"HIT") {
        "HIT"
    } else if value.eq_ignore_ascii_case(b"MISS") {
        "MISS"
    } else {
        "UNKNOWN"
    };
    Some(status.to_owned())
}

/// Seconds named by a Retry-After header: a whole number, or an HTTP date relative to now.
fn retry_after_seconds(headers: &HeaderMap) -> Option<u64> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(seconds);
    }
    let when = parse_http_date(value)?;
    u64::try_from(when - time::unix_now()).ok()
}

/// Seconds since the epoch for an IMF-fixdate such as `Sun, 06 Nov 1994 08:49:37 GMT`.
fn parse_http_date(text: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mut parts = text.split_ascii_whitespace();
    let (_weekday, day, month, year, clock, zone) = (
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
    );
    if zone != "GMT" || parts.next().is_some() || day.len() != 2 || year.len() != 4 {
        return None;
    }
    let month = MONTHS.iter().position(|name| *name == month)? + 1;
    time::parse_iso_utc(&format!("{year}-{month:02}-{day}T{clock}Z"))
}

/// One finished GET or JSON POST attempt.
enum Attempt {
    Complete {
        status: u16,
        retry_after: Option<u64>,
        body: Vec<u8>,
    },
    TooLarge {
        limit: usize,
    },
    Failed {
        retryable: bool,
        message: String,
    },
}

fn header_value(text: &str) -> Result<HeaderValue> {
    HeaderValue::from_bytes(text.as_bytes())
        .map_err(|_| Error::new(Exit::Api, "a configured HTTP header value is not sendable"))
}

/// One agent serves every GET, so they share a connection and TLS session instead of paying a
/// handshake each. Every POST gets an agent and a connection of its own. It serves one request
/// at a time.
pub struct Http<'a> {
    config: &'a Config,
    keys: HttpKeys,
    /// The proxy every request uses, or why the one the environment names cannot be used.
    proxy: std::result::Result<Option<Proxy>, String>,
    pooled: OnceCell<Agent>,
}

/// The proxy the environment names for the configured server. A value that cannot be used is
/// an error for every request: going direct instead would bypass the proxy unannounced.
fn environment_proxy(base_url: &str) -> std::result::Result<Option<Proxy>, String> {
    let (scheme, host) = base_url
        .parse::<Uri>()
        .ok()
        .and_then(|uri| Some((uri.scheme_str()?.to_owned(), uri.host()?.to_owned())))
        .ok_or_else(|| "the request URL is not valid".to_owned())?;
    // A value that is not UTF-8 still counts as set: read as absent, it would mean no proxy.
    let lookup =
        |name: &str| std::env::var_os(name).map(|value| value.to_string_lossy().into_owned());
    match proxy_choice(&scheme, &host, lookup) {
        ProxyChoice::Direct => Ok(None),
        ProxyChoice::Use { variable, value } => Some(value)
            .filter(|value| !value.contains(char::REPLACEMENT_CHARACTER))
            .and_then(|value| Proxy::new(&value).ok())
            .map(Some)
            .ok_or_else(|| format!("the proxy set in {variable} cannot be used")),
    }
}

impl<'a> Http<'a> {
    #[must_use]
    pub fn new(config: &'a Config, keys: HttpKeys) -> Self {
        // Fails only when another provider is already installed, which is just as usable.
        let _ = rustls::crypto::ring::default_provider().install_default();
        Self {
            config,
            keys,
            proxy: environment_proxy(&config.base_url),
            pooled: OnceCell::new(),
        }
    }

    fn total_limit(&self) -> Duration {
        Duration::from_secs(u64::from(self.config.total_timeout_seconds))
    }

    /// `backstop` ends a transfer thread nobody is listening to any more; the limits callers
    /// see are enforced where the transfer is watched, and are shorter.
    fn build_agent(pooled: bool, backstop: Duration, proxy: Option<Proxy>) -> Agent {
        let tls = TlsConfig::builder()
            .root_certs(RootCerts::PlatformVerifier)
            .build();
        let mut config = Agent::config_builder()
            .user_agent(USER_AGENT)
            .accept_encoding(AutoHeaderValue::None)
            .http_status_as_error(false)
            .max_redirects(0)
            .tls_config(tls)
            .proxy(proxy)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_global(Some(backstop + BACKSTOP_MARGIN));
        if !pooled {
            // A request on a reused connection that turns out to be dead is ambiguous: it may
            // or may not have arrived. A POST must never be sent twice, so it never rides a
            // reused connection.
            config = config.max_idle_connections(0);
        }
        Agent::new_with_config(config.build())
    }

    fn pooled_agent(&self) -> std::result::Result<&Agent, String> {
        let proxy = self.proxy.clone()?;
        Ok(self
            .pooled
            .get_or_init(|| Self::build_agent(true, GET_TIMEOUT, proxy)))
    }

    fn own_agent(&self) -> std::result::Result<Agent, String> {
        let backstop = self.total_limit().max(GET_TIMEOUT);
        Ok(Self::build_agent(false, backstop, self.proxy.clone()?))
    }

    fn key_for(&self, auth: Auth) -> Result<Option<&SecretString>> {
        match auth {
            Auth::None => Ok(None),
            Auth::Inference if self.keys.inference.is_empty() => fail(
                Exit::Config,
                "no API key is stored; run `openrouter-cli login` (or `auth set`)",
            ),
            Auth::Inference => Ok(Some(&self.keys.inference)),
            Auth::Management if self.keys.management.is_empty() => fail(
                Exit::Config,
                "no Management key is stored; create one at \
                 https://openrouter.ai/settings/management-keys and run `openrouter-cli auth set \
                 --management`",
            ),
            Auth::Management => Ok(Some(&self.keys.management)),
        }
    }

    /// `None` sends no Authorization header (public metadata and the login exchange).
    fn base_headers(&self, key: Option<&SecretString>) -> Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        if let Some(key) = key {
            let mut text = Zeroizing::new(String::with_capacity(7 + key.expose().len()));
            text.push_str("Bearer ");
            text.push_str(key.expose());
            let mut value = HeaderValue::from_str(&text)
                .map_err(|_| Error::new(Exit::Config, "the key cannot be sent in a header"))?;
            value.set_sensitive(true);
            headers.insert(AUTHORIZATION, value);
        }
        if !self.config.app_referer.is_empty() {
            headers.insert(REFERER_HEADER, header_value(&self.config.app_referer)?);
        }
        headers.insert(TITLE_HEADER, header_value(&self.config.app_title)?);
        headers.insert(
            CATEGORIES_HEADER,
            header_value(&self.config.app_categories)?,
        );
        Ok(headers)
    }

    fn uri(&self, path: &str) -> Result<Uri> {
        format!("{}{path}", self.config.base_url)
            .parse()
            .map_err(|_| Error::new(Exit::Api, "the request URL is not valid"))
    }

    /// One transfer with its body read in full, bounded by `limit` (and by 1 MiB once the
    /// status shows an error). The buffer for a small limit is reserved up front, so a
    /// response holding a key is never spread over reallocated, unwiped memory.
    fn perform(
        connection: Connection<'_>,
        outgoing: Outgoing,
        limit: usize,
        deadline: Instant,
    ) -> Result<Attempt> {
        let failed = |message: String| Attempt::Failed {
            retryable: false,
            message,
        };
        let transfer = match Transfer::start(connection, outgoing) {
            Ok(transfer) => transfer,
            Err(error) => {
                return Ok(failed(format!(
                    "could not start the transfer: {}",
                    os_message(&error)
                )));
            }
        };
        let mut limit = limit;
        let mut head = None;
        let mut body = Zeroizing::new(Vec::new());
        loop {
            if interrupt_requested() {
                return Err(interrupted());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let message = "the transfer timed out".to_owned();
                return Ok(Attempt::Failed {
                    retryable: true,
                    message,
                });
            }
            match transfer.next(remaining.min(TICK)) {
                None => {}
                Some(Event::Head {
                    status,
                    retry_after,
                    ..
                }) => {
                    if !http_success(status) {
                        limit = limit.min(MAX_ERROR_BODY_BYTES);
                    }
                    if limit < MAX_GET_BODY_BYTES {
                        body.reserve_exact(limit);
                    }
                    head = Some((status, retry_after));
                }
                Some(Event::Body(chunk)) => {
                    if chunk.len() > limit - body.len() {
                        return Ok(Attempt::TooLarge { limit });
                    }
                    body.extend_from_slice(&chunk);
                }
                Some(Event::Done) => {
                    let Some((status, retry_after)) = head else {
                        return Ok(failed("the transfer stopped without a result".to_owned()));
                    };
                    let body = std::mem::take(&mut *body);
                    return Ok(Attempt::Complete {
                        status,
                        retry_after,
                        body,
                    });
                }
                Some(Event::Failed {
                    retryable, message, ..
                }) => {
                    return Ok(Attempt::Failed { retryable, message });
                }
            }
        }
    }

    /// GET `base_url + path_and_query`. Retries up to 3 times on transport failures, 408, 429
    /// and 5xx, honouring Retry-After. Returns the last response whatever its status; errors
    /// are only transport failures, interruption (`Exit::Interrupted`), an oversize body, or a
    /// missing key for `options.auth` (`Exit::Config`).
    pub fn fetch(&self, path_and_query: &str, options: GetOptions) -> Result<HttpResponse> {
        let key = self.key_for(options.auth)?;
        let window =
            (!options.retry_404_for.is_zero()).then(|| Instant::now() + options.retry_404_for);
        let window_closed = || window.is_some_and(|deadline| Instant::now() >= deadline);
        let mut last_complete: Option<HttpResponse> = None;
        let mut retries = 0;
        let mut backoff = FIRST_BACKOFF;
        loop {
            if interrupt_requested() {
                return Err(interrupted());
            }
            if window_closed() {
                return last_complete.ok_or_else(|| Error::new(Exit::Api, LOOKUP_LIMIT_REACHED));
            }
            let started = self.start_get(path_and_query, key, window);
            let attempt = match started {
                Ok(attempt) => attempt,
                // Once the window has closed, the last complete response outranks a failure
                // to start another attempt, except for an interrupt.
                Err(error) => {
                    return match last_complete {
                        Some(response) if error.code != Exit::Interrupted && window_closed() => {
                            Ok(response)
                        }
                        _ => Err(error),
                    };
                }
            };
            let (status, retry_after, body) = match attempt {
                Attempt::TooLarge { limit } => {
                    return fail(
                        Exit::Api,
                        format!("GET {path_and_query}: response larger than {limit} bytes"),
                    );
                }
                Attempt::Failed { retryable, message } => {
                    if !window_closed() && retryable && retries < MAX_GET_RETRIES {
                        (None, None, Vec::new())
                    } else {
                        return match last_complete {
                            Some(response) if window_closed() => Ok(response),
                            _ => fail(Exit::Api, format!("GET {path_and_query}: {message}")),
                        };
                    }
                }
                Attempt::Complete {
                    status,
                    retry_after,
                    body,
                } => {
                    let retry = if status == 404 {
                        window.is_some()
                    } else {
                        retryable_status(status) && retries < MAX_GET_RETRIES
                    };
                    if window_closed() || !retry {
                        return Ok(HttpResponse { status, body });
                    }
                    (Some(status), retry_after, body)
                }
            };
            let mut wait = match retry_after {
                Some(seconds) if seconds > 0 => Duration::from_secs(seconds).min(MAX_RETRY_AFTER),
                _ => backoff,
            };
            if let Some(deadline) = window {
                wait = wait.min(deadline.saturating_duration_since(Instant::now()));
            }
            if let Some(status) = status {
                last_complete = Some(HttpResponse { status, body });
            }
            if !interruptible_sleep(wait) {
                return Err(interrupted());
            }
            backoff = (backoff * 2).min(MAX_RETRY_AFTER);
            // A completed 404 inside the lookup window is bounded by the deadline, so it must
            // not use up the retries a later 5xx or transport failure needs.
            if status != Some(404) || window.is_none() {
                retries += 1;
            }
        }
    }

    fn start_get(
        &self,
        path_and_query: &str,
        key: Option<&SecretString>,
        window: Option<Instant>,
    ) -> Result<Attempt> {
        if interrupt_requested() {
            return Err(interrupted());
        }
        let now = Instant::now();
        // What is left of a lookup window bounds the attempt; without one the default does.
        let deadline = match window {
            Some(window) if window <= now => return fail(Exit::Api, LOOKUP_LIMIT_REACHED),
            Some(window) => window.min(now + GET_TIMEOUT),
            None => now + GET_TIMEOUT,
        };
        let outgoing = Outgoing {
            method: Method::GET,
            uri: self.uri(path_and_query)?,
            headers: self.base_headers(key)?,
            body: None,
            sent: Arc::default(),
            deadline: Some(deadline),
        };
        match self.pooled_agent() {
            Ok(agent) => Self::perform(
                Connection::Pooled(agent),
                outgoing,
                MAX_GET_BODY_BYTES,
                deadline,
            ),
            Err(message) => Ok(Attempt::Failed {
                retryable: false,
                message,
            }),
        }
    }

    /// `fetch`, with any non-2xx status turned into `Exit::Api` (status only, never the body).
    /// A body that is not UTF-8 is refused too: repaired, it could parse as different data.
    pub fn get(&self, path_and_query: &str, options: GetOptions) -> Result<String> {
        let response = self.fetch(path_and_query, options)?;
        if !http_success(response.status) {
            return fail(
                Exit::Api,
                format!("GET {path_and_query}: HTTP {}", response.status),
            );
        }
        String::from_utf8(response.body).map_err(|_| {
            Error::new(
                Exit::Api,
                format!("GET {path_and_query}: the response is not UTF-8 text"),
            )
        })
    }

    /// One public metadata request within the probe's budget, without retries or backoff.
    pub fn health_get(&self, path: &str, deadline: Instant) -> Result<HttpResponse> {
        let response = self.health_request(path, None, deadline)?;
        if let Some(error) = response.error {
            return Err(error);
        }
        let status = response
            .status
            .ok_or_else(|| Error::new(Exit::Api, "metadata response has no HTTP status"))?;
        Ok(HttpResponse {
            status,
            body: response.body,
        })
    }

    /// Err means no transfer was started. Once started the probe may have been billed.
    pub fn health_post(&self, body: String, deadline: Instant) -> Result<HealthResponse> {
        self.health_request("/chat/completions", Some(body), deadline)
    }

    fn health_request(
        &self,
        path: &str,
        body: Option<String>,
        deadline: Instant,
    ) -> Result<HealthResponse> {
        let deadline = deadline.min(Instant::now() + self.total_limit());
        if interrupt_requested() {
            return Err(interrupted());
        }
        if Instant::now() >= deadline {
            return fail(Exit::Api, "provider health deadline expired before sending");
        }
        let (method, auth, mut limit) = if body.is_some() {
            (Method::POST, Auth::Inference, MAX_ERROR_BODY_BYTES)
        } else {
            (Method::GET, Auth::None, MAX_GET_BODY_BYTES)
        };
        if let Err(cause) = &self.proxy {
            return fail(Exit::Config, cause.clone());
        }
        let mut headers = self.base_headers(self.key_for(auth)?)?;
        if let Some(ua) = std::env::var("USER_AGENT").ok().filter(|ua| !ua.is_empty()) {
            headers.insert(ureq::http::header::USER_AGENT, header_value(&ua)?);
        }
        headers.insert(ACCEPT, JSON_TYPE);
        if method == Method::POST {
            headers.insert(CONTENT_TYPE, JSON_TYPE);
            headers.insert(METADATA_HEADER, HeaderValue::from_static("enabled"));
            headers.insert("x-openrouter-cache", HeaderValue::from_static("false"));
        }
        let outgoing = Outgoing {
            method,
            uri: self.uri(path)?,
            headers,
            body: body.map(String::into_bytes),
            sent: Arc::default(),
            deadline: Some(deadline),
        };
        // A fresh connection prevents even the HTTP library's replay of a stale pooled GET.
        let agent = self
            .own_agent()
            .map_err(|cause| Error::new(Exit::Api, cause))?;
        let transfer = Transfer::start(Connection::Own(agent), outgoing)
            .map_err(|_| Error::new(Exit::Api, "could not start provider health transfer"))?;
        let mut response = HealthResponse::default();
        loop {
            if interrupt_requested() {
                response.error = Some(interrupted());
                break;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                response.timed_out = true;
                response.error = Some(Error::new(Exit::Api, "provider health deadline expired"));
                break;
            }
            match transfer.next(remaining.min(TICK)) {
                None => {}
                Some(Event::Head {
                    status,
                    generation_id,
                    cache_status,
                    retry_after,
                    ..
                }) => {
                    response.status = Some(status);
                    response.generation_id = generation_id;
                    response.cache_status = cache_status;
                    response.retry_after = retry_after;
                    if !http_success(status) {
                        limit = limit.min(MAX_ERROR_BODY_BYTES);
                    }
                }
                Some(Event::Body(chunk)) => {
                    if chunk.len() > limit - response.body.len() {
                        response.error = Some(Error::new(
                            Exit::Api,
                            "provider health response exceeds size limit",
                        ));
                        break;
                    }
                    response.body.extend_from_slice(&chunk);
                }
                Some(Event::Done) => break,
                Some(Event::Failed { timed_out, .. }) => {
                    response.timed_out = timed_out;
                    response.error = Some(Error::new(
                        Exit::Api,
                        if timed_out {
                            "provider health transfer timed out"
                        } else {
                            "provider health transfer failed"
                        },
                    ));
                    break;
                }
            }
        }
        Ok(response)
    }

    /// POST `base_url + path` with a JSON body, reading a bounded JSON response. One attempt
    /// only: the login exchange code is single-use, so a retry after an ambiguous failure
    /// could never succeed and would hide the first error. Returns the body for 2xx;
    /// `Exit::Api` otherwise, with the status and never the body. The body may hold a key, so
    /// it is wiped when released.
    pub fn post_json(&self, path: &str, body: String, auth: Auth) -> Result<Zeroizing<String>> {
        let key = self.key_for(auth)?;
        if interrupt_requested() {
            return Err(interrupted());
        }
        let mut headers = self.base_headers(key)?;
        headers.insert(CONTENT_TYPE, JSON_TYPE);
        headers.insert(ACCEPT, JSON_TYPE);
        let outgoing = Outgoing {
            method: Method::POST,
            uri: self.uri(path)?,
            headers,
            body: Some(body.into_bytes()),
            sent: Arc::default(),
            deadline: None,
        };
        let deadline = Instant::now() + GET_TIMEOUT;
        let agent = self
            .own_agent()
            .map_err(|cause| Error::new(Exit::Api, format!("POST {path}: {cause}")))?;
        let attempt = Self::perform(
            Connection::Own(agent),
            outgoing,
            MAX_JSON_POST_BODY_BYTES,
            deadline,
        )?;
        if interrupt_requested() {
            if let Attempt::Complete { mut body, .. } = attempt {
                body.zeroize();
            }
            return Err(interrupted());
        }
        match attempt {
            Attempt::TooLarge { .. } => fail(
                Exit::Api,
                format!("POST {path}: response larger than {MAX_JSON_POST_BODY_BYTES} bytes"),
            ),
            Attempt::Failed { message, .. } => fail(Exit::Api, format!("POST {path}: {message}")),
            Attempt::Complete {
                status, mut body, ..
            } if !http_success(status) => {
                body.zeroize();
                fail(Exit::Api, format!("POST {path}: HTTP {status}"))
            }
            Attempt::Complete { body, .. } => match String::from_utf8(body) {
                Ok(text) => Ok(Zeroizing::new(text)),
                Err(error) => {
                    error.into_bytes().zeroize();
                    fail(Exit::Api, format!("POST {path}: the response is not text"))
                }
            },
        }
    }

    /// POST `base_url + path` with a JSON body and the inference key, streaming the response.
    /// Never retried: it always opens its own connection. Applies the idle limit (time since
    /// the last byte sent or received) and the total limit.
    pub fn post_stream(
        &self,
        path: &str,
        body: Vec<u8>,
        handler: &mut dyn StreamHandler,
    ) -> StreamResult {
        let mut result = StreamResult::default();
        // Checked before the request can leave: a call stopped this early is never billed.
        if interrupt_requested() {
            result.interrupted = true;
            return result;
        }
        let sent = Arc::new(AtomicU64::new(0));
        let started = Instant::now();
        let transfer = self.stream_request(path, body, &sent).and_then(|outgoing| {
            let agent = self
                .own_agent()
                .map_err(|cause| Error::new(Exit::Api, cause))?;
            Transfer::start(Connection::Own(agent), outgoing).map_err(|error| {
                let cause = os_message(&error);
                Error::new(Exit::Api, format!("could not start the transfer: {cause}"))
            })
        });
        let transfer = match transfer {
            Ok(transfer) => transfer,
            Err(error) => {
                result.transport_error = error.message;
                return result;
            }
        };
        let mut run = StreamRun {
            handler,
            result: &mut result,
            activity: ActivityClock::new(
                started,
                Duration::from_secs(u64::from(self.config.idle_timeout_seconds)),
            ),
            total_deadline: started + self.total_limit(),
            sent,
            received: 0,
        };
        run.drive(&transfer);
        result
    }

    fn stream_request(&self, path: &str, body: Vec<u8>, sent: &Arc<AtomicU64>) -> Result<Outgoing> {
        let key = self.key_for(Auth::Inference)?;
        let mut headers = self.base_headers(key)?;
        headers.insert(CONTENT_TYPE, JSON_TYPE);
        headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
        headers.insert(METADATA_HEADER, HeaderValue::from_static("enabled"));
        Ok(Outgoing {
            method: Method::POST,
            uri: self.uri(path)?,
            headers,
            body: Some(body),
            sent: Arc::clone(sent),
            deadline: None,
        })
    }
}

/// True when the response is an event stream this client will hand to the handler: a 2xx
/// status with exactly one Content-Type whose media type is `text/event-stream`.
fn is_event_stream(status: u16, headers: &HeaderMap) -> bool {
    let mut types = headers.get_all(CONTENT_TYPE).iter();
    let (Some(only), None) = (types.next(), types.next()) else {
        return false;
    };
    let media_type = only
        .as_bytes()
        .split(|byte| *byte == b';')
        .next()
        .unwrap_or_default();
    http_success(status)
        && media_type
            .trim_ascii()
            .eq_ignore_ascii_case(b"text/event-stream")
}

struct StreamRun<'a> {
    handler: &'a mut dyn StreamHandler,
    result: &'a mut StreamResult,
    activity: ActivityClock,
    total_deadline: Instant,
    sent: Arc<AtomicU64>,
    received: usize,
}

impl StreamRun<'_> {
    /// True when the transfer must stop; the reason is then recorded in the result.
    fn must_stop(&mut self) -> bool {
        if interrupt_requested() {
            self.result.interrupted = true;
            return true;
        }
        let now = Instant::now();
        self.activity
            .uploaded(self.sent.load(Ordering::Relaxed), now);
        if self.activity.idle(now) {
            self.result.idle_timeout = true;
            return true;
        }
        if now >= self.total_deadline {
            self.result.total_timeout = true;
            return true;
        }
        self.handler.on_progress(
            now,
            TransferProgress {
                status: self.result.status,
                event_stream: self.result.event_stream,
                received: self.received,
                // The idle clock starts before any I/O has taken place.
                last_activity: (self.activity.uploaded > 0 || self.result.status != 0)
                    .then_some(self.activity.last),
            },
        );
        !self.may_continue()
    }

    fn may_continue(&mut self) -> bool {
        if self.handler.should_continue() {
            return true;
        }
        self.result.transport_error = "stream processing stopped".to_owned();
        false
    }

    /// Returning early stops listening to the transfer; dropping it then closes its connection.
    fn drive(&mut self, transfer: &Transfer) {
        loop {
            if self.must_stop() {
                return;
            }
            match transfer.next(TICK) {
                None => {}
                Some(Event::Head {
                    status,
                    event_stream,
                    generation_id,
                    ..
                }) => {
                    self.activity.received(Instant::now());
                    self.result.status = status;
                    self.result.event_stream = event_stream;
                    if let Some(id) = generation_id {
                        self.handler.on_generation_id(&id);
                    }
                    if !self.may_continue() {
                        return;
                    }
                }
                Some(Event::Body(chunk)) => {
                    if !self.accept_chunk(&chunk) {
                        return;
                    }
                }
                Some(Event::Done) => return,
                Some(Event::Failed { message, .. }) => {
                    self.result.transport_error = message;
                    return;
                }
            }
        }
    }

    fn accept_chunk(&mut self, chunk: &[u8]) -> bool {
        self.activity.received(Instant::now());
        if chunk.len() > MAX_GET_BODY_BYTES - self.received {
            self.result.transport_error = "stream response exceeds 64 MiB".to_owned();
            return false;
        }
        self.received += chunk.len();
        if self.result.event_stream {
            self.handler.on_body_bytes(chunk);
        } else {
            if chunk.len() > MAX_ERROR_BODY_BYTES - self.result.error_body.len() {
                self.result.transport_error = "non-stream response exceeds 1 MiB".to_owned();
                return false;
            }
            self.result.error_body.extend_from_slice(chunk);
        }
        self.may_continue()
    }
}

#[cfg(test)]
mod tests;
