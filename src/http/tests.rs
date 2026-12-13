use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::*;
use crate::signals::set_interrupt_for_test;
use crate::sse::{ChatStream, SseParser};

const EVENT: &[u8] = b"data: [DONE]\n\n";
const USER_AGENT_LINE: &str =
    "user-agent: Mozilla/5.0 (X11; Linux x86_64; rv:160.0) Gecko/20100101 Firefox/160.0\r\n";
const ONE_MIB: usize = 1 << 20;
const SIXTY_FOUR_MIB: usize = 64 << 20;
const SERVER_SLICE: Duration = Duration::from_millis(5);
const REQUEST_READ_TIMEOUT: Duration = Duration::from_millis(200);
const SLOW_REPLY: Duration = Duration::from_millis(2_500);
const LOOKUP_WINDOW: Duration = Duration::from_secs(2);
const LOOKUP_LIMIT: Duration = Duration::from_secs(4);

fn config_for(port: u16) -> Config {
    Config {
        base_url: format!("http://127.0.0.1:{port}"),
        idle_timeout_seconds: 5,
        total_timeout_seconds: 5,
        ..Config::default()
    }
}

fn client(config: &Config) -> Http<'_> {
    Http::new(
        config,
        HttpKeys {
            inference: SecretString::new("test-key".to_owned()),
            management: SecretString::default(),
        },
    )
}

fn listen() -> (TcpListener, u16) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
    listener
        .set_nonblocking(true)
        .expect("nonblocking listener");
    let port = listener.local_addr().expect("local address").port();
    (listener, port)
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A response that closes its connection.
fn response(status: u16, content_type: &str, body: &[u8], extra: &str) -> Vec<u8> {
    let mut wire = format!(
        "HTTP/1.1 {status} Test\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{extra}\
         Connection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    wire.extend_from_slice(body);
    wire
}

/// A complete response that leaves the connection open.
fn persistent_response(status: u16, content_type: &str, body: &[u8]) -> Vec<u8> {
    let mut wire = format!(
        "HTTP/1.1 {status} Test\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    wire.extend_from_slice(body);
    wire
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Where a header field starts in a request head. Field names are sent in lowercase, and a
/// server has to accept them in any case.
fn find_field(head: &[u8], name: &[u8]) -> Option<usize> {
    head.windows(name.len())
        .position(|window| window.eq_ignore_ascii_case(name))
}

/// True when the request carries the header field `name` (lowercase, without the colon).
fn has_field(request: &str, name: &str) -> bool {
    request.lines().any(|line| {
        line.split_once(':')
            .is_some_and(|(field, _)| field.eq_ignore_ascii_case(name))
    })
}

/// The Content-Length a request head announces, if it announces a readable one.
fn content_length(head: &[u8]) -> Option<usize> {
    const FIELD: &[u8] = b"content-length: ";
    let start = find_field(head, FIELD)? + FIELD.len();
    let digits: Vec<u8> = head[start..]
        .iter()
        .copied()
        .take_while(u8::is_ascii_digit)
        .collect();
    std::str::from_utf8(&digits).ok()?.parse().ok()
}

struct Reply {
    bytes: Vec<u8>,
    delay: Duration,
}

impl Reply {
    fn now(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            delay: Duration::ZERO,
        }
    }

    fn after(bytes: Vec<u8>, delay: Duration) -> Self {
        Self { bytes, delay }
    }
}

/// Answers one connection per reply, in order, then closes it. Raw responses make
/// informational headers and trailers independent of a server library.
struct Server {
    port: u16,
    stop: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<Vec<u8>>>>,
    worker: Option<JoinHandle<()>>,
}

impl Server {
    fn new(replies: Vec<Reply>) -> Self {
        let (listener, port) = listen();
        let stop = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let worker = {
            let stop = Arc::clone(&stop);
            let requests = Arc::clone(&requests);
            std::thread::spawn(move || serve(&listener, replies, &stop, &requests))
        };
        Self {
            port,
            stop,
            requests,
            worker: Some(worker),
        }
    }

    fn config(&self) -> Config {
        config_for(self.port)
    }

    fn requests(&self) -> Vec<String> {
        let requests = self.requests.lock().unwrap_or_else(PoisonError::into_inner);
        requests.iter().map(|request| text(request)).collect()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn accept(listener: &TcpListener, stop: &AtomicBool) -> Option<TcpStream> {
    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => return stream.set_nonblocking(false).ok().map(|()| stream),
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(SERVER_SLICE);
            }
            Err(_) => return None,
        }
    }
    None
}

/// Reads one request: its head, then as many body bytes as its Content-Length names, giving up
/// when the client goes quiet.
fn receive_request(stream: &mut TcpStream) -> Vec<u8> {
    let _ = stream.set_read_timeout(Some(REQUEST_READ_TIMEOUT));
    let mut request = Vec::new();
    let mut buffer = [0_u8; 4096];
    let mut expected = None;
    while expected.is_none_or(|expected| request.len() < expected) {
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(count) => request.extend_from_slice(&buffer[..count]),
        }
        if let Some(end) = find(&request, b"\r\n\r\n") {
            let head = &request[..end + 4];
            expected = Some(head.len() + content_length(head).unwrap_or(0));
        }
    }
    request
}

