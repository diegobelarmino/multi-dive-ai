//! Blocking DeepSeek HTTP/SSE streaming client.
//!
//! The client keeps credentials out of logs and error values: transport and
//! HTTP error text is sanitized (API keys, `Bearer` tokens and `sk-...`
//! patterns are redacted) and capped before it reaches callers.

use crate::{
    build_chat_request, parse_stream_chunk, ChatMessage, DeepSeekConfig, ProviderError, SseDecoder,
    SseEvent, StreamChunk,
};
use std::io::Read;
use std::time::{Duration, Instant};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(90);
const READ_BUFFER_BYTES: usize = 8 * 1024;
const ERROR_BODY_LIMIT_BYTES: usize = 4 * 1024;
const ERROR_TEXT_LIMIT_CHARS: usize = 300;

/// Default maximum response body bytes read from a streaming request (2 MiB).
pub const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
/// Default maximum buffered/line SSE bytes retained by the decoder (1 MiB).
pub const MAX_SSE_BUFFER_BYTES: usize = 1024 * 1024;

/// Callback decision after observing a streaming delta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamAction {
    Continue,
    Stop,
}

/// Blocking streaming client for DeepSeek/OpenAI-compatible chat completions.
pub struct DeepSeekClient {
    agent: ureq::Agent,
    timeout: Duration,
    max_response_bytes: usize,
    max_event_bytes: usize,
}

impl DeepSeekClient {
    pub fn new() -> Result<Self, ProviderError> {
        Self::with_timeout(DEFAULT_TIMEOUT)
    }

    /// Build a client whose per-operation timeout is also the wall-clock
    /// deadline for an entire `stream_chat` call.
    pub fn with_timeout(timeout: Duration) -> Result<Self, ProviderError> {
        Self::build(timeout, MAX_RESPONSE_BYTES, MAX_SSE_BUFFER_BYTES)
    }

    #[cfg(test)]
    fn with_limits(
        timeout: Duration,
        max_response_bytes: usize,
        max_event_bytes: usize,
    ) -> Result<Self, ProviderError> {
        Self::build(timeout, max_response_bytes, max_event_bytes)
    }

    fn build(
        timeout: Duration,
        max_response_bytes: usize,
        max_event_bytes: usize,
    ) -> Result<Self, ProviderError> {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(timeout)
            .timeout_read(timeout)
            .timeout_write(timeout)
            .redirects(0)
            .user_agent("multidive-ai/0.1")
            .build();
        Ok(Self {
            agent,
            timeout,
            max_response_bytes,
            max_event_bytes,
        })
    }

    /// Blocking streaming Chat Completions request. Calls `on_chunk` for each parsed
    /// `StreamChunk::Delta` and once for `StreamChunk::Done` (`[DONE]`); stops reading
    /// and returns `Ok(())` when the callback returns `StreamAction::Stop` or `[DONE]`
    /// arrives.
    pub fn stream_chat(
        &self,
        config: &DeepSeekConfig,
        messages: &[ChatMessage],
        on_chunk: &mut dyn FnMut(StreamChunk) -> Result<StreamAction, ProviderError>,
    ) -> Result<(), ProviderError> {
        config.validate()?;
        let payload = build_chat_request(config, messages, true)?;
        let key = config
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .ok_or(ProviderError::MissingApiKey)?;
        let body = serde_json::to_string(&payload)
            .map_err(|err| ProviderError::InvalidJson(err.to_string()))?;
        let url = config.chat_completions_url();
        let started = Instant::now();

        let response = match self
            .agent
            .post(&url)
            .set("Authorization", &format!("Bearer {key}"))
            .set("Content-Type", "application/json")
            .send_string(&body)
        {
            Ok(response) => response,
            Err(ureq::Error::Status(status, response)) => {
                ensure_before_deadline(started, self.timeout, key)?;
                let body = read_capped_body(response, ERROR_BODY_LIMIT_BYTES);
                ensure_before_deadline(started, self.timeout, key)?;
                return Err(ProviderError::Http {
                    status,
                    body: sanitize_error_text(&body, Some(key)),
                });
            }
            Err(err) => {
                let message = sanitize_error_text(&err.to_string(), Some(key));
                return Err(ProviderError::Network(message));
            }
        };
        ensure_before_deadline(started, self.timeout, key)?;

        let mut reader = response.into_reader();
        let mut decoder = SseDecoder::new();
        let mut buffer = [0_u8; READ_BUFFER_BYTES];
        let mut total_bytes: usize = 0;
        loop {
            ensure_before_deadline(started, self.timeout, key)?;
            let read = reader.read(&mut buffer).map_err(|err| {
                ProviderError::Network(sanitize_error_text(&err.to_string(), Some(key)))
            })?;
            ensure_before_deadline(started, self.timeout, key)?;
            if read == 0 {
                break;
            }
            total_bytes = total_bytes.saturating_add(read);
            if total_bytes > self.max_response_bytes {
                return Err(ProviderError::Network(format!(
                    "response size limit exceeded: read {} bytes (limit {} bytes)",
                    total_bytes, self.max_response_bytes
                )));
            }
            let events = decoder.push(&buffer[..read]);
            let buffered = decoder.buffered_bytes();
            if buffered > self.max_event_bytes {
                return Err(ProviderError::Network(format!(
                    "SSE buffer limit exceeded: {} bytes buffered (limit {} bytes)",
                    buffered, self.max_event_bytes
                )));
            }
            if process_events(events, on_chunk)? {
                return Ok(());
            }
        }
        let remaining = decoder.finish();
        let _ = process_events(remaining, on_chunk)?;
        Ok(())
    }
}

