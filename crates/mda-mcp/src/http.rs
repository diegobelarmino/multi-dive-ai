use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::handler::parse_error_response;
use crate::{
    AgentBackend, McpHandler, MAX_HTTP_BODY_BYTES, MAX_HTTP_HEADER_BYTES, MIN_BEARER_TOKEN_CHARS,
};

const SOCKET_TIMEOUT: Duration = Duration::from_secs(2);
const CONNECTION_DEADLINE: Duration = Duration::from_secs(5);
const READ_POLL_SLICE: Duration = Duration::from_millis(50);
const SHUTDOWN_POLL_INTERVAL: Duration = Duration::from_millis(10);
const MAX_ACTIVE_CONNECTIONS: usize = 8;

/// Minimal authenticated HTTP/1.1 loopback server exposing the MCP endpoint at
/// `POST /mcp`.
///
/// The server binds only `127.0.0.1` and requires `Authorization: Bearer <token>`.
/// Dropping the value sets the shutdown flag and joins only the accept thread;
/// connection workers are detached and finish independently (bounded backend
/// calls, cancellable through the global stop tool).
pub struct LoopbackHttpServer {
    port: u16,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LoopbackHttpServer {
    pub fn start<B: AgentBackend + 'static>(
        backend: Arc<B>,
        token: String,
        port: u16,
    ) -> Result<Self, String> {
        Self::start_with_limits(
            backend,
            token,
            port,
            CONNECTION_DEADLINE,
            MAX_ACTIVE_CONNECTIONS,
        )
    }

    #[cfg(test)]
    fn start_with_deadline<B: AgentBackend + 'static>(
        backend: Arc<B>,
        token: String,
        port: u16,
        connection_deadline: Duration,
    ) -> Result<Self, String> {
        Self::start_with_limits(
            backend,
            token,
            port,
            connection_deadline,
            MAX_ACTIVE_CONNECTIONS,
        )
    }

    fn start_with_limits<B: AgentBackend + 'static>(
        backend: Arc<B>,
        token: String,
        port: u16,
        connection_deadline: Duration,
        max_connections: usize,
    ) -> Result<Self, String> {
        validate_bearer_token(&token)?;

        let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|err| {
            format!("failed to bind MCP loopback server on 127.0.0.1:{port}: {err}")
        })?;
        let bound_port = listener
            .local_addr()
            .map_err(|err| format!("failed to read MCP loopback server address: {err}"))?
            .port();
        listener
            .set_nonblocking(true)
            .map_err(|err| format!("failed to configure MCP loopback server: {err}"))?;

        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_flag = Arc::clone(&shutdown);
        let active = Arc::new(AtomicUsize::new(0));
        let token: Arc<str> = Arc::from(token);
        let handle = thread::Builder::new()
            .name("mda-mcp-http".to_string())
            .spawn(move || {
                while !shutdown_flag.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _peer)) => {
                            if !try_acquire_connection_slot(&active, max_connections) {
                                let mut stream = stream;
                                write_overload_response(&mut stream);
                                continue;
                            }
                            let slot_guard = ConnectionSlotGuard {
                                active: Arc::clone(&active),
                            };
                            let worker_backend = Arc::clone(&backend);
                            let worker_token = Arc::clone(&token);
                            let worker_shutdown = Arc::clone(&shutdown_flag);
                            // Worker JoinHandles are intentionally dropped
                            // (detached): Drop joins only the accept thread so an
                            // in-flight backend call cannot block shutdown/app
                            // exit. Workers observe `shutdown` in their read/body
                            // loops and finish. If spawning fails, `spawn` drops
                            // this closure, which closes `stream` and drops
                            // `slot_guard` (releasing the active slot).
                            let _ = thread::Builder::new()
                                .name("mda-mcp-http-worker".to_string())
                                .spawn(move || {
                                    let slot_guard = slot_guard;
                                    let mut stream = stream;
                                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                                        || {
                                            let handler = McpHandler::new(worker_backend);
                                            let _ = handle_connection(
                                                &handler,
                                                &mut stream,
                                                &worker_token,
                                                connection_deadline,
                                                worker_shutdown.as_ref(),
                                            );
                                        },
                                    ));
                                    // Release the active slot before closing the
                                    // socket so a client that observes EOF can
                                    // open the next request immediately. On panic
                                    // the socket is simply closed here.
                                    drop(slot_guard);
                                    drop(stream);
                                });
                        }
                        Err(err) if err.kind() == ErrorKind::WouldBlock => {
                            thread::sleep(SHUTDOWN_POLL_INTERVAL);
                        }
                        Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                        Err(_) => thread::sleep(SHUTDOWN_POLL_INTERVAL),
                    }
                }
            })
            .map_err(|err| format!("failed to spawn MCP loopback server thread: {err}"))?;

        Ok(Self {
            port: bound_port,
            shutdown,
            handle: Some(handle),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/mcp", self.port)
    }
}

impl Drop for LoopbackHttpServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            // Only the accept thread is joined. Connection workers are
            // intentionally detached: a backend call that is still in flight
            // is bounded and cancellable through the global stop tool, and it
            // must not block Drop / application exit. Workers hold cloned Arcs
            // and observe `shutdown` in their read/body loops so idle or slow
            // connections close promptly.
            let _ = handle.join();
        }
    }
}

struct ConnectionSlotGuard {
    active: Arc<AtomicUsize>,
}

impl Drop for ConnectionSlotGuard {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
    }
}

fn try_acquire_connection_slot(active: &AtomicUsize, limit: usize) -> bool {
    let mut current = active.load(Ordering::Acquire);
    loop {
        if current >= limit {
            return false;
        }
        match active.compare_exchange_weak(
            current,
            current + 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return true,
            Err(observed) => current = observed,
        }
    }
}

fn configure_connection_stream(stream: &TcpStream) -> bool {
    stream.set_nonblocking(false).is_ok()
        && stream.set_read_timeout(Some(SOCKET_TIMEOUT)).is_ok()
        && stream.set_write_timeout(Some(SOCKET_TIMEOUT)).is_ok()
        && stream.set_nodelay(true).is_ok()
}