fn serve(
    listener: &TcpListener,
    replies: Vec<Reply>,
    stop: &AtomicBool,
    requests: &Mutex<Vec<Vec<u8>>>,
) {
    for reply in replies {
        let Some(mut stream) = accept(listener, stop) else {
            return;
        };
        let request = receive_request(&mut stream);
        requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request);
        let until = Instant::now() + reply.delay;
        while Instant::now() < until {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(SERVER_SLICE);
        }
        let _ = stream.write_all(&reply.bytes);
    }
    // The listener stays open, as a real server's would, until the test is done.
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(SERVER_SLICE);
    }
}

#[derive(Debug, Clone)]
struct Exchange {
    /// Order of acceptance, starting at 0.
    connection: usize,
    request: String,
}

/// Keeps every accepted connection open and answers each request on the connection it arrived
/// on, so a test can tell which requests shared one. A request announcing
/// "Expect: 100-continue" is answered when its headers end, before any body: the reply that
/// would make a client send a POST a second time.
struct PersistentServer {
    port: u16,
    stop: Arc<AtomicBool>,
    exchanges: Arc<Mutex<Vec<Exchange>>>,
    worker: Option<JoinHandle<()>>,
}

struct Connection {
    stream: TcpStream,
    number: usize,
    pending: Vec<u8>,
    open: bool,
}

/// Bytes of the first complete request in `pending`, if one has arrived.
fn request_length(pending: &[u8]) -> Option<usize> {
    let head = find(pending, b"\r\n\r\n")? + 4;
    let headers = &pending[..head];
    if find_field(headers, b"expect: 100-continue").is_some() {
        return Some(head);
    }
    let Some(body) = content_length(headers) else {
        return Some(head);
    };
    (pending.len() >= head + body).then_some(head + body)
}

impl PersistentServer {
    fn new(reply: Vec<u8>) -> Self {
        let (listener, port) = listen();
        let stop = Arc::new(AtomicBool::new(false));
        let exchanges = Arc::new(Mutex::new(Vec::new()));
        let worker = {
            let stop = Arc::clone(&stop);
            let exchanges = Arc::clone(&exchanges);
            std::thread::spawn(move || serve_persistent(&listener, &reply, &stop, &exchanges))
        };
        Self {
            port,
            stop,
            exchanges,
            worker: Some(worker),
        }
    }

    fn config(&self) -> Config {
        config_for(self.port)
    }