pub(crate) fn ensure_before_deadline(
    started: Instant,
    limit: Duration,
    key: &str,
) -> Result<(), ProviderError> {
    let elapsed = started.elapsed();
    if elapsed >= limit {
        let message = format!(
            "stream deadline exceeded after {} ms (limit {} ms)",
            elapsed.as_millis(),
            limit.as_millis()
        );
        return Err(ProviderError::Network(sanitize_error_text(
            &message,
            Some(key),
        )));
    }
    Ok(())
}

/// Process decoded SSE events. Returns `Ok(true)` when streaming should end.
pub(crate) fn process_events(
    events: Vec<SseEvent>,
    on_chunk: &mut dyn FnMut(StreamChunk) -> Result<StreamAction, ProviderError>,
) -> Result<bool, ProviderError> {
    for event in events {
        if event.data.trim().is_empty() {
            continue;
        }
        match parse_stream_chunk(&event.data)? {
            StreamChunk::Delta(delta) => {
                if on_chunk(StreamChunk::Delta(delta))? == StreamAction::Stop {
                    return Ok(true);
                }
            }
            StreamChunk::Done => {
                let _ = on_chunk(StreamChunk::Done)?;
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn read_capped_body(response: ureq::Response, limit: usize) -> String {
    let mut bytes = Vec::new();
    let mut reader = response.into_reader().take(limit as u64);
    let _ = reader.read_to_end(&mut bytes);
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Redact secrets and truncate error text returned to callers.
pub(crate) fn sanitize_error_text(input: &str, api_key: Option<&str>) -> String {
    let mut text = input.to_string();
    if let Some(key) = api_key.map(str::trim).filter(|key| !key.is_empty()) {
        text = text.replace(key, "[redacted]");
    }
    text = redact_bearer(&text);
    text = redact_sk_tokens(&text);
    text = redact_github_tokens(&text);
    truncate_chars(&text, ERROR_TEXT_LIMIT_CHARS)
}

fn github_token_prefix_len(rest: &str) -> Option<usize> {
    if rest.starts_with("github_pat_") {
        return Some("github_pat_".len());
    }
    let bytes = rest.as_bytes();
    if bytes.len() >= 4
        && bytes[0] == b'g'
        && bytes[1] == b'h'
        && matches!(bytes[2], b'p' | b'o' | b'u' | b's' | b'r')
        && bytes[3] == b'_'
    {
        return Some(4);
    }
    None
}

/// Redact GitHub tokens (`ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_`, `github_pat_`
/// followed by at least 8 token characters) without echoing any token part.
fn redact_github_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    while cursor < input.len() {
        let rest = &input[cursor..];
        if let Some(prefix_len) = github_token_prefix_len(rest) {
            let boundary = cursor == 0 || {
                let previous = input[..cursor].chars().next_back().unwrap_or(' ');
                !(previous.is_ascii_alphanumeric() || previous == '_')
            };
            if boundary {
                let tail = &rest[prefix_len..];
                let tail_len = tail
                    .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                    .unwrap_or(tail.len());
                if tail_len >= 8 {
                    out.push_str("[redacted]");
                    cursor += prefix_len + tail_len;
                    continue;
                }
            }
        }
        if let Some(ch) = rest.chars().next() {
            out.push(ch);
            cursor += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn redact_bearer(input: &str) -> String {
    const NEEDLE: &str = "bearer ";
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(rel) = lower[cursor..].find(NEEDLE) {
        let start = cursor + rel;
        let token_start = start + NEEDLE.len();
        out.push_str(&input[cursor..token_start]);
        let rest = &input[token_start..];
        let token_len = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | '}' | ']'))
            .unwrap_or(rest.len());
        if token_len == 0 {
            cursor = token_start;
            continue;
        }
        out.push_str("[redacted]");
        cursor = token_start + token_len;
    }
    out.push_str(&input[cursor..]);
    out
}

fn redact_sk_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(rel) = input[cursor..].find("sk-") {
        let start = cursor + rel;
        out.push_str(&input[cursor..start]);
        let rest = &input[start + "sk-".len()..];
        let token_len = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-')))
            .unwrap_or(rest.len());
        if token_len == 0 {
            out.push_str("sk-");
            cursor = start + "sk-".len();
            continue;
        }
        out.push_str("[redacted]");
        cursor = start + "sk-".len() + token_len;
    }
    out.push_str(&input[cursor..]);
    out
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    match input.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => input[..byte_idx].to_string(),
        None => input.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::StreamDelta;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::mpsc;
    use std::thread;

    struct CapturedRequest {
        head: String,
        body: String,
    }

    fn read_http_request(stream: &mut TcpStream) -> CapturedRequest {
        let mut raw = Vec::new();
        let mut buf = [0_u8; 1024];
        let header_end = loop {
            let read = stream.read(&mut buf).expect("read request");
            assert!(read > 0, "client closed before sending headers");
            raw.extend_from_slice(&buf[..read]);
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let head = String::from_utf8_lossy(&raw[..header_end]).into_owned();
        let content_length = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                if name.trim().eq_ignore_ascii_case("content-length") {
                    value.trim().parse::<usize>().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);
        while raw.len() < header_end + content_length {
            let read = stream.read(&mut buf).expect("read body");
            assert!(read > 0, "client closed before sending full body");
            raw.extend_from_slice(&buf[..read]);
        }
        let body =
            String::from_utf8_lossy(&raw[header_end..header_end + content_length]).into_owned();
        CapturedRequest { head, body }
    }

    fn spawn_mock_server(
        response_parts: Vec<Vec<u8>>,
        delay_between_parts: Duration,
    ) -> (
        String,
        mpsc::Receiver<CapturedRequest>,
        thread::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        let port = listener.local_addr().expect("local addr").port();
        let (tx, rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("set read timeout");
            stream
                .set_write_timeout(Some(Duration::from_secs(2)))
                .expect("set write timeout");
            let captured = read_http_request(&mut stream);
            let _ = tx.send(captured);
            for (idx, part) in response_parts.iter().enumerate() {
                if idx > 0 && !delay_between_parts.is_zero() {
                    thread::sleep(delay_between_parts);
                }
                if stream.write_all(part).is_err() {
                    break;
                }
                if stream.flush().is_err() {
                    break;
                }
            }
            let _ = stream.shutdown(std::net::Shutdown::Write);
        });
        (format!("http://127.0.0.1:{port}"), rx, handle)
    }

    fn sse_response_header() -> Vec<u8> {
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n".to_vec()
    }

    fn test_config(base_url: String) -> DeepSeekConfig {
        DeepSeekConfig {
            base_url,
            model: "deepseek-flash".to_string(),
            api_key: Some("test-key".to_string()),
            ..DeepSeekConfig::default()
        }
    }

    #[test]
    fn streams_chunked_sse_and_sends_expected_request() {
        let response = sse_response_header();
        // Reasoning event using CRLF and a multi-byte character split across writes.
        let reasoning_event =
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"pensé\"}}]}\r\n\r\n";
        // Content deltas split mid-JSON and mixed line endings.
        let content_event_1 = "data: {\"choices\":[{\"delta\":{\"content\":\"Hola\"}}]}\n\n";
        let content_event_2 =
            "data: {\"choices\":[{\"delta\":{\"content\":\" \u{1f30d}\"}}]}\r\n\r\n";
        let done_event = "data: [DONE]\r\n\r\n";

        // Deliberately awkward write boundaries.
        let reasoning_bytes = reasoning_event.as_bytes();
        let e_acute = reasoning_bytes
            .windows(2)
            .position(|w| w == "é".as_bytes())
            .expect("utf8 char present");
        let split_1 = e_acute + 1;
        let content_bytes = content_event_2.as_bytes();
        let emoji_pos = content_bytes
            .windows(4)
            .position(|w| w == "\u{1f30d}".as_bytes())
            .expect("emoji present");

        let mut parts = vec![response];
        parts.push(reasoning_bytes[..split_1].to_vec());
        parts.push(reasoning_bytes[split_1..].to_vec());
        parts.push(content_event_1.as_bytes()[..20].to_vec());
        parts.push(content_event_1.as_bytes()[20..].to_vec());
        parts.push(content_bytes[..emoji_pos + 2].to_vec());
        parts.push(content_bytes[emoji_pos + 2..].to_vec());
        // Split the final `[DONE]` event mid-JSON-ish to exercise the trailing decoder buffer.
        let done_bytes = done_event.as_bytes();
        let done_split = done_bytes.len() / 2;
        parts.push(done_bytes[..done_split].to_vec());
        parts.push(done_bytes[done_split..].to_vec());

        let (base_url, rx, handle) = spawn_mock_server(parts, Duration::from_millis(2));
        let config = test_config(base_url);
        let messages = vec![
            ChatMessage::system("You plan actions"),
            ChatMessage::user_with_image("What is on screen?", "image/jpeg", b"abc"),
        ];

        let client = DeepSeekClient::with_timeout(Duration::from_secs(5)).unwrap();
        let mut chunks = Vec::new();
        client
            .stream_chat(&config, &messages, &mut |chunk| {
                chunks.push(chunk);
                Ok(StreamAction::Continue)
            })
            .expect("streaming succeeds");

        let captured = rx.recv_timeout(Duration::from_secs(5)).expect("captured");
        handle.join().expect("server thread");

        assert!(captured
            .head
            .to_ascii_lowercase()
            .contains("authorization: bearer test-key"));
        assert!(captured.head.contains("POST /chat/completions HTTP/1.1"));
        let payload: serde_json::Value =
            serde_json::from_str(&captured.body).expect("valid request JSON");
        assert_eq!(payload["model"], "deepseek-flash");
        assert_eq!(payload["stream"], true);
        assert_eq!(payload["thinking"]["type"], "disabled");
        assert!(payload["messages"][1]["content"][1]["image_url"]["url"]
            .as_str()
            .expect("image url")
            .starts_with("data:image/jpeg;base64,"));

        assert_eq!(chunks.len(), 4, "reasoning + 2 content + done: {chunks:?}");
        match &chunks[0] {
            StreamChunk::Delta(delta) => {
                assert_eq!(delta.reasoning.as_deref(), Some("pensé"));
            }
            other => panic!("unexpected first chunk: {other:?}"),
        }
        let mut content = String::new();
        for chunk in &chunks[1..3] {
            match chunk {
                StreamChunk::Delta(delta) => {
                    content.push_str(delta.content.as_deref().unwrap_or_default());
                }
                other => panic!("unexpected content chunk: {other:?}"),
            }
        }
        assert_eq!(content, "Hola \u{1f30d}");
        assert_eq!(chunks[3], StreamChunk::Done);
    }

    #[test]
    fn early_stop_returns_without_waiting_for_done() {
        let header = sse_response_header();
        let first = b"data: {\"choices\":[{\"delta\":{\"content\":\"first\"}}]}\n\n".to_vec();
        let trailing =
            b"data: {\"choices\":[{\"delta\":{\"content\":\"later\"}}]}\n\ndata: [DONE]\n\n"
                .to_vec();
        let (base_url, rx, handle) =
            spawn_mock_server(vec![header, first, trailing], Duration::from_millis(50));
        let config = test_config(base_url);
        let client = DeepSeekClient::with_timeout(Duration::from_secs(5)).unwrap();

        let mut seen = Vec::new();
        let mut calls = 0;
        let started = std::time::Instant::now();
        client
            .stream_chat(&config, &[ChatMessage::user_text("hi")], &mut |chunk| {
                calls += 1;
                seen.push(chunk);
                Ok(StreamAction::Stop)
            })
            .expect("stop is ok");
        let elapsed = started.elapsed();

        assert_eq!(calls, 1);
        assert_eq!(
            seen,
            vec![StreamChunk::Delta(StreamDelta {
                content: Some("first".to_string()),
                reasoning: None,
                finish_reason: None,
            })]
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "took too long: {elapsed:?}"
        );
        let _ = rx.recv_timeout(Duration::from_secs(5)).expect("captured");
        handle.join().expect("server thread exits");
    }

    #[test]
    fn response_byte_cap_exceeded_returns_sanitized_network_error() {
        let header = sse_response_header();
        let mut filler = b"data: ".to_vec();
        filler.extend(std::iter::repeat_n(b'a', 600));
        let (base_url, rx, handle) = spawn_mock_server(vec![header, filler], Duration::ZERO);
        let mut config = test_config(base_url);
        config.api_key = Some("sk-hidden-key-123456".to_string());
        let client = DeepSeekClient::with_limits(Duration::from_secs(2), 256, 1024).unwrap();

        let err = client
            .stream_chat(&config, &[ChatMessage::user_text("hi")], &mut |_| {
                Ok(StreamAction::Continue)
            })
            .expect_err("response cap should fail");

        let _ = rx.recv_timeout(Duration::from_secs(5)).expect("captured");
        handle.join().expect("server thread");
        match &err {
            ProviderError::Network(message) => {
                assert!(message.contains("limit"), "message: {message}");
                assert!(!message.contains("sk-hidden-key-123456"));
                assert!(!message.contains("sk-"));
                assert!(message.chars().count() <= 300);
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn sse_buffer_cap_exceeded_returns_network_error() {
        let header = sse_response_header();
        let mut unterminated = b"data: ".to_vec();
        unterminated.extend(std::iter::repeat_n(b'a', 600));
        let (base_url, rx, handle) = spawn_mock_server(vec![header, unterminated], Duration::ZERO);
        let config = test_config(base_url);
        let client = DeepSeekClient::with_limits(Duration::from_secs(2), 1024 * 1024, 256).unwrap();

        let err = client
            .stream_chat(&config, &[ChatMessage::user_text("hi")], &mut |_| {
                Ok(StreamAction::Continue)
            })
            .expect_err("SSE buffer cap should fail");

        let _ = rx.recv_timeout(Duration::from_secs(5)).expect("captured");
        handle.join().expect("server thread");
        match &err {
            ProviderError::Network(message) => {
                assert!(message.contains("SSE buffer limit"), "message: {message}");
                assert!(message.contains("limit"), "message: {message}");
                assert!(!message.contains("test-key"));
                assert!(message.chars().count() <= 300);
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn stream_deadline_bounds_slow_drip() {
        let header = sse_response_header();
        let event = b"data: {\"choices\":[{\"delta\":{\"content\":\"drip\"}}]}\r\n\r\n".to_vec();
        let mut parts = vec![header];
        parts.extend(std::iter::repeat_n(event, 12));
        let (base_url, rx, handle) = spawn_mock_server(parts, Duration::from_millis(40));
        let mut config = test_config(base_url);
        config.api_key = Some("sk-hidden-key-123456".to_string());
        let client =
            DeepSeekClient::with_limits(Duration::from_millis(150), 1024 * 1024, 1024 * 1024)
                .unwrap();

        let started = std::time::Instant::now();
        let mut received = 0_usize;
        let err = client
            .stream_chat(&config, &[ChatMessage::user_text("hi")], &mut |_| {
                received += 1;
                Ok(StreamAction::Continue)
            })
            .expect_err("slow drip must hit deadline");
        let elapsed = started.elapsed();

        assert!(
            elapsed < Duration::from_secs(2),
            "deadline test took too long: {elapsed:?}"
        );
        assert!(received < 12, "should stop before full drip: {received}");
        match &err {
            ProviderError::Network(message) => {
                let lower = message.to_ascii_lowercase();
                assert!(
                    lower.contains("deadline")
                        || lower.contains("timed out")
                        || lower.contains("timeout"),
                    "unexpected message: {message}"
                );
                assert!(!message.contains("sk-hidden-key-123456"));
                assert!(!message.contains("sk-"));
                assert!(message.chars().count() <= 300);
            }
            other => panic!("unexpected error: {other:?}"),
        }
        let _ = rx.recv_timeout(Duration::from_secs(5)).expect("captured");
        handle.join().expect("server thread");
    }

    #[test]
    fn http_error_body_is_sanitized_and_truncated() {
        let body = format!(
            "{{\"error\":\"bad key sk-supersecret123456 Bearer secret-token-value {}\"}}",
            "x".repeat(600)
        );
        let response = format!(
            "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .into_bytes();
        let (base_url, rx, handle) = spawn_mock_server(vec![response], Duration::ZERO);
        let config = test_config(base_url);
        let client = DeepSeekClient::with_timeout(Duration::from_secs(5)).unwrap();

        let err = client
            .stream_chat(&config, &[ChatMessage::user_text("hi")], &mut |_| {
                Ok(StreamAction::Continue)
            })
            .expect_err("401 is an error");

        let _ = rx.recv_timeout(Duration::from_secs(5)).expect("captured");
        handle.join().expect("server thread");

        match &err {
            ProviderError::Http { status, body } => {
                assert_eq!(*status, 401);
                assert!(body.chars().count() <= 300);
                assert!(!body.contains("sk-supersecret123456"), "body: {body}");
                assert!(!body.contains("secret-token-value"), "body: {body}");
                assert!(body.contains("[redacted]"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
        let rendered = err.to_string();
        assert!(!rendered.contains("sk-supersecret123456"));
        assert!(!rendered.contains("secret-token-value"));
        assert!(rendered.len() <= 320);
    }

    #[test]
    fn callback_errors_propagate_unchanged() {
        let header = sse_response_header();
        let delta = b"data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n\n".to_vec();
        let (base_url, _rx, handle) = spawn_mock_server(vec![header, delta], Duration::ZERO);
        let config = test_config(base_url);
        let client = DeepSeekClient::with_timeout(Duration::from_secs(5)).unwrap();
        let expected = ProviderError::Api("callback failed".to_string());
        let err = client
            .stream_chat(&config, &[ChatMessage::user_text("hi")], &mut |_| {
                Err(ProviderError::Api("callback failed".to_string()))
            })
            .expect_err("callback error should surface");
        assert_eq!(err, expected);
        handle.join().expect("server thread");
    }

    #[test]
    fn sanitize_redacts_secrets_and_truncates() {
        let key = "sk-live-1234567890";
        let input = format!(
            "Bearer abc.def said {key} and sk-othertoken more {}",
            "y".repeat(400)
        );
        let out = sanitize_error_text(&input, Some(key));
        assert!(!out.contains(key));
        assert!(!out.contains("abc.def"));
        assert!(!out.contains("sk-othertoken"));
        assert!(out.chars().count() <= 300);
        assert_eq!(
            sanitize_error_text("Authorization: Bearer hidden", None),
            "Authorization: Bearer [redacted]"
        );
    }

    #[test]
    fn sanitize_redacts_github_tokens_without_echo() {
        let tokens: Vec<String> = [
            ("ghp_", "LeakMarker0123456789abcdef"),
            ("gho_", "LeakMarker0123456789"),
            ("ghu_", "LeakMarker0123456789"),
            ("ghs_", "LeakMarker0123456789"),
            ("ghr_", "LeakMarker0123456789"),
            ("github_pat_", "11LeakMarker0123456789_abcdefghij"),
        ]
        .into_iter()
        .map(|(prefix, tail)| format!("{prefix}{tail}"))
        .collect();
        for token in &tokens {
            let input = format!("request failed with credential {token} in header");
            let out = sanitize_error_text(&input, None);
            assert!(!out.contains(token.as_str()), "token echoed: {out}");
            assert!(!out.contains("LeakMarker"), "token part echoed: {out}");
            assert!(
                out.contains("[redacted]"),
                "missing redaction marker: {out}"
            );
        }
        // Short lookalikes and embedded non-boundary text are left unchanged.
        let short = format!("{}{}", "ghp_", "short");
        assert_eq!(sanitize_error_text(&short, None), short);
        let embedded = format!("x{}{}", "ghp_", "LeakMarker0123456789");
        assert_eq!(sanitize_error_text(&embedded, None), embedded);
    }
}