fn write_overload_response(stream: &mut TcpStream) {
    if !configure_connection_stream(stream) {
        return;
    }
    let _ = write_json_error_with_headers(
        stream,
        503,
        "Service Unavailable",
        "too many active connections",
        &[],
    );
    // Best-effort nonblocking drain of any already-buffered request bytes so
    // closing the socket does not turn the small 503 response into a reset.
    if stream.set_nonblocking(true).is_ok() {
        let mut drain = [0u8; 1024];
        for _ in 0..16 {
            match stream.read(&mut drain) {
                Ok(0) => break,
                Ok(_) => continue,
                Err(_) => break,
            }
        }
    }
}

fn validate_bearer_token(token: &str) -> Result<(), String> {
    if token.chars().count() < MIN_BEARER_TOKEN_CHARS {
        return Err(format!(
            "bearer token must be at least {MIN_BEARER_TOKEN_CHARS} characters long"
        ));
    }
    if token.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("bearer token must not contain whitespace or control characters".to_string());
    }
    Ok(())
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    let max_len = left.len().max(right.len());
    let mut diff = u8::from(left.len() != right.len());
    for index in 0..max_len {
        let a = left.get(index).copied().unwrap_or(0);
        let b = right.get(index).copied().unwrap_or(0);
        diff |= a ^ b;
    }
    diff == 0
}

fn authorization_matches(header: Option<&str>, token: &str) -> bool {
    let Some(header) = header else {
        return false;
    };
    let expected = format!("Bearer {token}");
    constant_time_eq(header.as_bytes(), expected.as_bytes())
}

struct RequestHead {
    method: String,
    target: String,
    authorization: Option<String>,
    duplicate_authorization: bool,
    content_length: Option<String>,
    duplicate_content_length: bool,
    transfer_encoding: bool,
}

fn parse_request_head(head: &str) -> Result<RequestHead, &'static str> {
    let mut lines = head.split("\r\n");
    let request_line = lines.next().ok_or("malformed request line")?;
    let mut parts = request_line.split(' ');
    let method = parts.next().ok_or("malformed request line")?;
    let target = parts.next().ok_or("malformed request line")?;
    let version = parts.next().ok_or("malformed request line")?;
    if parts.next().is_some() || method.is_empty() || target.is_empty() {
        return Err("malformed request line");
    }
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err("unsupported HTTP version");
    }

    let mut parsed = RequestHead {
        method: method.to_string(),
        target: target.to_string(),
        authorization: None,
        duplicate_authorization: false,
        content_length: None,
        duplicate_content_length: false,
        transfer_encoding: false,
    };

    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err("malformed header");
        };
        let name = name.trim();
        if name.is_empty() || name.chars().any(char::is_whitespace) {
            return Err("malformed header");
        }
        let value = value.trim_matches(|c| c == ' ' || c == '\t').to_string();
        if name.eq_ignore_ascii_case("authorization") {
            if parsed.authorization.is_some() {
                parsed.duplicate_authorization = true;
            } else {
                parsed.authorization = Some(value);
            }
        } else if name.eq_ignore_ascii_case("content-length") {
            if parsed.content_length.is_some() {
                parsed.duplicate_content_length = true;
            } else {
                parsed.content_length = Some(value);
            }
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            parsed.transfer_encoding = true;
        }
    }

    Ok(parsed)
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

fn read_slice_timeout(deadline: Instant, now: Instant, max_slice: Duration) -> Option<Duration> {
    if now >= deadline {
        return None;
    }
    Some(
        deadline
            .saturating_duration_since(now)
            .min(max_slice)
            .max(Duration::from_millis(1)),
    )
}

enum ReadEvent {
    Data(usize),
    EndOfStream,
    DeadlineExceeded,
    Shutdown,
    Failed,
}

fn read_with_deadline(
    stream: &mut TcpStream,
    buffer: &mut [u8],
    deadline: Instant,
    shutdown: &AtomicBool,
) -> ReadEvent {
    loop {
        if shutdown.load(Ordering::Relaxed) {
            return ReadEvent::Shutdown;
        }
        let Some(timeout) = read_slice_timeout(deadline, Instant::now(), READ_POLL_SLICE) else {
            return ReadEvent::DeadlineExceeded;
        };
        if stream.set_read_timeout(Some(timeout)).is_err() {
            return ReadEvent::Failed;
        }
        match stream.read(buffer) {
            Ok(0) => return ReadEvent::EndOfStream,
            Ok(read) => return ReadEvent::Data(read),
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err)
                if err.kind() == ErrorKind::WouldBlock || err.kind() == ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => return ReadEvent::Failed,
        }
    }
}