    fn exchanges(&self) -> Vec<Exchange> {
        self.exchanges
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Drop for PersistentServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Reads what has arrived on one connection and answers every complete request in it. True
/// when anything happened.
fn answer(connection: &mut Connection, reply: &[u8], exchanges: &Mutex<Vec<Exchange>>) -> bool {
    let mut buffer = vec![0_u8; 65_536];
    let mut active = false;
    loop {
        match connection.stream.read(&mut buffer) {
            Ok(0) => {
                connection.open = false;
                return true;
            }
            Ok(count) => {
                connection.pending.extend_from_slice(&buffer[..count]);
                active = true;
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => break,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => {
                connection.open = false;
                return true;
            }
        }
    }
    while let Some(length) = request_length(&connection.pending) {
        let request = connection.pending.drain(..length).collect::<Vec<u8>>();
        exchanges
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Exchange {
                connection: connection.number,
                request: text(&request),
            });
        let sent = connection
            .stream
            .set_nonblocking(false)
            .and_then(|()| connection.stream.write_all(reply))
            .and_then(|()| connection.stream.set_nonblocking(true));
        if sent.is_err() {
            connection.open = false;
            return true;
        }
    }
    active
}

fn serve_persistent(
    listener: &TcpListener,
    reply: &[u8],
    stop: &AtomicBool,
    exchanges: &Mutex<Vec<Exchange>>,
) {
    let mut connections: Vec<Connection> = Vec::new();
    let mut accepted = 0;
    while !stop.load(Ordering::Relaxed) {
        let mut active = false;
        for connection in &mut connections {
            active |= answer(connection, reply, exchanges);
        }
        connections.retain(|connection| connection.open);
        match listener.accept() {
            Ok((stream, _)) => {
                if stream.set_nonblocking(true).is_ok() {
                    connections.push(Connection {
                        stream,
                        number: accepted,
                        pending: Vec::new(),
                        open: true,
                    });
                    accepted += 1;
                }
                active = true;
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {}
            Err(_) => return,
        }
        if !active {
            std::thread::sleep(SERVER_SLICE);
        }
    }
}

/// Records what a streamed call reports; optionally stops the call once a body has arrived.
#[derive(Default)]
struct Recorder {
    generation: Option<String>,
    /// The generation id known when each piece of the body arrived.
    generation_at_body: Vec<Option<String>>,
    body: Vec<u8>,
    stop_after_body: bool,
    progress_calls: usize,
    progress: TransferProgress,
}

impl StreamHandler for Recorder {
    fn on_generation_id(&mut self, id: &str) {
        self.generation = Some(id.to_owned());
    }

    fn on_body_bytes(&mut self, bytes: &[u8]) {
        self.generation_at_body.push(self.generation.clone());
        self.body.extend_from_slice(bytes);
    }

    fn should_continue(&mut self) -> bool {
        !(self.stop_after_body && !self.body.is_empty())
    }

    fn on_progress(&mut self, _now: Instant, transfer: TransferProgress) {
        self.progress_calls += 1;
        self.progress = transfer;
    }
}

/// Counts body bytes without keeping them, for responses too large to hold twice.
#[derive(Default)]
struct Counter {
    received: usize,
}

impl StreamHandler for Counter {
    fn on_generation_id(&mut self, _id: &str) {}

    fn on_body_bytes(&mut self, bytes: &[u8]) {
        self.received += bytes.len();
    }

    fn should_continue(&mut self) -> bool {
        true
    }

    fn on_progress(&mut self, _: Instant, _: TransferProgress) {}
}

/// Feeds the body through the event-stream parser and the chat interpreter, and asks to stop
/// at the first payload either one rejects.
#[derive(Default)]
struct ChatHandler {
    parser: SseParser,
    chat: ChatStream,
    failed: bool,
}

impl StreamHandler for ChatHandler {
    fn on_generation_id(&mut self, _id: &str) {}

    fn on_body_bytes(&mut self, bytes: &[u8]) {
        let mut payloads = Vec::new();
        if self.parser.feed(bytes, &mut payloads).is_err() {
            self.failed = true;
            return;
        }
        self.failed = payloads
            .iter()
            .any(|payload| self.chat.on_data(payload).is_err());
    }

    fn should_continue(&mut self) -> bool {
        !self.failed
    }

    fn on_progress(&mut self, _: Instant, _: TransferProgress) {}
}

#[test]
fn only_successful_exact_event_stream_media_types_reach_the_body_callback() {
    for (status, content_type) in [
        (400, "text/event-stream"),
        (429, "application/json"),
        (200, "text/event-stream-evil"),
        (200, "application/json"),
    ] {
        let server = Server::new(vec![Reply::now(response(status, content_type, EVENT, ""))]);
        let config = server.config();
        let http = client(&config);
        let mut handler = Recorder::default();
        let result = http.post_stream("/chat", b"{}".to_vec(), &mut handler);
        assert!(!result.event_stream, "{status} {content_type}");
        assert_eq!(handler.progress.status, status);
        assert!(!handler.progress.event_stream);
        assert!(handler.body.is_empty(), "{status} {content_type}");
        assert_eq!(result.error_body, EVENT, "{status} {content_type}");
    }
}

#[test]
fn informational_headers_and_trailers_cannot_replace_final_response_metadata() {
    let mut wire = b"HTTP/1.1 103 Early Hints\r\nX-Generation-Id: gen-early\r\n\
        Content-Type: application/json\r\n\r\nHTTP/1.1 200 OK\r\n\
        Content-Type: text/event-stream; charset=utf-8\r\nX-Generation-Id: gen-final\r\n\
        Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
        .to_vec();
    wire.extend_from_slice(format!("{:x}\r\n", EVENT.len()).as_bytes());
    wire.extend_from_slice(EVENT);
    wire.extend_from_slice(
        b"\r\n0\r\nContent-Type: application/json\r\nX-Generation-Id: gen-trailer\r\n\r\n",
    );
    let server = Server::new(vec![Reply::now(wire)]);
    let config = server.config();
    let http = client(&config);
    let mut handler = Recorder::default();
    let result = http.post_stream("/chat", b"{}".to_vec(), &mut handler);
    assert_eq!(result.transport_error, "");
    assert!(result.event_stream);
    assert_eq!(handler.generation.as_deref(), Some("gen-final"));
    assert_eq!(handler.progress.status, 200);
    assert!(handler.progress.event_stream);
    assert_eq!(handler.progress.received, EVENT.len());
    assert!(handler.progress.last_activity.is_some());
    assert!(!handler.generation_at_body.is_empty());
    assert!(
        handler
            .generation_at_body
            .iter()
            .all(|seen| seen.as_deref() == Some("gen-final")),
        "{:?}",
        handler.generation_at_body
    );
    assert_eq!(handler.body, EVENT);
}

#[test]
fn final_headers_publish_recovery_identifiers_even_when_the_body_never_arrives() {
    let server = Server::new(vec![Reply::now(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 100\r\n\
          X-Generation-Id: gen-recover\r\n\r\n"
            .to_vec(),
    )]);
    let config = server.config();
    let http = client(&config);
    let mut handler = Recorder::default();
    let result = http.post_stream("/chat", b"{}".to_vec(), &mut handler);
    assert_eq!(handler.generation.as_deref(), Some("gen-recover"));
    assert_eq!(handler.progress.status, 200);
    assert!(handler.progress.event_stream);
    assert_eq!(handler.progress.received, 0);
    assert!(handler.progress.last_activity.is_some());
    assert!(!result.transport_error.is_empty());
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn invalid_recovery_identifiers_are_not_published() {
    let server = Server::new(vec![Reply::now(response(
        200,
        "text/event-stream",
        EVENT,
        "X-Generation-Id: private text with spaces\r\n",
    ))]);
    let config = server.config();
    let http = client(&config);
    let mut handler = Recorder::default();
    let result = http.post_stream("/chat", b"{}".to_vec(), &mut handler);
    assert_eq!(result.transport_error, "");
    assert_eq!(handler.generation, None);
    assert_eq!(handler.body.len(), EVENT.len());
}

#[test]
fn malformed_json_aborts_a_stream_through_its_continuation_check() {
    let server = Server::new(vec![Reply::now(response(
        200,
        "text/event-stream",
        b"data: {bad json}\n\n",
        "",
    ))]);
    let config = server.config();
    let http = client(&config);
    let mut handler = ChatHandler::default();
    let result = http.post_stream("/chat", b"{}".to_vec(), &mut handler);
    assert!(handler.failed);
    assert!(!result.transport_error.is_empty());
    assert_eq!(handler.chat.outcome().text, "");
}

#[test]
fn progress_reports_do_not_disturb_a_response() {
    let server = Server::new(vec![Reply::now(response(
        200,
        "text/event-stream",
        EVENT,
        "",
    ))]);
    let config = server.config();
    let http = client(&config);
    let mut handler = Recorder::default();
    let result = http.post_stream("/chat", b"{}".to_vec(), &mut handler);
    assert_eq!(result.transport_error, "");
    assert!(handler.progress_calls > 0);
    assert_eq!(handler.body, EVENT);
}

#[test]
fn the_continuation_check_may_stop_a_transfer_with_a_local_error() {
    let server = Server::new(vec![Reply::now(response(
        200,
        "text/event-stream",
        EVENT,
        "",
    ))]);
    let config = server.config();
    let http = client(&config);
    let mut handler = Recorder {
        stop_after_body: true,
        ..Recorder::default()
    };
    let result = http.post_stream("/chat", b"{}".to_vec(), &mut handler);
    assert!(!handler.body.is_empty());
    assert!(!result.transport_error.is_empty());
    assert!(
        !result.transport_error.contains("private"),
        "{}",
        result.transport_error
    );
}

#[test]
fn non_stream_bodies_and_total_streamed_bytes_have_enforced_limits() {
    for (limit, content_type) in [
        (ONE_MIB, "application/json"),
        (SIXTY_FOUR_MIB, "text/event-stream"),
    ] {
        let body = vec![b'a'; limit + 1];
        let server = Server::new(vec![Reply::now(response(200, content_type, &body, ""))]);
        drop(body);
        let config = server.config();
        let http = client(&config);
        let mut handler = Counter::default();
        let result = http.post_stream("/chat", b"{}".to_vec(), &mut handler);
        assert!(!result.transport_error.is_empty(), "{content_type}");
        assert!(handler.received <= limit, "{content_type}");
        assert!(result.error_body.len() <= limit, "{content_type}");
    }
}

fn lookup_within_window(replies: Vec<Reply>) -> Result<HttpResponse> {
    let server = Server::new(replies);
    let config = server.config();
    let http = client(&config);
    let started = Instant::now();
    let result = http.fetch(
        "/generation",
        GetOptions {
            auth: Auth::None,
            retry_404_for: LOOKUP_WINDOW,
        },
    );
    let elapsed = started.elapsed();
    assert!(elapsed < LOOKUP_LIMIT, "{elapsed:?}");
    result
}

#[test]
fn lookup_window_bounds_the_first_transfer() {
    let slow = Reply::after(response(200, "application/json", b"{}", ""), SLOW_REPLY);
    let result = lookup_within_window(vec![slow]);
    assert!(result.is_err(), "{result:?}");
}

#[test]
fn lookup_window_retry_after_wait_preserves_the_completed_response() {
    let response = lookup_within_window(vec![Reply::now(response(
        404,
        "application/json",
        b"last",
        "Retry-After: 60\r\n",
    ))])
    .expect("the last complete response");
    assert_eq!(response.status, 404);
    assert_eq!(response.body, b"last");
}

#[test]
fn lookup_window_timed_out_retry_preserves_the_completed_response() {
    let response = lookup_within_window(vec![
        Reply::now(response(404, "application/json", b"last", "")),
        Reply::after(response(200, "application/json", b"{}", ""), SLOW_REPLY),
    ])
    .expect("the last complete response");
    assert_eq!(response.status, 404);
    assert_eq!(response.body, b"last");
}

#[test]
fn both_post_forms_are_never_retried_and_use_the_exact_user_agent() {
    let failure = || {
        Server::new(vec![Reply::now(response(
            503,
            "application/json",
            br#"{"error":{"message":"private prompt"}}"#,
            "",
        ))])
    };
    let check_requests = |server: &Server| {
        let requests = server.requests();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].contains(USER_AGENT_LINE), "{}", requests[0]);
    };

    let server = failure();
    let config = server.config();
    let result = client(&config).post_stream("/chat", b"{}".to_vec(), &mut Recorder::default());
    assert_eq!(result.status, 503);
    check_requests(&server);
    drop(server);

    let server = failure();
    let config = server.config();
    let error = client(&config)
        .post_json("/keys", "{}".to_owned(), Auth::None)
        .expect_err("503 is an error");
    assert!(!error.message.contains("private"), "{}", error.message);
    assert_eq!(error.message, "POST /keys: HTTP 503");
    check_requests(&server);
}

#[test]
fn get_error_bodies_are_bounded_and_never_copied_into_diagnostic_text() {
    let body = vec![b'x'; ONE_MIB + 1];
    let server = Server::new(vec![Reply::now(response(
        400,
        "application/json",
        &body,
        "",
    ))]);
    let config = server.config();
    let http = client(&config);
    let error = http
        .get("/models", GetOptions::with_auth(Auth::None))
        .expect_err("too large");
    assert!(error.message.contains("1048576"), "{}", error.message);
    assert!(!error.message.contains("xxxx"), "{}", error.message);
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].contains(USER_AGENT_LINE), "{}", requests[0]);
}

