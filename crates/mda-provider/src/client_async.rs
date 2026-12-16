//! Cancellable async DeepSeek HTTP/SSE streaming client.
//!
//! The Tauri layer drives this client on its async runtime so a user cancel
//! (or a terminal plan action) can drop the in-flight HTTP response instead of
//! waiting for a blocked socket read. Limits, URL policy, error sanitization
//! and SSE decoding match the blocking client.
//!
//! The async client uses `reqwest` with rustls (no native-tls) and checks the
//! cancellation flags at least every 25 ms while waiting for headers, tokens,
//! or an error body.

use crate::client::{
    ensure_before_deadline, process_events, sanitize_error_text, StreamAction, MAX_RESPONSE_BYTES,
    MAX_SSE_BUFFER_BYTES,
};
use crate::{
    build_chat_request, ChatMessage, DeepSeekConfig, ProviderError, SseDecoder, StreamChunk,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(90);
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(25);
const ERROR_BODY_LIMIT_BYTES: usize = 4 * 1024;

/// Cancellable async streaming client for DeepSeek/OpenAI-compatible chat completions.
#[derive(Clone)]
pub struct DeepSeekAsyncClient {
    client: reqwest::Client,
    timeout: Duration,
    max_response_bytes: usize,
    max_event_bytes: usize,
}

impl DeepSeekAsyncClient {
    pub fn new() -> Result<Self, ProviderError> {
        Self::with_timeout(DEFAULT_TIMEOUT)
    }

    /// Build a client whose `timeout` is both the connect timeout and the
    /// wall-clock deadline for an entire `stream_chat` call.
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
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(timeout)
            .timeout(timeout)
            .user_agent("multidive-ai/0.1")
            .build()
            .map_err(|err| ProviderError::Network(sanitize_error_text(&err.to_string(), None)))?;
        Ok(Self {
            client,
            timeout,
            max_response_bytes,
            max_event_bytes,
        })
    }

    /// Stream a Chat Completions request, checking `user_cancel` and
    /// `session_stop` while waiting on the network. Dropping the in-flight
    /// response closes the connection promptly (within ~25 ms).
    ///
    /// Returns `Ok(())` on `[DONE]`, callback `StreamAction::Stop`, EOF, or
    /// cancellation; `Err` for configuration, HTTP, network, size or deadline
    /// failures with sanitized text.
    pub async fn stream_chat(
        &self,
        config: &DeepSeekConfig,
        messages: &[ChatMessage],
        user_cancel: &AtomicBool,
        session_stop: &AtomicBool,
        on_chunk: &mut (dyn FnMut(StreamChunk) -> Result<StreamAction, ProviderError> + Send),
    ) -> Result<(), ProviderError> {
        config.validate()?;
        if aborted(user_cancel, session_stop) {
            return Ok(());
        }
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

        let request = self
            .client
            .post(&url)
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {key}"))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .send();
        tokio::pin!(request);
        let mut response = loop {
            if aborted(user_cancel, session_stop) {
                return Ok(());
            }
            ensure_before_deadline(started, self.timeout, key)?;
            let tick = tokio::time::sleep(CANCEL_POLL_INTERVAL);
            tokio::pin!(tick);
            tokio::select! {
                biased;
                _ = &mut tick => { continue; }
                result = &mut request => {
                    match result {
                        Ok(response) => break response,
                        Err(err) => return Err(map_reqwest_error(&err, key)),
                    }
                }
            }
        };
        ensure_before_deadline(started, self.timeout, key)?;

        let status = response.status();
        if !status.is_success() {
            let body = read_error_body(
                &mut response,
                &started,
                self.timeout,
                user_cancel,
                session_stop,
            )
            .await?;
            if aborted(user_cancel, session_stop) {
                return Ok(());
            }
            return Err(ProviderError::Http {
                status: status.as_u16(),
                body: sanitize_error_text(&body, Some(key)),
            });
        }

        let mut decoder = SseDecoder::new();
        let mut total_bytes: usize = 0;
        loop {
            if aborted(user_cancel, session_stop) {
                return Ok(());
            }
            ensure_before_deadline(started, self.timeout, key)?;
            let chunk = match tokio::time::timeout(CANCEL_POLL_INTERVAL, response.chunk()).await {
                Ok(Ok(Some(chunk))) => chunk,
                Ok(Ok(None)) => break,
                Ok(Err(err)) => return Err(map_reqwest_error(&err, key)),
                Err(_) => continue,
            };
            ensure_before_deadline(started, self.timeout, key)?;
            total_bytes = total_bytes.saturating_add(chunk.len());
            if total_bytes > self.max_response_bytes {
                return Err(ProviderError::Network(format!(
                    "response size limit exceeded: read {} bytes (limit {} bytes)",
                    total_bytes, self.max_response_bytes
                )));
            }
            let events = decoder.push(&chunk);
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
        if !aborted(user_cancel, session_stop) {
            let remaining = decoder.finish();
            let _ = process_events(remaining, on_chunk)?;
        }
        Ok(())
    }
}

fn aborted(user_cancel: &AtomicBool, session_stop: &AtomicBool) -> bool {
    user_cancel.load(Ordering::Relaxed) || session_stop.load(Ordering::Relaxed)
}

fn map_reqwest_error(err: &reqwest::Error, key: &str) -> ProviderError {
    ProviderError::Network(sanitize_error_text(&err.to_string(), Some(key)))
}

async fn read_error_body(
    response: &mut reqwest::Response,
    started: &Instant,
    timeout: Duration,
    user_cancel: &AtomicBool,
    session_stop: &AtomicBool,
) -> Result<String, ProviderError> {
    let mut bytes = Vec::new();
    loop {
        if aborted(user_cancel, session_stop) {
            break;
        }
        if started.elapsed() >= timeout {
            break;
        }
        match tokio::time::timeout(CANCEL_POLL_INTERVAL, response.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                let remaining = ERROR_BODY_LIMIT_BYTES.saturating_sub(bytes.len());
                if remaining == 0 {
                    break;
                }
                let take = remaining.min(chunk.len());
                bytes.extend_from_slice(&chunk[..take]);
                if bytes.len() >= ERROR_BODY_LIMIT_BYTES || chunk.len() > take {
                    break;
                }
            }
            Ok(Ok(None)) | Ok(Err(_)) => break,
            Err(_) => continue,
        }
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::StreamAction;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;
    use std::thread;

    fn test_config(base_url: String) -> DeepSeekConfig {
        DeepSeekConfig {
            base_url,
            model: "deepseek-flash".to_string(),
            api_key: Some("test-key".to_string()),
            ..DeepSeekConfig::default()
        }
    }

    fn read_request(stream: &mut TcpStream) -> String {
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .expect("read timeout");
        let mut raw = Vec::new();
        let mut buf = [0_u8; 1024];
        let header_end = loop {
            let read = stream.read(&mut buf).expect("read request");
            assert!(read > 0);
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
                name.trim()
                    .eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        while raw.len() < header_end + content_length {
            let read = stream.read(&mut buf).expect("read body");
            if read == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..read]);
        }
        String::from_utf8_lossy(&raw).into_owned()
    }

    fn spawn_server<F>(handler: F) -> (String, thread::JoinHandle<()>)
    where
        F: FnOnce(TcpStream, String) + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let handle = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                let captured = read_request(&mut stream);
                handler(stream, captured);
            }
        });
        (format!("http://127.0.0.1:{port}"), handle)
    }

    fn sse_response(parts: Vec<String>) -> impl FnOnce(TcpStream, String) + Send + 'static {
        move |mut stream, _| {
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            );
            for part in parts {
                if stream.write_all(part.as_bytes()).is_err() {
                    break;
                }
                let _ = stream.flush();
            }
            let _ = stream.shutdown(std::net::Shutdown::Write);
        }
    }

    #[test]
    fn async_streams_sse_and_sends_request() {
        let response = sse_response(vec![
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"rt\"}}]}\r\n\r\n".to_string(),
            "data: {\"choices\":[{\"delta\":{\"content\":\"Olá \"}}]}\n\n".to_string(),
            "data: {\"choices\":[{\"delta\":{\"content\":\"mundo\"}}]}\n\n".to_string(),
            "data: [DONE]\n\n".to_string(),
        ]);
        let (base_url, handle) = spawn_server(response);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let client = DeepSeekAsyncClient::with_timeout(Duration::from_secs(5)).unwrap();
        let cancel = AtomicBool::new(false);
        let stop = AtomicBool::new(false);
        let mut chunks = Vec::new();
        let result = rt.block_on(client.stream_chat(
            &test_config(base_url),
            &[
                ChatMessage::system("plan"),
                ChatMessage::user_with_image("goal", "image/jpeg", b"abc"),
            ],
            &cancel,
            &stop,
            &mut |chunk| {
                chunks.push(chunk);
                Ok(StreamAction::Continue)
            },
        ));
        result.expect("stream succeeds");
        handle.join().expect("server thread");
        assert_eq!(chunks.len(), 4);
        assert!(matches!(chunks[3], StreamChunk::Done));
        let mut content = String::new();
        for chunk in &chunks[1..3] {
            if let StreamChunk::Delta(delta) = chunk {
                content.push_str(delta.content.as_deref().unwrap_or_default());
            }
        }
        assert_eq!(content, "Olá mundo");
    }

    #[test]
    fn pre_cancelled_stream_sends_no_request() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let port = listener.local_addr().expect("addr").port();
        let base_url = format!("http://127.0.0.1:{port}");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let client = DeepSeekAsyncClient::with_timeout(Duration::from_secs(5)).unwrap();
        for (cancel_flag, stop_flag) in [(true, false), (false, true)] {
            let cancel = AtomicBool::new(cancel_flag);
            let stop = AtomicBool::new(stop_flag);
            let mut seen = 0;
            rt.block_on(client.stream_chat(
                &test_config(base_url.clone()),
                &[ChatMessage::user_text("hi")],
                &cancel,
                &stop,
                &mut |_| {
                    seen += 1;
                    Ok(StreamAction::Continue)
                },
            ))
            .expect("pre-aborted stream is ok");
            assert_eq!(seen, 0);
            match listener.accept() {
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                other => panic!("pre-cancelled stream opened a connection: {other:?}"),
            }
        }
    }

    #[test]
    fn cancel_interrupts_stalled_body_read_promptly() {
        let handler = |mut stream: TcpStream, _: String| {
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            );
            let _ =
                stream.write_all(b"data: {\"choices\":[{\"delta\":{\"content\":\"first\"}}]}\n\n");
            let _ = stream.flush();
            thread::sleep(Duration::from_millis(700));
        };
        let (base_url, handle) = spawn_server(handler);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let client = DeepSeekAsyncClient::with_timeout(Duration::from_secs(5)).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = AtomicBool::new(false);
        let cancel_thread = cancel.clone();
        let canceller = thread::spawn(move || {
            thread::sleep(Duration::from_millis(80));
            cancel_thread.store(true, Ordering::Relaxed);
        });
        let started = Instant::now();
        let mut seen = 0;
        rt.block_on(client.stream_chat(
            &test_config(base_url),
            &[ChatMessage::user_text("hi")],
            &cancel,
            &stop,
            &mut |_chunk| {
                seen += 1;
                Ok(StreamAction::Continue)
            },
        ))
        .expect("cancel is ok");
        let elapsed = started.elapsed();
        canceller.join().expect("canceller");
        handle.join().expect("server thread");
        assert_eq!(seen, 1);
        assert!(
            elapsed < Duration::from_millis(450),
            "cancel took too long: {elapsed:?}"
        );
    }

    #[test]
    fn cancel_interrupts_waiting_for_response_headers() {
        let handler = |mut stream: TcpStream, _: String| {
            thread::sleep(Duration::from_millis(700));
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        };
        let (base_url, handle) = spawn_server(handler);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let client = DeepSeekAsyncClient::with_timeout(Duration::from_secs(5)).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = AtomicBool::new(false);
        let cancel_thread = cancel.clone();
        let canceller = thread::spawn(move || {
            thread::sleep(Duration::from_millis(80));
            cancel_thread.store(true, Ordering::Relaxed);
        });
        let started = Instant::now();
        rt.block_on(client.stream_chat(
            &test_config(base_url),
            &[ChatMessage::user_text("hi")],
            &cancel,
            &stop,
            &mut |_| Ok(StreamAction::Continue),
        ))
        .expect("cancel is ok");
        let elapsed = started.elapsed();
        canceller.join().expect("canceller");
        handle.join().expect("server thread");
        assert!(
            elapsed < Duration::from_millis(450),
            "cancel took too long: {elapsed:?}"
        );
    }

    #[test]
    fn async_caps_response_bytes_and_sanitizes_http_errors() {
        let big = "data: ".to_string() + &"x".repeat(200) + "\n\n";
        let response = sse_response(vec![big; 40]);
        let (base_url, handle) = spawn_server(response);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let client = DeepSeekAsyncClient::with_limits(Duration::from_secs(5), 128, 4096).unwrap();
        let cancel = AtomicBool::new(false);
        let stop = AtomicBool::new(false);
        let err = rt
            .block_on(client.stream_chat(
                &test_config(base_url),
                &[ChatMessage::user_text("hi")],
                &cancel,
                &stop,
                &mut |_| Ok(StreamAction::Continue),
            ))
            .expect_err("cap should trip");
        handle.join().expect("server thread");
        let text = err.to_string();
        assert!(text.contains("limit"), "unexpected error: {text}");
        assert!(!text.contains("test-key"));
    }

    #[test]
    fn async_http_error_body_is_sanitized_and_bounded() {
        let body = format!(
            "{{\"error\":\"bad key sk-asyncsecret123456 Bearer token-value {}\"}}",
            "y".repeat(600)
        );
        let (base_url, handle) = spawn_server(move |mut stream, _| {
            let response = format!(
                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
        });
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let client = DeepSeekAsyncClient::with_timeout(Duration::from_secs(5)).unwrap();
        let cancel = AtomicBool::new(false);
        let stop = AtomicBool::new(false);
        let err = rt
            .block_on(client.stream_chat(
                &test_config(base_url),
                &[ChatMessage::user_text("hi")],
                &cancel,
                &stop,
                &mut |_| Ok(StreamAction::Continue),
            ))
            .expect_err("401");
        handle.join().expect("server thread");
        match &err {
            ProviderError::Http { status, body } => {
                assert_eq!(*status, 401);
                assert!(body.chars().count() <= 300);
                assert!(!body.contains("sk-asyncsecret123456"));
                assert!(!body.contains("token-value"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }
}