fn handle_connection<B: AgentBackend>(
    handler: &McpHandler<B>,
    stream: &mut TcpStream,
    token: &str,
    connection_deadline: Duration,
    shutdown: &AtomicBool,
) -> std::io::Result<()> {
    // Accepted sockets may inherit the listener's nonblocking mode on some
    // platforms; always serve each connection with blocking reads + timeouts.
    // Any configuration failure closes this connection cleanly.
    if !configure_connection_stream(stream) {
        return Ok(());
    }
    let now = Instant::now();
    let deadline = now.checked_add(connection_deadline).unwrap_or(now);

    let mut buffer: Vec<u8> = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];

    let header_end = loop {
        if let Some(position) = find_header_end(&buffer) {
            if position + 4 > MAX_HTTP_HEADER_BYTES {
                return write_json_error_with_headers(
                    stream,
                    400,
                    "Bad Request",
                    "request headers too large",
                    &[],
                );
            }
            break position;
        }
        if buffer.len() > MAX_HTTP_HEADER_BYTES {
            return write_json_error_with_headers(
                stream,
                400,
                "Bad Request",
                "request headers too large",
                &[],
            );
        }
        match read_with_deadline(stream, &mut chunk, deadline, shutdown) {
            ReadEvent::Data(read) => buffer.extend_from_slice(&chunk[..read]),
            ReadEvent::DeadlineExceeded
            | ReadEvent::EndOfStream
            | ReadEvent::Shutdown
            | ReadEvent::Failed => {
                // Headers are incomplete; just drop the connection.
                return Ok(());
            }
        }
    };

    let Ok(head_text) = std::str::from_utf8(&buffer[..header_end]) else {
        return write_json_error_with_headers(
            stream,
            400,
            "Bad Request",
            "request headers are not valid UTF-8",
            &[],
        );
    };
    let parsed = match parse_request_head(head_text) {
        Ok(parsed) => parsed,
        Err(message) => {
            return write_json_error_with_headers(stream, 400, "Bad Request", message, &[]);
        }
    };

    // Authenticate before routing so unauthenticated requests always get 401
    // rather than 404/405, and never reveal which routes exist.
    if parsed.duplicate_authorization
        || !authorization_matches(parsed.authorization.as_deref(), token)
    {
        return write_json_error_with_headers(
            stream,
            401,
            "Unauthorized",
            "unauthorized",
            &[("WWW-Authenticate", "Bearer")],
        );
    }
    if parsed.target != "/mcp" {
        return write_json_error_with_headers(stream, 404, "Not Found", "not found", &[]);
    }
    if parsed.method != "POST" {
        return write_json_error_with_headers(
            stream,
            405,
            "Method Not Allowed",
            "method not allowed",
            &[("Allow", "POST")],
        );
    }

    if parsed.transfer_encoding {
        return write_json_error_with_headers(
            stream,
            400,
            "Bad Request",
            "transfer-encoding is not supported",
            &[],
        );
    }
    if parsed.duplicate_content_length {
        return write_json_error_with_headers(
            stream,
            400,
            "Bad Request",
            "duplicate content-length header",
            &[],
        );
    }
    let Some(raw_content_length) = parsed.content_length.as_deref() else {
        return write_json_error_with_headers(
            stream,
            400,
            "Bad Request",
            "missing content-length header",
            &[],
        );
    };
    if raw_content_length.is_empty() || !raw_content_length.bytes().all(|b| b.is_ascii_digit()) {
        return write_json_error_with_headers(
            stream,
            400,
            "Bad Request",
            "invalid content-length header",
            &[],
        );
    }
    let content_length = match raw_content_length.parse::<u64>() {
        Ok(length) if length <= MAX_HTTP_BODY_BYTES as u64 => length as usize,
        Ok(_) | Err(_) => {
            return write_json_error_with_headers(
                stream,
                413,
                "Payload Too Large",
                "request body too large",
                &[],
            );
        }
    };

    let body_start = header_end + 4;
    let mut body: Vec<u8> = Vec::with_capacity(content_length);
    let already_buffered = buffer.len().saturating_sub(body_start);
    if already_buffered > 0 {
        let take = already_buffered.min(content_length);
        body.extend_from_slice(&buffer[body_start..body_start + take]);
    }
    while body.len() < content_length {
        let remaining = content_length - body.len();
        let read_size = remaining.min(chunk.len());
        match read_with_deadline(stream, &mut chunk[..read_size], deadline, shutdown) {
            ReadEvent::Data(read) => body.extend_from_slice(&chunk[..read]),
            ReadEvent::EndOfStream => {
                return write_json_error_with_headers(
                    stream,
                    400,
                    "Bad Request",
                    "incomplete request body",
                    &[],
                );
            }
            ReadEvent::DeadlineExceeded => {
                return write_json_error_with_headers(
                    stream,
                    400,
                    "Bad Request",
                    "request body timed out",
                    &[],
                );
            }
            ReadEvent::Shutdown | ReadEvent::Failed => return Ok(()),
        }
    }

    let request: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => {
            let body = parse_error_response().to_string();
            return write_http_response(
                stream,
                400,
                "Bad Request",
                Some("application/json"),
                &[],
                body.as_bytes(),
            );
        }
    };

    dispatch_request(handler, request, shutdown, stream)
}

fn dispatch_request<B: AgentBackend>(
    handler: &McpHandler<B>,
    request: Value,
    shutdown: &AtomicBool,
    stream: &mut TcpStream,
) -> std::io::Result<()> {
    // Never start new backend work once shutdown has been observed.
    if shutdown.load(Ordering::Acquire) {
        return write_shutdown_response(stream);
    }
    let response = handler.handle(request);
    // Also suppress the tool response if shutdown was observed while the
    // handler was running; an already-dispatched in-flight backend call remains
    // a bounded residual that finishes independently in this detached worker.
    if shutdown.load(Ordering::Acquire) {
        return write_shutdown_response(stream);
    }
    match response {
        Some(response) => {
            let body = response.to_string();
            write_http_response(
                stream,
                200,
                "OK",
                Some("application/json"),
                &[],
                body.as_bytes(),
            )
        }
        None => write_http_response(stream, 202, "Accepted", None, &[], &[]),
    }
}

fn write_shutdown_response(stream: &mut TcpStream) -> std::io::Result<()> {
    write_json_error_with_headers(
        stream,
        503,
        "Service Unavailable",
        "server is shutting down",
        &[],
    )
}

fn write_json_error_with_headers(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    message: &str,
    extra_headers: &[(&str, &str)],
) -> std::io::Result<()> {
    let body = json!({ "error": message }).to_string();
    write_http_response(
        stream,
        status,
        reason,
        Some("application/json"),
        extra_headers,
        body.as_bytes(),
    )
}