#[test]
fn a_get_is_sent_again_after_a_dropped_connection() {
    let server = Server::new(vec![
        Reply::now(Vec::new()),
        Reply::now(response(200, "application/json", b"{}", "")),
    ]);
    let config = server.config();
    let http = client(&config);
    let body = http
        .get("/models", GetOptions::with_auth(Auth::None))
        .expect("second try");
    assert_eq!(body, "{}");
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn a_get_is_not_sent_again_after_a_reply_that_is_not_http() {
    let server = Server::new(vec![
        Reply::now(b"this is not an HTTP response\r\n\r\n".to_vec()),
        Reply::now(response(200, "application/json", b"{}", "")),
    ]);
    let config = server.config();
    let http = client(&config);
    http.get("/models", GetOptions::with_auth(Auth::None))
        .expect_err("malformed");
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn get_requests_on_one_client_share_a_connection() {
    let server = PersistentServer::new(persistent_response(200, "application/json", b"{}"));
    let config = server.config();
    let http = client(&config);
    http.fetch("/first", GetOptions::with_auth(Auth::None))
        .expect("first");
    http.fetch("/second", GetOptions::with_auth(Auth::None))
        .expect("second");
    let exchanges = server.exchanges();
    assert_eq!(exchanges.len(), 2);
    assert_eq!(exchanges[0].connection, exchanges[1].connection);
}

#[test]
fn a_post_opens_its_own_connection_and_a_later_get_opens_no_third_one() {
    for stream in [true, false] {
        let server = PersistentServer::new(persistent_response(200, "application/json", b"{}"));
        let config = server.config();
        let http = client(&config);
        http.fetch("/before", GetOptions::with_auth(Auth::None))
            .expect("before");
        if stream {
            let result = http.post_stream("/chat", b"{}".to_vec(), &mut Recorder::default());
            assert_eq!(result.status, 200);
            assert_eq!(result.transport_error, "");
        } else {
            http.post_json("/keys", "{}".to_owned(), Auth::None)
                .expect("JSON POST");
        }
        http.fetch("/after", GetOptions::with_auth(Auth::None))
            .expect("after");
        let exchanges = server.exchanges();
        assert_eq!(exchanges.len(), 3, "stream {stream}: {exchanges:?}");
        assert!(exchanges[1].request.starts_with("POST "));
        assert_ne!(exchanges[1].connection, exchanges[0].connection);
        assert!(exchanges[2].request.starts_with("GET /after "));
        assert!(!has_field(&exchanges[2].request, "content-length"));
        assert!(
            exchanges[2].connection < 2,
            "stream {stream}: {exchanges:?}"
        );
    }
}

#[test]
fn a_large_post_is_sent_once_without_an_expect_header_when_the_server_answers_417() {
    let body = vec![b'x'; ONE_MIB + 1];
    for stream in [true, false] {
        let server = PersistentServer::new(persistent_response(417, "application/json", b"{}"));
        let config = server.config();
        let http = client(&config);
        if stream {
            let result = http.post_stream("/chat", body.clone(), &mut Recorder::default());
            assert_eq!(result.status, 417);
            assert_eq!(result.transport_error, "");
        } else {
            let text = String::from_utf8(body.clone()).expect("ASCII body");
            let error = http
                .post_json("/keys", text, Auth::None)
                .expect_err("417 is an error");
            assert!(error.message.contains("417"), "{}", error.message);
        }
        let exchanges = server.exchanges();
        assert_eq!(exchanges.len(), 1, "stream {stream}");
        assert!(!has_field(&exchanges[0].request, "expect"));
        assert!(exchanges[0].request.len() > body.len());
    }
}

#[test]
fn each_request_on_the_shared_client_starts_from_clean_options() {
    let server = PersistentServer::new(persistent_response(200, "text/event-stream", EVENT));
    let config = server.config();
    let http = client(&config);
    http.fetch("/keyed", GetOptions::with_auth(Auth::Inference))
        .expect("keyed");
    http.fetch("/public", GetOptions::with_auth(Auth::None))
        .expect("public");
    // The stream stops itself once its body has arrived, so the server has seen the request.
    let mut handler = Recorder {
        stop_after_body: true,
        ..Recorder::default()
    };
    let aborted = http.post_stream("/chat", b"{}".to_vec(), &mut handler);
    assert!(!handler.body.is_empty());
    assert!(!aborted.transport_error.is_empty());
    http.fetch("/after", GetOptions::with_auth(Auth::None))
        .expect("after");
    let exchanges = server.exchanges();
    assert_eq!(exchanges.len(), 4, "{exchanges:?}");
    assert!(
        exchanges[0]
            .request
            .contains("authorization: Bearer test-key\r\n")
    );
    assert!(!has_field(&exchanges[1].request, "authorization"));
    assert!(exchanges[2].request.starts_with("POST /chat "));
    assert!(exchanges[3].request.starts_with("GET /after "));
    assert!(!has_field(&exchanges[3].request, "authorization"));
    assert!(!exchanges[3].request.contains("text/event-stream"));
    assert!(!has_field(&exchanges[3].request, "content-length"));
}

#[test]
fn the_idle_clock_counts_received_bytes_and_upload_progress_not_a_repeated_total() {
    let start = Instant::now();
    let at = |seconds: u64| start + Duration::from_secs(seconds);
    let mut clock = ActivityClock::new(start, Duration::from_secs(10));
    assert!(!clock.idle(at(10)));
    assert!(clock.idle(at(11)));
    clock.uploaded(100, at(8));
    assert!(!clock.idle(at(18)));
    clock.uploaded(100, at(17));
    assert!(clock.idle(at(19)));
    clock.uploaded(101, at(19));
    assert!(!clock.idle(at(29)));
    clock.received(at(25));
    assert!(!clock.idle(at(35)));
    assert!(clock.idle(at(36)));
}

#[test]
fn an_interrupt_stops_a_stream_and_a_get_before_anything_is_sent() {
    let server = Server::new(Vec::new());
    let config = server.config();
    let http = client(&config);
    set_interrupt_for_test(true);
    let streamed = http.post_stream("/chat", b"{}".to_vec(), &mut Recorder::default());
    let fetched = http.fetch("/models", GetOptions::with_auth(Auth::None));
    set_interrupt_for_test(false);
    assert!(streamed.interrupted);
    assert_eq!(streamed.transport_error, "");
    assert_eq!(
        fetched.map_err(|error| error.code).err(),
        Some(Exit::Interrupted)
    );
    assert!(server.requests().is_empty());
}

#[test]
fn a_call_interrupted_before_it_starts_sends_nothing() {
    let (listener, port) = listen();
    let config = config_for(port);
    let http = client(&config);
    set_interrupt_for_test(true);
    let result = http.post_stream("/chat", b"{}".to_vec(), &mut Counter::default());
    set_interrupt_for_test(false);
    assert!(result.interrupted);
    std::thread::sleep(SERVER_SLICE * 20);
    let accepted = listener.accept().map(drop).map_err(|error| error.kind());
    assert_eq!(accepted, Err(ErrorKind::WouldBlock));
}

/// How long the server waited before its connection ended, or `None` when the client still
/// held it open after `patience`.
fn time_until_closed(stream: &mut TcpStream, patience: Duration) -> Option<Duration> {
    let started = Instant::now();
    stream
        .set_read_timeout(Some(patience))
        .expect("read timeout");
    let mut rest = [0_u8; 64];
    match stream.read(&mut rest) {
        Ok(0) => Some(started.elapsed()),
        Err(error) if error.kind() == ErrorKind::ConnectionReset => Some(started.elapsed()),
        _ => None,
    }
}

fn accept_with_deadline(listener: &TcpListener) -> TcpStream {
    let deadline = Instant::now() + LOOKUP_LIMIT;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false).expect("blocking stream");
                return stream;
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => {
                std::thread::sleep(SERVER_SLICE);
            }
            Err(error) => panic!("expected a connection within {LOOKUP_LIMIT:?}: {error}"),
        }
    }
}

#[test]
fn a_call_the_caller_gave_up_on_is_cut_off_while_the_client_is_still_in_use() {
    let (listener, port) = listen();
    let config = Config {
        idle_timeout_seconds: 1,
        ..config_for(port)
    };
    let http = client(&config);
    // The server reads the request and then says nothing.
    let server = std::thread::spawn(move || {
        let mut stream = accept_with_deadline(&listener);
        let request = receive_request(&mut stream);
        (request, time_until_closed(&mut stream, LOOKUP_LIMIT * 2))
    });
    let result = http.post_stream("/chat", b"{}".to_vec(), &mut Counter::default());
    assert!(result.idle_timeout, "{}", result.transport_error);
    let (request, closed_after) = server.join().expect("the server finishes");
    assert!(
        text(&request).starts_with("POST /chat "),
        "{}",
        text(&request)
    );
    // The client object outlives the call, as it does while the cost is being recorded.
    assert!(
        closed_after.is_some_and(|waited| waited < LOOKUP_WINDOW),
        "{closed_after:?}"
    );
    drop(http);
}

#[test]
fn a_lookup_the_caller_gave_up_on_is_closed_when_its_window_ends() {
    let (listener, port) = listen();
    let config = config_for(port);
    let http = client(&config);
    // The server reads the request and then says nothing.
    let server = std::thread::spawn(move || {
        let mut stream = accept_with_deadline(&listener);
        let request = receive_request(&mut stream);
        (request, time_until_closed(&mut stream, LOOKUP_LIMIT * 2))
    });
    let options = GetOptions {
        auth: Auth::None,
        retry_404_for: Duration::from_secs(1),
    };
    http.fetch("/generation?id=x", options)
        .expect_err("no reply inside the window");
    let (request, closed_after) = server.join().expect("the server finishes");
    assert!(
        text(&request).starts_with("GET /generation"),
        "{}",
        text(&request)
    );
    // Without a limit of its own the transfer would hold the shared connection for the
    // agent's whole backstop, long after the window.
    assert!(
        closed_after.is_some_and(|waited| waited < LOOKUP_WINDOW),
        "{closed_after:?}"
    );
    drop(http);
}