fn write_http_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: Option<&str>,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> std::io::Result<()> {
    let mut head = format!("HTTP/1.1 {status} {reason}\r\n");
    if let Some(content_type) = content_type {
        head.push_str("Content-Type: ");
        head.push_str(content_type);
        head.push_str("\r\n");
    }
    for (name, value) in extra_headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    head.push_str("Cache-Control: no-store\r\n");
    head.push_str("X-Content-Type-Options: nosniff\r\n");
    head.push_str("Connection: close\r\n\r\n");
    stream.write_all(head.as_bytes())?;
    if !body.is_empty() {
        stream.write_all(body)?;
    }
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::sync::Mutex;
    use std::time::Instant;

    use serde_json::json;

    use crate::{ActRequest, AgentBackend, RunGoalRequest, ScreenshotRequest};

    const TEST_TOKEN: &str = "test-token-0123456789abcdef";

    #[derive(Default)]
    struct RecordingBackend {
        calls: Mutex<Vec<String>>,
        panic_once: AtomicBool,
    }

    impl RecordingBackend {
        fn record(&self, tool: &str) -> Result<Value, String> {
            self.calls.lock().unwrap().push(tool.to_string());
            Ok(json!({ "tool": tool, "ok": true }))
        }
    }

    impl AgentBackend for RecordingBackend {
        fn observe(&self) -> Result<Value, String> {
            if self.panic_once.swap(false, Ordering::SeqCst) {
                panic!("intentional backend panic");
            }
            self.record("observe")
        }

        fn screenshot(&self, _request: ScreenshotRequest) -> Result<Value, String> {
            self.record("screenshot")
        }

        fn act(&self, _request: ActRequest) -> Result<Value, String> {
            self.record("act")
        }

        fn run_goal(&self, _request: RunGoalRequest) -> Result<Value, String> {
            self.record("run_goal")
        }

        fn status(&self) -> Result<Value, String> {
            self.record("status")
        }

        fn stop(&self) -> Result<Value, String> {
            self.record("stop")
        }
    }

    struct BlockingBackend {
        started: Mutex<std::sync::mpsc::Sender<()>>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl BlockingBackend {
        fn new() -> (
            Self,
            std::sync::mpsc::Receiver<()>,
            std::sync::mpsc::Sender<()>,
        ) {
            let (started_tx, started_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            (
                Self {
                    started: Mutex::new(started_tx),
                    release: Mutex::new(release_rx),
                },
                started_rx,
                release_tx,
            )
        }
    }

    impl AgentBackend for BlockingBackend {
        fn observe(&self) -> Result<Value, String> {
            Ok(json!({ "tool": "observe", "ok": true }))
        }

        fn screenshot(&self, _request: ScreenshotRequest) -> Result<Value, String> {
            Ok(json!({ "tool": "screenshot", "ok": true }))
        }

        fn act(&self, _request: ActRequest) -> Result<Value, String> {
            Ok(json!({ "tool": "act", "ok": true }))
        }

        fn run_goal(&self, _request: RunGoalRequest) -> Result<Value, String> {
            if let Ok(started) = self.started.lock() {
                let _ = started.send(());
            }
            let wait = self
                .release
                .lock()
                .map_err(|_| "release lock poisoned".to_string())?
                .recv_timeout(Duration::from_secs(5));
            match wait {
                Ok(()) => Ok(json!({ "tool": "run_goal", "ok": true })),
                Err(_) => Err("run_goal release timed out".to_string()),
            }
        }

        fn status(&self) -> Result<Value, String> {
            Ok(json!({ "tool": "status", "ok": true }))
        }

        fn stop(&self) -> Result<Value, String> {
            Ok(json!({ "tool": "stop", "ok": true }))
        }
    }

    fn bearer_header() -> String {
        format!("Bearer {TEST_TOKEN}")
    }

    fn post_request(authorization: Option<&str>, body: &str) -> Vec<u8> {
        let mut raw = String::from("POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\n");
        if let Some(value) = authorization {
            raw.push_str("Authorization: ");
            raw.push_str(value);
            raw.push_str("\r\n");
        }
        raw.push_str("Content-Type: application/json\r\n");
        raw.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
        raw.push_str(body);
        raw.into_bytes()
    }

    fn authorized_post(body: &str) -> Vec<u8> {
        post_request(Some(&bearer_header()), body)
    }

    fn loopback_stream_pair() -> (TcpStream, TcpStream) {
        let listener =
            std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback stream pair");
        let addr = listener.local_addr().expect("pair addr");
        let client = TcpStream::connect(addr).expect("connect pair client");
        let (server, _) = listener.accept().expect("accept pair server");
        (client, server)
    }

    fn send_raw_request(port: u16, raw: &[u8]) -> String {
        let mut stream =
            TcpStream::connect(("127.0.0.1", port)).expect("connect to loopback server");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("set read timeout");
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .expect("set write timeout");
        stream.write_all(raw).expect("write request");
        stream.shutdown(std::net::Shutdown::Write).ok();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).expect("read response");
        String::from_utf8(response).expect("response is UTF-8")
    }

    struct HttpResponse {
        status: u16,
        head: String,
        body: String,
    }

    fn parse_http_response(raw: &str) -> HttpResponse {
        let (head, body) = raw
            .split_once("\r\n\r\n")
            .expect("response has header delimiter");
        let status = head
            .lines()
            .next()
            .and_then(|line| line.split(' ').nth(1))
            .and_then(|code| code.parse::<u16>().ok())
            .expect("response status code");
        HttpResponse {
            status,
            head: head.to_string(),
            body: body.to_string(),
        }
    }

    fn has_header_value(head: &str, name: &str, expected: &str) -> bool {
        head.split("\r\n").any(|line| {
            line.split_once(':').is_some_and(|(header, value)| {
                header.trim().eq_ignore_ascii_case(name) && value.trim() == expected
            })
        })
    }

    fn assert_hardening_headers(response: &HttpResponse) {
        assert!(has_header_value(
            &response.head,
            "Cache-Control",
            "no-store"
        ));
        assert!(has_header_value(
            &response.head,
            "X-Content-Type-Options",
            "nosniff"
        ));
        assert!(has_header_value(&response.head, "Connection", "close"));
        assert!(!response
            .head
            .to_ascii_lowercase()
            .contains("access-control-allow-origin"));
    }

    #[test]
    fn constant_time_compare_helper_behaves() {
        assert!(constant_time_eq(b"", b""));
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
        assert!(!constant_time_eq(b"abcd", b"abc"));
        assert!(!constant_time_eq(b"abc", b""));
    }

    #[test]
    fn read_slice_timeout_uses_deadline_and_slice() {
        let now = Instant::now();
        let deadline = now + Duration::from_secs(5);
        assert_eq!(
            read_slice_timeout(deadline, now, Duration::from_millis(50)),
            Some(Duration::from_millis(50))
        );
        assert_eq!(
            read_slice_timeout(
                now + Duration::from_millis(10),
                now,
                Duration::from_millis(50)
            ),
            Some(Duration::from_millis(10))
        );
        assert_eq!(
            read_slice_timeout(now, now, Duration::from_millis(50)),
            None
        );
        assert_eq!(
            read_slice_timeout(
                deadline,
                deadline + Duration::from_millis(1),
                Duration::from_millis(50)
            ),
            None
        );
    }

    #[test]
    fn connection_slot_limit_acquires_and_releases() {
        let active = Arc::new(AtomicUsize::new(0));
        assert!(try_acquire_connection_slot(&active, 1));
        let guard = ConnectionSlotGuard {
            active: Arc::clone(&active),
        };
        assert_eq!(active.load(Ordering::SeqCst), 1);
        assert!(!try_acquire_connection_slot(&active, 1));
        drop(guard);
        assert_eq!(active.load(Ordering::SeqCst), 0);
        assert!(try_acquire_connection_slot(&active, 1));
    }

    #[test]
    fn bearer_token_validation_enforces_minimum_and_characters() {
        assert!(validate_bearer_token("").is_err());
        assert!(validate_bearer_token("abcdefghijklmno").is_err());
        assert!(validate_bearer_token("abcdefghijklmnop").is_ok());
        assert!(validate_bearer_token("abcdefghijklmno ").is_err());
        assert!(validate_bearer_token("abcdefghijklmno\n").is_err());
        assert!(validate_bearer_token("abcdefghijklmno\u{0007}").is_err());
        assert!(validate_bearer_token("abcdefghijklmno\t").is_err());
    }

    #[test]
    fn loopback_server_url_and_token_start_validation() {
        let backend = Arc::new(RecordingBackend::default());
        assert!(LoopbackHttpServer::start(Arc::clone(&backend), "short".to_string(), 0).is_err());
        assert!(LoopbackHttpServer::start(
            Arc::clone(&backend),
            "invalid token with spaces".to_string(),
            0
        )
        .is_err());
        let server = LoopbackHttpServer::start(Arc::clone(&backend), TEST_TOKEN.to_string(), 0)
            .expect("start loopback server");
        assert_ne!(server.port(), 0);
        assert_eq!(
            server.url(),
            format!("http://127.0.0.1:{}/mcp", server.port())
        );
        assert!(server.url().starts_with("http://127.0.0.1:"));
        assert!(server.url().ends_with("/mcp"));
    }

    #[test]
    fn http_auth_rejections_do_not_echo_tokens() {
        let backend = Arc::new(RecordingBackend::default());
        let server = LoopbackHttpServer::start(backend, TEST_TOKEN.to_string(), 0).expect("start");
        let port = server.port();
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;

        let missing = parse_http_response(&send_raw_request(port, &post_request(None, body)));
        assert_eq!(missing.status, 401);
        assert_hardening_headers(&missing);
        assert!(!missing.body.contains(TEST_TOKEN));
        let error: Value = serde_json::from_str(&missing.body).expect("json error body");
        assert_eq!(error["error"], "unauthorized");

        let wrong_header = "Bearer test-token-fedcba9876543210";
        let wrong = parse_http_response(&send_raw_request(
            port,
            &post_request(Some(wrong_header), body),
        ));
        assert_eq!(wrong.status, 401);
        assert!(!wrong.body.contains(TEST_TOKEN));
        assert!(!wrong.body.contains("test-token-fedcba9876543210"));

        let wrong_scheme = parse_http_response(&send_raw_request(
            port,
            &post_request(Some("Basic dXNlcjpwYXNz"), body),
        ));
        assert_eq!(wrong_scheme.status, 401);
        assert!(!wrong_scheme.body.contains(TEST_TOKEN));
    }

    #[test]
    fn unauthenticated_wrong_path_and_method_return_401() {
        let backend = Arc::new(RecordingBackend::default());
        let server = LoopbackHttpServer::start(backend, TEST_TOKEN.to_string(), 0).expect("start");
        let port = server.port();

        let unauth_post_raw =
            "POST /wrong HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 2\r\n\r\n{}";
        let unauth_post = parse_http_response(&send_raw_request(port, unauth_post_raw.as_bytes()));
        assert_eq!(unauth_post.status, 401);
        assert_hardening_headers(&unauth_post);
        assert!(!unauth_post.body.contains(TEST_TOKEN));

        let unauth_get_raw = "GET /wrong HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
        let unauth_get = parse_http_response(&send_raw_request(port, unauth_get_raw.as_bytes()));
        assert_eq!(unauth_get.status, 401);
        assert_hardening_headers(&unauth_get);
        assert!(!unauth_get.body.contains(TEST_TOKEN));

        let wrong_token_header = "Bearer test-token-fedcba9876543210";
        let wrong_token_post_raw = format!(
            "POST /wrong HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {wrong_token_header}\r\nContent-Length: 2\r\n\r\n{{}}"
        );
        let wrong_token_post =
            parse_http_response(&send_raw_request(port, wrong_token_post_raw.as_bytes()));
        assert_eq!(wrong_token_post.status, 401);
        assert!(!wrong_token_post.body.contains(TEST_TOKEN));
        assert!(!wrong_token_post.body.contains(wrong_token_header));

        let auth = bearer_header();
        let auth_wrong_path_raw = format!(
            "POST /wrong HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {auth}\r\nContent-Length: 2\r\n\r\n{{}}"
        );
        let auth_wrong_path =
            parse_http_response(&send_raw_request(port, auth_wrong_path_raw.as_bytes()));
        assert_eq!(auth_wrong_path.status, 404);

        let auth_wrong_method_raw =
            format!("GET /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {auth}\r\n\r\n");
        let auth_wrong_method =
            parse_http_response(&send_raw_request(port, auth_wrong_method_raw.as_bytes()));
        assert_eq!(auth_wrong_method.status, 405);
        assert!(has_header_value(&auth_wrong_method.head, "Allow", "POST"));
    }

    #[test]
    fn http_serves_initialize_tools_list_and_tool_calls() {
        let backend = Arc::new(RecordingBackend::default());
        let server = LoopbackHttpServer::start(Arc::clone(&backend), TEST_TOKEN.to_string(), 0)
            .expect("start");
        let port = server.port();

        let initialize_body = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#;
        let initialize =
            parse_http_response(&send_raw_request(port, &authorized_post(initialize_body)));
        assert_eq!(initialize.status, 200);
        assert_hardening_headers(&initialize);
        assert!(!initialize.body.contains(TEST_TOKEN));
        assert!(has_header_value(
            &initialize.head,
            "Content-Type",
            "application/json"
        ));
        assert!(has_header_value(
            &initialize.head,
            "Content-Length",
            &initialize.body.len().to_string()
        ));
        let value: Value = serde_json::from_str(&initialize.body).expect("initialize json");
        assert_eq!(value["jsonrpc"], "2.0");
        assert_eq!(value["id"], 1);
        assert_eq!(
            value["result"]["protocolVersion"],
            crate::MCP_PROTOCOL_VERSION
        );
        assert_eq!(
            value["result"]["serverInfo"]["name"],
            crate::MCP_SERVER_NAME
        );

        let list_body = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;
        let list = parse_http_response(&send_raw_request(port, &authorized_post(list_body)));
        assert_eq!(list.status, 200);
        let list_value: Value = serde_json::from_str(&list.body).expect("tools/list json");
        assert_eq!(list_value["id"], 2);
        assert_eq!(
            list_value["result"]["tools"]
                .as_array()
                .expect("tools array")
                .len(),
            6
        );

        let call_body =
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"observe"}}"#;
        let call = parse_http_response(&send_raw_request(port, &authorized_post(call_body)));
        assert_eq!(call.status, 200);
        assert!(!call.body.contains(TEST_TOKEN));
        let call_value: Value = serde_json::from_str(&call.body).expect("tools/call json");
        assert_eq!(call_value["id"], 3);
        assert_eq!(call_value["result"]["isError"], false);
        let text = call_value["result"]["content"][0]["text"]
            .as_str()
            .expect("tool text");
        let parsed: Value = serde_json::from_str(text).expect("tool text is JSON");
        assert_eq!(parsed, json!({ "tool": "observe", "ok": true }));
        assert_eq!(*backend.calls.lock().unwrap(), vec!["observe".to_string()]);
    }

    #[test]
    fn http_notification_returns_202_with_empty_body() {
        let backend = Arc::new(RecordingBackend::default());
        let server = LoopbackHttpServer::start(backend, TEST_TOKEN.to_string(), 0).expect("start");
        let body = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
        let response =
            parse_http_response(&send_raw_request(server.port(), &authorized_post(body)));
        assert_eq!(response.status, 202);
        assert_eq!(response.body, "");
        assert_hardening_headers(&response);
        assert!(has_header_value(&response.head, "Content-Length", "0"));
        assert!(!response.head.contains(TEST_TOKEN));
    }

    #[test]
    fn http_rejects_bad_paths_methods_lengths_and_json() {
        let backend = Arc::new(RecordingBackend::default());
        let server = LoopbackHttpServer::start(backend, TEST_TOKEN.to_string(), 0).expect("start");
        let port = server.port();
        let auth = bearer_header();
        let ping = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;

        let wrong_path_raw = format!(
            "POST /other HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {auth}\r\nContent-Length: {}\r\n\r\n{ping}",
            ping.len()
        );
        let wrong_path = parse_http_response(&send_raw_request(port, wrong_path_raw.as_bytes()));
        assert_eq!(wrong_path.status, 404);
        assert_hardening_headers(&wrong_path);
        assert!(!wrong_path.body.contains(TEST_TOKEN));
        assert!(!wrong_path.body.contains(&auth));

        let wrong_method_raw =
            format!("GET /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {auth}\r\n\r\n");
        let wrong_method =
            parse_http_response(&send_raw_request(port, wrong_method_raw.as_bytes()));
        assert_eq!(wrong_method.status, 405);
        assert_hardening_headers(&wrong_method);
        assert!(has_header_value(&wrong_method.head, "Allow", "POST"));

        let oversized_raw = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {auth}\r\nContent-Length: {}\r\n\r\n",
            MAX_HTTP_BODY_BYTES + 1
        );
        let oversized = parse_http_response(&send_raw_request(port, oversized_raw.as_bytes()));
        assert_eq!(oversized.status, 413);
        assert_hardening_headers(&oversized);
        assert!(!oversized.body.contains(TEST_TOKEN));

        let missing_length_raw =
            format!("POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {auth}\r\n\r\n");
        let missing_length =
            parse_http_response(&send_raw_request(port, missing_length_raw.as_bytes()));
        assert_eq!(missing_length.status, 400);

        let duplicate_raw = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {auth}\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\n{{}}"
        );
        let duplicate = parse_http_response(&send_raw_request(port, duplicate_raw.as_bytes()));
        assert_eq!(duplicate.status, 400);

        let negative_raw = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {auth}\r\nContent-Length: -1\r\n\r\n"
        );
        let negative = parse_http_response(&send_raw_request(port, negative_raw.as_bytes()));
        assert_eq!(negative.status, 400);

        let invalid_json =
            parse_http_response(&send_raw_request(port, &authorized_post("not-json")));
        assert_eq!(invalid_json.status, 400);
        assert_hardening_headers(&invalid_json);
        let parse_error: Value =
            serde_json::from_str(&invalid_json.body).expect("parse error json");
        assert!(parse_error["id"].is_null());
        assert_eq!(parse_error["error"]["code"], -32700);
        assert!(!invalid_json.body.contains(TEST_TOKEN));

        let unknown_body = r#"{"jsonrpc":"2.0","id":4,"method":"unknown/method"}"#;
        let unknown = parse_http_response(&send_raw_request(port, &authorized_post(unknown_body)));
        assert_eq!(unknown.status, 200);
        let unknown_value: Value =
            serde_json::from_str(&unknown.body).expect("unknown method json");
        assert_eq!(unknown_value["id"], 4);
        assert_eq!(unknown_value["error"]["code"], -32601);
    }

    #[test]
    fn http_server_handles_partial_request_reads() {
        let backend = Arc::new(RecordingBackend::default());
        let server = LoopbackHttpServer::start(backend, TEST_TOKEN.to_string(), 0).expect("start");
        let port = server.port();
        let ping_body = r#"{"jsonrpc":"2.0","id":11,"method":"ping"}"#;
        let raw = authorized_post(ping_body);
        let split_at = raw.len() / 2;

        let mut stream =
            TcpStream::connect(("127.0.0.1", port)).expect("connect to loopback server");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("set read timeout");
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .expect("set write timeout");
        stream
            .write_all(&raw[..split_at])
            .expect("write first chunk");
        std::thread::sleep(Duration::from_millis(20));
        stream
            .write_all(&raw[split_at..])
            .expect("write second chunk");
        stream.shutdown(std::net::Shutdown::Write).ok();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).expect("read response");
        let response = parse_http_response(&String::from_utf8(response).expect("utf8 response"));
        assert_eq!(response.status, 200);
        let value: Value = serde_json::from_str(&response.body).expect("ping json");
        assert_eq!(value["id"], 11);
        assert_eq!(value["result"], json!({}));
    }

    #[test]
    fn slow_trickle_client_is_cut_off_at_absolute_deadline() {
        let backend = Arc::new(RecordingBackend::default());
        let test_deadline = Duration::from_millis(200);
        let server = LoopbackHttpServer::start_with_deadline(
            Arc::clone(&backend),
            TEST_TOKEN.to_string(),
            0,
            test_deadline,
        )
        .expect("start");
        let port = server.port();

        let mut trickle = TcpStream::connect(("127.0.0.1", port)).expect("connect trickle");
        trickle
            .set_read_timeout(Some(Duration::from_millis(25)))
            .expect("set read timeout");
        trickle
            .set_write_timeout(Some(Duration::from_secs(2)))
            .expect("set write timeout");
        let started = Instant::now();
        let mut closed_after = None;
        let mut probe = [0u8; 32];
        while started.elapsed() < Duration::from_millis(700) {
            if trickle.write_all(b"X").is_err() {
                closed_after = Some(started.elapsed());
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
            match trickle.read(&mut probe) {
                Ok(0) => {
                    closed_after = Some(started.elapsed());
                    break;
                }
                Ok(_) => {}
                Err(err)
                    if err.kind() == ErrorKind::WouldBlock
                        || err.kind() == ErrorKind::TimedOut
                        || err.kind() == ErrorKind::Interrupted => {}
                Err(_) => {
                    closed_after = Some(started.elapsed());
                    break;
                }
            }
        }
        let closed_after = closed_after.expect("trickle connection must be closed at deadline");
        assert!(
            closed_after < Duration::from_millis(600),
            "slow client must be cut off near the absolute deadline"
        );

        let ping_body = r#"{"jsonrpc":"2.0","id":21,"method":"ping"}"#;
        let response = parse_http_response(&send_raw_request(port, &authorized_post(ping_body)));
        assert_eq!(response.status, 200);
        assert_hardening_headers(&response);
        let value: Value = serde_json::from_str(&response.body).expect("ping json");
        assert_eq!(value["id"], 21);
        assert_eq!(value["result"], json!({}));
    }

    #[test]
    fn http_serves_concurrent_requests_while_backend_call_is_blocked() {
        let (backend, started_rx, release_tx) = BlockingBackend::new();
        let backend = Arc::new(backend);
        let server = LoopbackHttpServer::start(Arc::clone(&backend), TEST_TOKEN.to_string(), 0)
            .expect("start");
        let port = server.port();

        let slow_body = r#"{"jsonrpc":"2.0","id":31,"method":"tools/call","params":{"name":"run_goal","arguments":{"goal":"block"}}}"#;
        let slow_request = authorized_post(slow_body);
        let slow_handle = std::thread::spawn(move || send_raw_request(port, &slow_request));
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("run_goal should reach backend");

        let status_body =
            r#"{"jsonrpc":"2.0","id":32,"method":"tools/call","params":{"name":"status"}}"#;
        let status_request = authorized_post(status_body);
        let (status_tx, status_rx) = std::sync::mpsc::channel();
        let status_started = Instant::now();
        let status_handle = std::thread::spawn(move || {
            let response = send_raw_request(port, &status_request);
            let _ = status_tx.send(response);
        });
        let status_raw = match status_rx.recv_timeout(Duration::from_secs(1)) {
            Ok(raw) => raw,
            Err(_) => {
                let _ = release_tx.send(());
                let _ = status_handle.join();
                let _ = slow_handle.join();
                panic!("status request was blocked by an in-flight run_goal");
            }
        };
        assert!(
            status_started.elapsed() < Duration::from_secs(1),
            "status request should complete promptly"
        );
        let status_response = parse_http_response(&status_raw);
        assert_eq!(status_response.status, 200);
        assert_hardening_headers(&status_response);
        let status_value: Value = serde_json::from_str(&status_response.body).expect("status json");
        assert_eq!(status_value["id"], 32);
        assert_eq!(status_value["result"]["isError"], false);
        let status_text = status_value["result"]["content"][0]["text"]
            .as_str()
            .expect("status text");
        let status_tool: Value = serde_json::from_str(status_text).expect("status tool json");
        assert_eq!(status_tool, json!({ "tool": "status", "ok": true }));
        status_handle.join().expect("status thread");

        release_tx.send(()).expect("release run_goal");
        let slow_raw = slow_handle.join().expect("slow client thread");
        let slow_response = parse_http_response(&slow_raw);
        assert_eq!(slow_response.status, 200);
        let slow_value: Value = serde_json::from_str(&slow_response.body).expect("slow json");
        assert_eq!(slow_value["id"], 31);
        assert_eq!(slow_value["result"]["isError"], false);
        let slow_text = slow_value["result"]["content"][0]["text"]
            .as_str()
            .expect("slow text");
        let slow_tool: Value = serde_json::from_str(slow_text).expect("slow tool json");
        assert_eq!(slow_tool, json!({ "tool": "run_goal", "ok": true }));

        let drop_started = Instant::now();
        drop(server);
        assert!(
            drop_started.elapsed() < Duration::from_millis(500),
            "server drop should be prompt after release"
        );
    }

    #[test]
    fn http_rejects_connections_over_limit_with_503() {
        let (backend, started_rx, release_tx) = BlockingBackend::new();
        let backend = Arc::new(backend);
        let server = LoopbackHttpServer::start_with_limits(
            Arc::clone(&backend),
            TEST_TOKEN.to_string(),
            0,
            CONNECTION_DEADLINE,
            1,
        )
        .expect("start");
        let port = server.port();

        let slow_body = r#"{"jsonrpc":"2.0","id":51,"method":"tools/call","params":{"name":"run_goal","arguments":{"goal":"block"}}}"#;
        let slow_request = authorized_post(slow_body);
        let slow_handle = std::thread::spawn(move || send_raw_request(port, &slow_request));
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("run_goal should reach backend");

        let ping_body = r#"{"jsonrpc":"2.0","id":52,"method":"ping"}"#;
        let rejected = parse_http_response(&send_raw_request(port, &authorized_post(ping_body)));
        assert_eq!(rejected.status, 503);
        assert_hardening_headers(&rejected);
        assert!(!rejected.body.contains(TEST_TOKEN));
        let rejected_value: Value = serde_json::from_str(&rejected.body).expect("503 json");
        assert_eq!(rejected_value["error"], "too many active connections");

        release_tx.send(()).expect("release run_goal");
        let slow_raw = slow_handle.join().expect("slow client thread");
        assert_eq!(parse_http_response(&slow_raw).status, 200);

        let ping = parse_http_response(&send_raw_request(port, &authorized_post(ping_body)));
        assert_eq!(ping.status, 200);
        let ping_value: Value = serde_json::from_str(&ping.body).expect("ping json");
        assert_eq!(ping_value["id"], 52);
        assert_eq!(ping_value["result"], json!({}));
    }

    #[test]
    fn worker_panic_is_isolated_from_accept_loop() {
        let backend = Arc::new(RecordingBackend::default());
        backend.panic_once.store(true, Ordering::SeqCst);
        let server = LoopbackHttpServer::start(Arc::clone(&backend), TEST_TOKEN.to_string(), 0)
            .expect("start");
        let port = server.port();

        let panic_body =
            r#"{"jsonrpc":"2.0","id":41,"method":"tools/call","params":{"name":"observe"}}"#;
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect panic client");
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("set read timeout");
        stream
            .write_all(&authorized_post(panic_body))
            .expect("write panic request");
        stream.shutdown(std::net::Shutdown::Write).ok();
        let mut panic_response = Vec::new();
        let _ = stream.read_to_end(&mut panic_response);
        assert!(panic_response.is_empty());

        let ping_body = r#"{"jsonrpc":"2.0","id":42,"method":"ping"}"#;
        let ping = parse_http_response(&send_raw_request(port, &authorized_post(ping_body)));
        assert_eq!(ping.status, 200);
        assert_hardening_headers(&ping);
        let ping_value: Value = serde_json::from_str(&ping.body).expect("ping json");
        assert_eq!(ping_value["id"], 42);
        assert_eq!(ping_value["result"], json!({}));
    }

    #[test]
    fn dispatch_request_does_not_start_backend_work_after_shutdown() {
        let backend = Arc::new(RecordingBackend::default());
        let handler = McpHandler::new(Arc::clone(&backend));
        let (mut client, mut server) = loopback_stream_pair();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("set read timeout");
        let shutdown = AtomicBool::new(true);
        let request = json!({
            "jsonrpc": "2.0",
            "id": 61,
            "method": "tools/call",
            "params": { "name": "observe" }
        });

        dispatch_request(&handler, request, &shutdown, &mut server).expect("dispatch");
        drop(server);
        let mut raw = String::new();
        client.read_to_string(&mut raw).expect("read response");
        let response = parse_http_response(&raw);
        assert_eq!(response.status, 503);
        assert_hardening_headers(&response);
        assert!(!response.body.contains(TEST_TOKEN));
        let value: Value = serde_json::from_str(&response.body).expect("shutdown json");
        assert_eq!(value["error"], "server is shutting down");
        assert!(backend.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn dispatch_request_suppresses_tool_response_when_shutdown_set_in_flight() {
        let (backend, started_rx, release_tx) = BlockingBackend::new();
        let handler = McpHandler::new(Arc::new(backend));
        let (mut client, mut server) = loopback_stream_pair();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("set read timeout");
        let shutdown = Arc::new(AtomicBool::new(false));
        let worker_shutdown = Arc::clone(&shutdown);
        let request = json!({
            "jsonrpc": "2.0",
            "id": 62,
            "method": "tools/call",
            "params": {
                "name": "run_goal",
                "arguments": { "goal": "block" }
            }
        });
        let dispatch = std::thread::spawn(move || {
            let _ = dispatch_request(&handler, request, worker_shutdown.as_ref(), &mut server);
            drop(server);
        });
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("backend should start");
        shutdown.store(true, Ordering::SeqCst);
        release_tx.send(()).expect("release backend");
        dispatch.join().expect("dispatch thread");

        let mut raw = String::new();
        client.read_to_string(&mut raw).expect("read response");
        let response = parse_http_response(&raw);
        assert_eq!(response.status, 503);
        assert_hardening_headers(&response);
        let value: Value = serde_json::from_str(&response.body).expect("shutdown json");
        assert_eq!(value["error"], "server is shutting down");
    }

    #[test]
    fn http_server_drop_is_prompt_with_idle_connection() {
        let backend = Arc::new(RecordingBackend::default());
        let server = LoopbackHttpServer::start(backend, TEST_TOKEN.to_string(), 0).expect("start");
        let port = server.port();
        let _idle = TcpStream::connect(("127.0.0.1", port)).expect("connect idle client");
        std::thread::sleep(Duration::from_millis(30));
        let started = Instant::now();
        drop(server);
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn http_server_drop_stops_promptly() {
        let backend = Arc::new(RecordingBackend::default());
        let server = LoopbackHttpServer::start(backend, TEST_TOKEN.to_string(), 0).expect("start");
        let port = server.port();
        let ping_body = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        let response = parse_http_response(&send_raw_request(port, &authorized_post(ping_body)));
        assert_eq!(response.status, 200);
        let started = Instant::now();
        drop(server);
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