fn get_for_worker_test(http: &Http<'_>, deadline: Instant) -> Outgoing {
    Outgoing {
        method: Method::GET,
        uri: http.uri("/models").expect("request URI"),
        headers: HeaderMap::new(),
        body: None,
        sent: Arc::default(),
        deadline: Some(deadline),
    }
}

#[test]
fn an_expired_get_worker_sends_no_request() {
    let server = Server::new(vec![Reply::now(response(200, "text/plain", b"ok", ""))]);
    let config = server.config();
    let http = client(&config);
    let outgoing = get_for_worker_test(&http, Instant::now());
    let (sender, receiver) = sync_channel(EVENT_QUEUE);
    transfer(
        http.pooled_agent().expect("pooled agent"),
        outgoing,
        &sender,
    );
    assert!(matches!(
        receiver.try_recv(),
        Ok(Event::Failed {
            retryable: true,
            ..
        })
    ));
    assert!(server.requests().is_empty());
}

#[test]
fn a_get_worker_stops_reading_at_the_first_excess_byte() {
    let body = vec![b'x'; ONE_MIB + 128];
    let server = Server::new(vec![Reply::now(response(400, "text/plain", &body, ""))]);
    let config = server.config();
    let http = client(&config);
    let deadline = Instant::now() + LOOKUP_LIMIT;
    let outgoing = get_for_worker_test(&http, deadline);
    let agent = http.pooled_agent().expect("pooled agent");
    let connection = super::Connection::Pooled(agent);
    let worker = Transfer::start(connection, outgoing).expect("transfer thread");
    let mut count = 0;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match worker
            .events
            .recv_timeout(remaining)
            .expect("worker finishes")
        {
            Event::Head { .. } => {}
            Event::Body(bytes) => count += bytes.len(),
            Event::Done => break,
            Event::Failed { message, .. } => panic!("GET failed: {message}"),
        }
    }
    assert_eq!(count, ONE_MIB + 1);
}

#[test]
fn a_reply_that_is_not_utf8_is_kept_as_received_and_refused_where_text_is_needed() {
    let body = b"{\"data\":\"caf\xe9\"}";
    let reply = || Reply::now(response(200, "application/json", body, ""));
    let server = Server::new(vec![reply(), reply()]);
    let config = server.config();
    let http = client(&config);
    let fetched = http
        .fetch("/models", GetOptions::with_auth(Auth::None))
        .expect("a reply");
    assert_eq!(fetched.body, body);
    let error = http
        .get("/models", GetOptions::with_auth(Auth::None))
        .expect_err("not text");
    assert_eq!(error.code, Exit::Api);
    assert_eq!(error.message, "GET /models: the response is not UTF-8 text");
}

#[test]
fn health_get_is_public_and_does_not_retry_a_503() {
    let server = Server::new(vec![Reply::now(response(
        503,
        "application/json",
        b"private upstream message",
        "Retry-After: 60\r\n",
    ))]);
    let config = server.config();
    let response = client(&config)
        .health_get("/models", Instant::now() + LOOKUP_WINDOW)
        .unwrap();
    assert_eq!(response.status, 503);
    assert_eq!(response.body, b"private upstream message");
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert!(!has_field(&requests[0], "authorization"));
}

#[test]
fn health_post_preserves_headers_on_a_broken_response_and_sends_once() {
    let mut wire = response(
        429,
        "application/json",
        b"partial!",
        "Retry-After: 7\r\nX-Generation-Id: gen-probe\r\nX-OpenRouter-Cache-Status: HiT\r\n",
    );
    wire.pop();
    let server = Server::new(vec![Reply::now(wire)]);
    let config = server.config();
    let response = client(&config)
        .health_post("{}".to_owned(), Instant::now() + LOOKUP_WINDOW)
        .unwrap();
    assert_eq!(response.status, Some(429));
    assert_eq!(response.retry_after, Some(7));
    assert_eq!(response.generation_id.as_deref(), Some("gen-probe"));
    assert_eq!(response.cache_status.as_deref(), Some("HIT"));
    assert!(!response.timed_out);
    assert_eq!(
        response.error.unwrap().message,
        "provider health transfer failed"
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].starts_with("POST /chat/completions "));
    assert!(requests[0].contains("authorization: Bearer test-key\r\n"));
    assert!(requests[0].contains("x-openrouter-metadata: enabled\r\n"));
    assert!(requests[0].contains("accept: application/json\r\n"));
    assert!(requests[0].contains("x-openrouter-cache: false\r\n"));
}

#[test]
fn health_deadline_ends_a_wait_and_prevents_later_requests() {
    let (listener, port) = listen();
    let config = config_for(port);
    let http = client(&config);
    let server = std::thread::spawn(move || {
        let mut stream = accept_with_deadline(&listener);
        receive_request(&mut stream);
        time_until_closed(&mut stream, LOOKUP_LIMIT)
    });
    let deadline = Instant::now() + Duration::from_millis(400);
    let response = http
        .health_post("{}".to_owned(), deadline)
        .expect("started");
    assert!(response.timed_out, "{response:?}");
    assert!(response.error.is_some());
    assert!(
        server
            .join()
            .unwrap()
            .is_some_and(|elapsed| elapsed < LOOKUP_WINDOW)
    );

    let server = Server::new(Vec::new());
    let config = server.config();
    let http = client(&config);
    assert!(http.health_get("/models", deadline).is_err());
    assert!(http.health_post("{}".to_owned(), deadline).is_err());
    set_interrupt_for_test(true);
    let result = http.health_post("{}".to_owned(), Instant::now() + LOOKUP_LIMIT);
    set_interrupt_for_test(false);
    assert_eq!(result.unwrap_err().code, Exit::Interrupted);
    assert!(server.requests().is_empty());
}

#[test]
fn hit_only_headers_prevent_false_live_results() {
    for key in ["x-openrouter-cache-age", "x-openrouter-cache-source-id"] {
        let mut headers = HeaderMap::new();
        headers.insert(key, HeaderValue::from_static("1"));
        assert_eq!(response_cache_status(&headers).as_deref(), Some("HIT"));
        headers.insert(
            "x-openrouter-cache-status",
            HeaderValue::from_static("MISS"),
        );
        assert_eq!(response_cache_status(&headers).as_deref(), Some("HIT"));
    }
}
