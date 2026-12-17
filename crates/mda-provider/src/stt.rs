//! Speech-to-text provider (OpenAI Whisper / ElevenLabs Scribe) for voice input.
//!
//! Configuration resolves from environment variables with an optional stored
//! key supplied by the caller (OS credential store). The API key is redacted
//! from `Debug` output and never included in returned errors.

use crate::client::sanitize_error_text;
use crate::is_allowed_base_url;
use crate::ProviderError;
use std::fmt;
use std::io::Read;
use std::time::{Duration, Instant};

pub const DEFAULT_OPENAI_STT_URL: &str = "https://api.openai.com/v1/audio/transcriptions";
pub const DEFAULT_OPENAI_STT_MODEL: &str = "whisper-1";
pub const DEFAULT_ELEVENLABS_STT_URL: &str = "https://api.elevenlabs.io/v1/speech-to-text";
pub const DEFAULT_ELEVENLABS_STT_MODEL: &str = "scribe_v1";

/// Maximum multipart request body sent to the STT provider (4 MiB).
pub const MAX_STT_REQUEST_BYTES: usize = 4 * 1024 * 1024;
/// Maximum response body read from the STT provider (512 KiB).
pub const MAX_STT_RESPONSE_BYTES: usize = 512 * 1024;
const STT_ERROR_BODY_LIMIT_BYTES: usize = 4 * 1024;
/// Maximum characters kept from a successful transcript.
pub const MAX_TRANSCRIPT_CHARS: usize = 4000;
/// Default local `whisper-server` inference path.
pub const WHISPER_DEFAULT_INFERENCE_PATH: &str = "/inference";
/// Length of the random hex suffix in a hardened per-launch inference path.
pub const WHISPER_INFERENCE_HEX_LEN: usize = 16;
/// Bounds applied to STT API keys (same rules as the stored-key validator).
pub const MIN_STT_API_KEY_CHARS: usize = 8;
pub const MAX_STT_API_KEY_CHARS: usize = 512;
const STT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const STT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const STT_BOUNDARY: &str = "multidive-stt-boundary-2f6b4c8e1a9d4f7b";
const WHISPER_LOCAL_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const WHISPER_LOCAL_READ_TIMEOUT: Duration = Duration::from_secs(60);
const WHISPER_LOCAL_BOUNDARY: &str = "multidive-whisper-boundary-7a3c5e9b2d4f6a8c";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SttProvider {
    OpenAI,
    ElevenLabs,
}

impl SttProvider {
    /// Parse `MDA_STT_PROVIDER`; unknown or missing values default to OpenAI.
    pub fn parse(raw: Option<&str>) -> Self {
        match raw
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("elevenlabs") => Self::ElevenLabs,
            _ => Self::OpenAI,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAI => "openai",
            Self::ElevenLabs => "elevenlabs",
        }
    }

    pub fn default_url(self) -> &'static str {
        match self {
            Self::OpenAI => DEFAULT_OPENAI_STT_URL,
            Self::ElevenLabs => DEFAULT_ELEVENLABS_STT_URL,
        }
    }

    pub fn default_model(self) -> &'static str {
        match self {
            Self::OpenAI => DEFAULT_OPENAI_STT_MODEL,
            Self::ElevenLabs => DEFAULT_ELEVENLABS_STT_MODEL,
        }
    }

    fn provider_env_var(self) -> &'static str {
        match self {
            Self::OpenAI => "OPENAI_API_KEY",
            Self::ElevenLabs => "ELEVENLABS_API_KEY",
        }
    }

    fn model_field(self) -> &'static str {
        match self {
            Self::OpenAI => "model",
            Self::ElevenLabs => "model_id",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SttKeySource {
    Env,
    Store,
    Missing,
}

impl SttKeySource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Env => "env",
            Self::Store => "store",
            Self::Missing => "missing",
        }
    }
}

/// STT provider configuration. `Debug` redacts the API key.
#[derive(Clone)]
pub struct SttConfig {
    pub provider: SttProvider,
    pub url: String,
    pub model: String,
    pub api_key: Option<String>,
    pub key_source: SttKeySource,
}

impl fmt::Debug for SttConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SttConfig")
            .field("provider", &self.provider)
            .field("url", &self.url)
            .field("model", &self.model)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("key_source", &self.key_source)
            .finish()
    }
}

impl Default for SttConfig {
    fn default() -> Self {
        Self {
            provider: SttProvider::OpenAI,
            url: DEFAULT_OPENAI_STT_URL.to_string(),
            model: DEFAULT_OPENAI_STT_MODEL.to_string(),
            api_key: None,
            key_source: SttKeySource::Missing,
        }
    }
}

impl SttConfig {
    pub fn from_env() -> Self {
        Self::from_env_with_stored_key(None)
    }

    /// Resolve from environment variables, falling back to `stored_key` when
    /// no environment key is present. Key precedence: `STT_API_KEY`, then
    /// `OPENAI_API_KEY`/`ELEVENLABS_API_KEY` for the selected provider, then
    /// the stored key.
    pub fn from_env_with_stored_key(stored_key: Option<String>) -> Self {
        Self::resolve(|name| std::env::var(name).ok(), stored_key)
    }

    /// Pure resolution used by [`Self::from_env_with_stored_key`] and tests.
    pub fn resolve<F>(lookup: F, stored_key: Option<String>) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let env = |name: &str| {
            lookup(name)
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        };
        let provider = SttProvider::parse(env("MDA_STT_PROVIDER").as_deref());
        let url = env("STT_API_URL").unwrap_or_else(|| provider.default_url().to_string());
        let model = env("STT_MODEL").unwrap_or_else(|| provider.default_model().to_string());
        let (api_key, key_source) = if let Some(key) = env("STT_API_KEY") {
            (Some(key), SttKeySource::Env)
        } else if let Some(key) = env(provider.provider_env_var()) {
            (Some(key), SttKeySource::Env)
        } else if let Some(key) = stored_key
            .map(|key| key.trim().to_string())
            .filter(|key| !key.is_empty())
        {
            (Some(key), SttKeySource::Store)
        } else {
            (None, SttKeySource::Missing)
        };
        Self {
            provider,
            url,
            model,
            api_key,
            key_source,
        }
    }

    pub fn key(&self) -> Option<&str> {
        self.api_key
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
    }

    pub fn validate(&self) -> Result<(), ProviderError> {
        if !is_allowed_stt_url(self.url.trim()) {
            // Never echo the configured URL value: use a fixed sanitized hint.
            return Err(ProviderError::InvalidBaseUrl(
                "invalid STT base URL (use https remote or loopback http)".to_string(),
            ));
        }
        let model = self.model.trim();
        if model.is_empty() || model.chars().any(char::is_control) {
            return Err(ProviderError::Api("invalid STT model name".to_string()));
        }
        let raw_key = self
            .api_key
            .as_deref()
            .ok_or(ProviderError::MissingSttApiKey)?;
        validate_stt_api_key(raw_key)?;
        Ok(())
    }
}

/// Validate an STT API key with the same rules as the stored-key path
/// (trimmed, 8..=512 characters, no whitespace or control characters).
/// Error messages never include the key value.
pub fn validate_stt_api_key(raw: &str) -> Result<&str, ProviderError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ProviderError::MissingSttApiKey);
    }
    let len = trimmed.chars().count();
    if !(MIN_STT_API_KEY_CHARS..=MAX_STT_API_KEY_CHARS).contains(&len) {
        return Err(ProviderError::Api(format!(
            "invalid STT API key length: expected {MIN_STT_API_KEY_CHARS}..={MAX_STT_API_KEY_CHARS} characters"
        )));
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(ProviderError::Api(
            "invalid STT API key: must not contain whitespace or control characters".to_string(),
        ));
    }
    Ok(trimmed)
}

/// Remote STT endpoints must use HTTPS; plain HTTP is accepted only for
/// loopback hosts. Userinfo, query strings, fragments and whitespace/control
/// characters are rejected to keep the endpoint deterministic and safe.
fn is_allowed_stt_url(url: &str) -> bool {
    if url.is_empty() || url.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return false;
    }
    if url.contains('?') || url.contains('#') {
        return false;
    }
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    is_allowed_base_url(url)
}

/// Build a `multipart/form-data` request body with the model field and the
/// WAV file part (`filename="audio.wav"`, `Content-Type: audio/wav`).
pub fn build_multipart_body(
    boundary: &str,
    provider: SttProvider,
    model: &str,
    wav: &[u8],
) -> (String, Vec<u8>) {
    let field = provider.model_field();
    let mut body = Vec::with_capacity(wav.len() + model.len() + boundary.len() * 4 + 256);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"\r\n\r\n{model}\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(wav);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

/// Parse `{ "text": "..." }`, trim it, reject empty transcripts and cap the
/// result at [`MAX_TRANSCRIPT_CHARS`] characters.
pub fn parse_transcript_response(body: &str) -> Result<String, ProviderError> {
    let value: serde_json::Value =
        serde_json::from_str(body).map_err(|err| ProviderError::InvalidJson(err.to_string()))?;
    let text = value
        .get("text")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| {
            ProviderError::InvalidJson("response is missing the `text` field".to_string())
        })?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(ProviderError::Api("empty transcript".to_string()));
    }
    Ok(truncate_chars(trimmed, MAX_TRANSCRIPT_CHARS))
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    match input.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => input[..byte_idx].to_string(),
        None => input.to_string(),
    }
}

fn ensure_stt_deadline(started: Instant, key: &str) -> Result<(), ProviderError> {
    let elapsed = started.elapsed();
    if elapsed >= STT_REQUEST_TIMEOUT {
        let message = format!(
            "STT request deadline exceeded after {} ms (limit {} ms)",
            elapsed.as_millis(),
            STT_REQUEST_TIMEOUT.as_millis()
        );
        return Err(ProviderError::Network(sanitize_error_text(
            &message,
            Some(key),
        )));
    }
    Ok(())
}

fn read_response_capped(
    response: ureq::Response,
    limit: usize,
    key: &str,
) -> Result<Vec<u8>, ProviderError> {
    let mut bytes = Vec::new();
    let mut reader = response
        .into_reader()
        .take((limit as u64).saturating_add(1));
    reader
        .read_to_end(&mut bytes)
        .map_err(|err| ProviderError::Network(sanitize_error_text(&err.to_string(), Some(key))))?;
    if bytes.len() > limit {
        let message = format!("STT response size limit exceeded (limit {limit} bytes)");
        return Err(ProviderError::Network(sanitize_error_text(
            &message,
            Some(key),
        )));
    }
    Ok(bytes)
}

fn read_error_body(response: ureq::Response, limit: usize) -> String {
    let mut bytes = Vec::new();
    let _ = response
        .into_reader()
        .take(limit as u64)
        .read_to_end(&mut bytes);
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Blocking transcription request for a worker thread. Sends the WAV bytes as
/// multipart form data and returns the trimmed transcript (capped at 4000
/// chars). The API key is never included in returned errors.
pub fn transcribe(config: &SttConfig, wav: &[u8]) -> Result<String, ProviderError> {
    config.validate()?;
    if wav.is_empty() {
        return Err(ProviderError::Api("empty audio payload".to_string()));
    }
    let key = config.key().ok_or(ProviderError::MissingSttApiKey)?;
    let model = config.model.trim();
    let (content_type, mut body) = build_multipart_body(STT_BOUNDARY, config.provider, model, wav);
    if body.len() > MAX_STT_REQUEST_BYTES {
        body.fill(0);
        return Err(ProviderError::Api(format!(
            "audio upload exceeds the {MAX_STT_REQUEST_BYTES} byte limit"
        )));
    }

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(STT_CONNECT_TIMEOUT)
        .timeout(STT_REQUEST_TIMEOUT)
        .redirects(0)
        .user_agent("multidive-ai/0.1")
        .build();
    let started = Instant::now();
    let url = config.url.trim();
    let request = match config.provider {
        SttProvider::OpenAI => agent
            .post(url)
            .set("Authorization", &format!("Bearer {key}")),
        SttProvider::ElevenLabs => agent.post(url).set("xi-api-key", key),
    };
    let send_result = request
        .set("Content-Type", &content_type)
        .set("Accept", "application/json")
        .send_bytes(&body);
    // The multipart body embeds the recorded audio; zeroize after upload.
    body.fill(0);
    let response = match send_result {
        Ok(response) => response,
        Err(ureq::Error::Status(status, response)) => {
            ensure_stt_deadline(started, key)?;
            let error_body = read_error_body(response, STT_ERROR_BODY_LIMIT_BYTES);
            ensure_stt_deadline(started, key)?;
            return Err(ProviderError::Http {
                status,
                body: sanitize_error_text(&error_body, Some(key)),
            });
        }
        Err(err) => {
            return Err(ProviderError::Network(sanitize_error_text(
                &err.to_string(),
                Some(key),
            )));
        }
    };
    ensure_stt_deadline(started, key)?;
    let bytes = read_response_capped(response, MAX_STT_RESPONSE_BYTES, key)?;
    ensure_stt_deadline(started, key)?;
    let text = String::from_utf8_lossy(&bytes);
    parse_transcript_response(&text).map_err(|err| match err {
        ProviderError::InvalidJson(message) => {
            ProviderError::InvalidJson(sanitize_error_text(&message, Some(key)))
        }
        other => other,
    })
}

/// Build the `multipart/form-data` body for a local `whisper-server`
/// `/inference` request: the WAV `file` part plus `response_format=json` and
/// `temperature=0.0`.
pub fn build_whisper_server_multipart(wav: &[u8]) -> (String, Vec<u8>) {
    let boundary = WHISPER_LOCAL_BOUNDARY;
    let mut body = Vec::with_capacity(wav.len() + boundary.len() * 5 + 384);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(wav);
    body.extend_from_slice(
        format!(
            "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"response_format\"\r\n\r\njson\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"temperature\"\r\n\r\n0.0\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

/// Validate a local `whisper-server` inference path. The default `/inference`
/// is accepted for compatibility; hardened per-launch paths must be
/// `/inference-<16 ascii hex chars>`.
pub fn validate_whisper_inference_path(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed == WHISPER_DEFAULT_INFERENCE_PATH {
        return Some(trimmed);
    }
    let hex = trimmed.strip_prefix("/inference-")?;
    if hex.len() == WHISPER_INFERENCE_HEX_LEN && hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Some(trimmed)
    } else {
        None
    }
}

/// Blocking transcription request to a local `whisper-server` listening on
/// loopback `port` (`POST http://127.0.0.1:{port}{inference_path}`). Redirects
/// are disabled, the request is capped at 4 MiB and the response at 512 KiB,
/// and returned errors are sanitized. The transcription is trimmed, rejected
/// when empty and capped at [`MAX_TRANSCRIPT_CHARS`] characters.
pub fn transcribe_local_whisper(
    port: u16,
    inference_path: &str,
    wav: &[u8],
) -> Result<String, ProviderError> {
    if port == 0 {
        return Err(ProviderError::Api("invalid whisper port".to_string()));
    }
    let Some(path) = validate_whisper_inference_path(inference_path) else {
        return Err(ProviderError::Api(
            "invalid whisper inference path".to_string(),
        ));
    };
    if wav.is_empty() {
        return Err(ProviderError::Api("empty audio payload".to_string()));
    }
    let (content_type, mut body) = build_whisper_server_multipart(wav);
    if body.len() > MAX_STT_REQUEST_BYTES {
        body.fill(0);
        return Err(ProviderError::Api(format!(
            "audio upload exceeds the {MAX_STT_REQUEST_BYTES} byte limit"
        )));
    }
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(WHISPER_LOCAL_CONNECT_TIMEOUT)
        .timeout_read(WHISPER_LOCAL_READ_TIMEOUT)
        .redirects(0)
        .user_agent("multidive-ai/0.1")
        .build();
    let url = format!("http://127.0.0.1:{port}{path}");
    let send_result = agent
        .post(&url)
        .set("Content-Type", &content_type)
        .set("Accept", "application/json")
        .send_bytes(&body);
    // The multipart body embeds recorded audio; zeroize after upload.
    body.fill(0);
    let response = match send_result {
        Ok(response) => response,
        Err(ureq::Error::Status(status, response)) => {
            let error_body = read_error_body(response, STT_ERROR_BODY_LIMIT_BYTES);
            return Err(ProviderError::Http {
                status,
                body: sanitize_error_text(&error_body, None),
            });
        }
        Err(err) => {
            return Err(ProviderError::Network(sanitize_error_text(
                &err.to_string(),
                None,
            )));
        }
    };
    let bytes = read_response_capped(response, MAX_STT_RESPONSE_BYTES, "")?;
    let text = String::from_utf8_lossy(&bytes);
    parse_transcript_response(&text).map_err(|err| match err {
        ProviderError::InvalidJson(message) => {
            ProviderError::InvalidJson(sanitize_error_text(&message, None))
        }
        other => other,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::mpsc;
    use std::thread;

    struct CapturedRequest {
        head: String,
        body: Vec<u8>,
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
        let body = raw[header_end..header_end + content_length].to_vec();
        CapturedRequest { head, body }
    }

    fn spawn_mock_server(
        response: Vec<u8>,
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
                .set_write_timeout(Some(Duration::from_secs(5)))
                .expect("set write timeout");
            let captured = read_http_request(&mut stream);
            let _ = tx.send(captured);
            let _ = stream.write_all(&response);
            let _ = stream.flush();
            let _ = stream.shutdown(std::net::Shutdown::Write);
        });
        (format!("http://127.0.0.1:{port}"), rx, handle)
    }

    fn http_response(status: &str, body: &[u8]) -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(body);
        out
    }

    fn test_config(url: String, provider: SttProvider, key: &str) -> SttConfig {
        SttConfig {
            provider,
            url,
            model: provider.default_model().to_string(),
            api_key: Some(key.to_string()),
            key_source: SttKeySource::Env,
        }
    }

    fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
        haystack
            .windows(needle.len())
            .any(|window| window == needle)
    }

    #[test]
    fn resolves_provider_key_precedence_and_overrides() {
        let env = |pairs: &[(&str, &str)]| {
            let map: HashMap<String, String> = pairs
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect();
            move |name: &str| map.get(name).cloned()
        };

        let config = SttConfig::resolve(
            env(&[
                ("STT_API_KEY", "sk-stt-env-123456"),
                ("OPENAI_API_KEY", "sk-openai-123456"),
                ("STT_MODEL", "whisper-large"),
                ("STT_API_URL", "https://stt.example.com/v1/transcribe"),
            ]),
            Some("sk-stored-123456".to_string()),
        );
        assert_eq!(config.provider, SttProvider::OpenAI);
        assert_eq!(config.api_key.as_deref(), Some("sk-stt-env-123456"));
        assert_eq!(config.key_source, SttKeySource::Env);
        assert_eq!(config.model, "whisper-large");
        assert_eq!(config.url, "https://stt.example.com/v1/transcribe");

        let provider_env = SttConfig::resolve(
            env(&[("OPENAI_API_KEY", "sk-openai-123456")]),
            Some("sk-stored-123456".to_string()),
        );
        assert_eq!(provider_env.api_key.as_deref(), Some("sk-openai-123456"));
        assert_eq!(provider_env.key_source, SttKeySource::Env);
        assert_eq!(provider_env.url, DEFAULT_OPENAI_STT_URL);
        assert_eq!(provider_env.model, DEFAULT_OPENAI_STT_MODEL);

        let stored = SttConfig::resolve(env(&[]), Some("  sk-stored-123456  ".to_string()));
        assert_eq!(stored.api_key.as_deref(), Some("sk-stored-123456"));
        assert_eq!(stored.key_source, SttKeySource::Store);
        assert_eq!(stored.provider, SttProvider::OpenAI);

        let missing = SttConfig::resolve(env(&[]), Some("   ".to_string()));
        assert_eq!(missing.api_key, None);
        assert_eq!(missing.key_source, SttKeySource::Missing);
        assert_eq!(missing.validate(), Err(ProviderError::MissingSttApiKey));

        let eleven = SttConfig::resolve(
            env(&[
                ("MDA_STT_PROVIDER", " ElevenLabs "),
                ("ELEVENLABS_API_KEY", "el-env-key-123456"),
            ]),
            None,
        );
        assert_eq!(eleven.provider, SttProvider::ElevenLabs);
        assert_eq!(eleven.url, DEFAULT_ELEVENLABS_STT_URL);
        assert_eq!(eleven.model, DEFAULT_ELEVENLABS_STT_MODEL);
        assert_eq!(eleven.api_key.as_deref(), Some("el-env-key-123456"));
        assert_eq!(eleven.provider.as_str(), "elevenlabs");

        let unknown = SttConfig::resolve(env(&[("MDA_STT_PROVIDER", "bogus")]), None);
        assert_eq!(unknown.provider, SttProvider::OpenAI);
        assert_eq!(unknown.provider.as_str(), "openai");
    }

    #[test]
    fn debug_redacts_api_key() {
        let config = SttConfig {
            api_key: Some("sk-super-secret-stt-key".to_string()),
            ..SttConfig::default()
        };
        let debug = format!("{config:?}");
        assert!(!debug.contains("sk-super-secret-stt-key"));
        assert!(debug.contains("<redacted>"));
    }

    #[test]
    fn validates_https_remote_loopback_and_rejects_bad_urls() {
        let mut config = SttConfig {
            api_key: Some("test-key-123456".to_string()),
            ..SttConfig::default()
        };
        for url in [
            "https://api.openai.com/v1/audio/transcriptions",
            "https://api.elevenlabs.io/v1/speech-to-text",
            "http://127.0.0.1:8080/v1/transcriptions",
            "http://localhost:3000/v1/transcriptions",
            "http://[::1]:9000/v1/transcriptions",
        ] {
            config.url = url.to_string();
            assert!(config.validate().is_ok(), "expected allowed: {url}");
        }
        for url in [
            "http://api.openai.com/v1/audio/transcriptions",
            "http://localhost.evil.com/v1",
            "http://127.0.0.1.evil.com:8080/v1",
            "http://user@localhost:8080/v1",
            "https://user@api.openai.com/v1/audio/transcriptions",
            "https://api.openai.com/v1/audio/transcriptions?key=1",
            "https://api.openai.com/v1/audio/transcriptions#frag",
            "http://localhost:notaport/v1",
            "ftp://127.0.0.1/v1",
            "https://",
            "https://api.openai.com/v1/audio trans",
        ] {
            config.url = url.to_string();
            let err = config.validate().expect_err("URL must be rejected");
            match &err {
                ProviderError::InvalidBaseUrl(message) => {
                    assert!(
                        message.contains("invalid STT base URL"),
                        "unexpected message: {message}"
                    );
                    assert!(
                        !message.contains(url),
                        "error echoed the configured URL: {message}"
                    );
                }
                other => panic!("unexpected error for {url}: {other:?}"),
            }
        }
        config.url = DEFAULT_OPENAI_STT_URL.to_string();
        config.api_key = None;
        assert_eq!(config.validate(), Err(ProviderError::MissingSttApiKey));
        config.api_key = Some("test-key-123456".to_string());
        config.model = "bad\nmodel".to_string();
        assert!(config.validate().is_err());
    }

    #[test]
    fn validate_rejects_malformed_keys_without_echoing_them() {
        let mut config = SttConfig {
            api_key: Some("  sk-valid-key-123456  ".to_string()),
            ..SttConfig::default()
        };
        assert!(config.validate().is_ok());
        assert_eq!(
            validate_stt_api_key("  sk-valid-key-123456  ").unwrap(),
            "sk-valid-key-123456"
        );
        assert_eq!(
            validate_stt_api_key("   "),
            Err(ProviderError::MissingSttApiKey)
        );

        let too_long = format!("sk-{}", "a".repeat(MAX_STT_API_KEY_CHARS));
        for bad in [
            "sk-1234".to_string(),
            "sk-leak marker-123456".to_string(),
            "sk-leak\nmarker-123456".to_string(),
            "sk-leak\u{0007}marker-123456".to_string(),
            too_long,
        ] {
            let err = validate_stt_api_key(&bad).expect_err("malformed key must be rejected");
            let rendered = err.to_string();
            assert!(
                !rendered.contains(bad.trim()),
                "error echoed the key: {rendered}"
            );
            assert!(
                !rendered.contains("leak"),
                "error echoed key part: {rendered}"
            );
            assert!(
                !rendered.contains("marker"),
                "error echoed key part: {rendered}"
            );
            assert!(
                !rendered.contains("aaaaaaaa"),
                "error echoed key part: {rendered}"
            );
            config.api_key = Some(bad);
            assert!(config.validate().is_err());
        }
        config.api_key = None;
        assert_eq!(config.validate(), Err(ProviderError::MissingSttApiKey));
        config.api_key = Some("   ".to_string());
        assert_eq!(config.validate(), Err(ProviderError::MissingSttApiKey));
    }

    #[test]
    fn multipart_body_frames_fields_and_embeds_wav_bytes() {
        let wav = b"RIFF\x00\x01binary-audio\xff";
        for (provider, field) in [
            (SttProvider::OpenAI, "model"),
            (SttProvider::ElevenLabs, "model_id"),
        ] {
            let (content_type, body) =
                build_multipart_body("BOUNDARY123", provider, "test-model", wav);
            assert_eq!(content_type, "multipart/form-data; boundary=BOUNDARY123");
            assert!(body.starts_with(b"--BOUNDARY123\r\n"));
            assert!(body.ends_with(b"\r\n--BOUNDARY123--\r\n"));
            let text = String::from_utf8_lossy(&body);
            assert!(text.contains(&format!(
                "Content-Disposition: form-data; name=\"{field}\"\r\n\r\n"
            )));
            assert!(text.contains("\r\ntest-model\r\n"));
            assert!(text
                .contains("Content-Disposition: form-data; name=\"file\"; filename=\"audio.wav\""));
            assert!(text.contains("Content-Type: audio/wav\r\n\r\n"));
            assert!(text.contains("--BOUNDARY123\r\n"));
            assert!(contains_subslice(&body, wav));
        }
    }

    #[test]
    fn parses_transcript_response_and_caps_length() {
        assert_eq!(
            parse_transcript_response("{\"text\":\"  olá mundo  \"}").unwrap(),
            "olá mundo"
        );
        assert_eq!(
            parse_transcript_response("{\"text\":\"\"}"),
            Err(ProviderError::Api("empty transcript".to_string()))
        );
        assert_eq!(
            parse_transcript_response("{\"text\":\"   \"}"),
            Err(ProviderError::Api("empty transcript".to_string()))
        );
        assert!(matches!(
            parse_transcript_response("{\"other\":\"x\"}"),
            Err(ProviderError::InvalidJson(_))
        ));
        assert!(matches!(
            parse_transcript_response("not json"),
            Err(ProviderError::InvalidJson(_))
        ));
        let long = format!("{{\"text\":\"{}\"}}", "a".repeat(MAX_TRANSCRIPT_CHARS + 50));
        assert_eq!(
            parse_transcript_response(&long).unwrap().chars().count(),
            MAX_TRANSCRIPT_CHARS
        );
    }

    #[test]
    fn transcribe_posts_multipart_to_openai_and_parses_text() {
        let response = http_response("200 OK", b"{\"text\":\"  ol\xc3\xa1 mundo  \"}");
        let (base_url, rx, handle) = spawn_mock_server(response);
        let config = test_config(
            format!("{base_url}/v1/audio/transcriptions"),
            SttProvider::OpenAI,
            "sk-test-key-123456",
        );
        let wav = b"RIFF-test-wav-bytes";

        let text = transcribe(&config, wav).expect("transcription succeeds");
        assert_eq!(text, "olá mundo");

        let captured = rx.recv_timeout(Duration::from_secs(5)).expect("captured");
        handle.join().expect("server thread");
        assert!(captured
            .head
            .starts_with("POST /v1/audio/transcriptions HTTP/1.1"));
        let head_lower = captured.head.to_ascii_lowercase();
        assert!(head_lower.contains("authorization: bearer sk-test-key-123456"));
        assert!(head_lower.contains("content-type: multipart/form-data; boundary="));
        assert!(head_lower.contains("accept: application/json"));
        let body_text = String::from_utf8_lossy(&captured.body);
        assert!(body_text.contains("name=\"model\""));
        assert!(body_text.contains("whisper-1"));
        assert!(body_text.contains("filename=\"audio.wav\""));
        assert!(body_text.contains("Content-Type: audio/wav"));
        assert!(contains_subslice(&captured.body, wav));
    }

    #[test]
    fn transcribe_uses_elevenlabs_header_and_model_id() {
        let response = http_response("200 OK", b"{\"text\":\"transcri\xc3\xa7\xc3\xa3o\"}");
        let (base_url, rx, handle) = spawn_mock_server(response);
        let config = test_config(
            format!("{base_url}/v1/speech-to-text"),
            SttProvider::ElevenLabs,
            "el-secret-key-9876",
        );
        let text = transcribe(&config, b"RIFF-audio").expect("transcription succeeds");
        assert_eq!(text, "transcrição");

        let captured = rx.recv_timeout(Duration::from_secs(5)).expect("captured");
        handle.join().expect("server thread");
        assert!(captured
            .head
            .starts_with("POST /v1/speech-to-text HTTP/1.1"));
        let head_lower = captured.head.to_ascii_lowercase();
        assert!(head_lower.contains("xi-api-key: el-secret-key-9876"));
        assert!(!head_lower.contains("authorization:"));
        let body_text = String::from_utf8_lossy(&captured.body);
        assert!(body_text.contains("name=\"model_id\""));
        assert!(body_text.contains("scribe_v1"));
    }

    #[test]
    fn http_error_body_is_sanitized_and_key_never_leaks() {
        let body = "{\"error\":\"bad key sk-secret-1234567890 Bearer hidden-token-value\"}";
        let response = http_response("401 Unauthorized", body.as_bytes());
        let (base_url, rx, handle) = spawn_mock_server(response);
        let key = "sk-secret-1234567890";
        let config = test_config(
            format!("{base_url}/v1/audio/transcriptions"),
            SttProvider::OpenAI,
            key,
        );

        let err = transcribe(&config, b"RIFF-audio").expect_err("401 is an error");
        let captured = rx.recv_timeout(Duration::from_secs(5)).expect("captured");
        handle.join().expect("server thread");
        let _ = captured;
        match &err {
            ProviderError::Http { status, body } => {
                assert_eq!(*status, 401);
                assert!(!body.contains(key), "body: {body}");
                assert!(!body.contains("hidden-token-value"), "body: {body}");
                assert!(body.contains("[redacted]"));
                assert!(body.chars().count() <= 300);
            }
            other => panic!("unexpected error: {other:?}"),
        }
        let rendered = err.to_string();
        assert!(!rendered.contains(key));
        assert!(!rendered.contains("hidden-token-value"));
    }

    #[test]
    fn response_size_cap_returns_sanitized_network_error() {
        let mut body = b"{\"text\":\"".to_vec();
        body.extend(std::iter::repeat_n(b'a', MAX_STT_RESPONSE_BYTES));
        body.extend_from_slice(b"\"}");
        let response = http_response("200 OK", &body);
        let (base_url, rx, handle) = spawn_mock_server(response);
        let key = "sk-hidden-key-123456";
        let config = test_config(
            format!("{base_url}/v1/audio/transcriptions"),
            SttProvider::OpenAI,
            key,
        );

        let err = transcribe(&config, b"RIFF-audio").expect_err("response cap should fail");
        let _ = rx.recv_timeout(Duration::from_secs(5)).expect("captured");
        handle.join().expect("server thread");
        match &err {
            ProviderError::Network(message) => {
                assert!(message.contains("limit"), "message: {message}");
                assert!(!message.contains(key));
                assert!(message.chars().count() <= 300);
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn transcribe_rejects_missing_key_and_empty_audio_without_network() {
        let mut config = SttConfig::default();
        assert_eq!(
            transcribe(&config, b"RIFF"),
            Err(ProviderError::MissingSttApiKey)
        );
        config.api_key = Some("test-key-123456".to_string());
        assert_eq!(
            transcribe(&config, &[]),
            Err(ProviderError::Api("empty audio payload".to_string()))
        );
        config.url = "http://api.openai.com/v1/audio/transcriptions".to_string();
        let err = transcribe(&config, b"RIFF").expect_err("invalid url must fail");
        match &err {
            ProviderError::InvalidBaseUrl(message) => {
                assert!(
                    !message.contains(&config.url),
                    "error echoed the configured URL: {message}"
                );
                assert!(
                    !message.contains("sk-test-key-123456"),
                    "error echoed the key: {message}"
                );
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    fn port_from_base_url(base_url: &str) -> u16 {
        base_url
            .rsplit(':')
            .next()
            .and_then(|port| port.parse::<u16>().ok())
            .expect("mock server port")
    }

    #[test]
    fn whisper_server_multipart_frames_fields_and_embeds_wav() {
        let wav = b"RIFF\x00\x02local-audio\xff";
        let (content_type, body) = build_whisper_server_multipart(wav);
        assert!(content_type.starts_with("multipart/form-data; boundary="));
        let boundary = content_type.split("boundary=").nth(1).expect("boundary");
        assert!(body.starts_with(format!("--{boundary}\r\n").as_bytes()));
        assert!(body.ends_with(format!("--{boundary}--\r\n").as_bytes()));
        let text = String::from_utf8_lossy(&body);
        assert!(
            text.contains("Content-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"")
        );
        assert!(text.contains("Content-Type: audio/wav\r\n\r\n"));
        assert!(text.contains("name=\"response_format\""));
        assert!(text.contains("\r\n\r\njson\r\n"));
        assert!(text.contains("name=\"temperature\""));
        assert!(text.contains("\r\n\r\n0.0\r\n"));
        assert!(contains_subslice(&body, wav));
    }

    #[test]
    fn transcribe_local_whisper_posts_to_inference_and_parses_text() {
        let response = http_response("200 OK", b"{\"text\":\"  ol\xc3\xa1 local  \"}");
        let (base_url, rx, handle) = spawn_mock_server(response);
        let port = port_from_base_url(&base_url);
        let wav = b"RIFF-local-test-wav";

        let text = transcribe_local_whisper(port, WHISPER_DEFAULT_INFERENCE_PATH, wav)
            .expect("local transcription succeeds");
        assert_eq!(text, "olá local");

        let captured = rx.recv_timeout(Duration::from_secs(5)).expect("captured");
        handle.join().expect("server thread");
        assert!(captured.head.starts_with("POST /inference HTTP/1.1"));
        let head_lower = captured.head.to_ascii_lowercase();
        assert!(head_lower.contains("content-type: multipart/form-data; boundary="));
        assert!(head_lower.contains("accept: application/json"));
        assert!(!head_lower.contains("authorization:"));
        let body_text = String::from_utf8_lossy(&captured.body);
        assert!(body_text.contains("filename=\"audio.wav\""));
        assert!(body_text.contains("Content-Type: audio/wav"));
        assert!(body_text.contains("name=\"response_format\""));
        assert!(body_text.contains("name=\"temperature\""));
        assert!(contains_subslice(&captured.body, wav));
    }

    #[test]
    fn transcribe_local_whisper_uses_custom_inference_path() {
        let response = http_response("200 OK", b"{\"text\":\"ol\xc3\xa1 rota\"}");
        let (base_url, rx, handle) = spawn_mock_server(response);
        let port = port_from_base_url(&base_url);
        let path = "/inference-0123456789abcdef";
        let text = transcribe_local_whisper(port, path, b"RIFF-local-audio")
            .expect("custom path transcription succeeds");
        assert_eq!(text, "olá rota");
        let captured = rx.recv_timeout(Duration::from_secs(5)).expect("captured");
        handle.join().expect("server thread");
        assert!(captured.head.starts_with(&format!("POST {path} HTTP/1.1")));
    }

    #[test]
    fn validate_whisper_inference_path_accepts_default_and_random_hex_only() {
        assert_eq!(
            validate_whisper_inference_path("/inference"),
            Some("/inference")
        );
        assert_eq!(
            validate_whisper_inference_path(" /inference-0123456789abcdef "),
            Some("/inference-0123456789abcdef")
        );
        for bad in [
            "",
            "/",
            "/inference/",
            "/inference-",
            "/inference-0123456789abcde",
            "/inference-0123456789abcdef0",
            "/inference-0123456789abcdeg",
            "/inference-0123456789abcdef/extra",
            "http://127.0.0.1/inference",
        ] {
            assert!(
                validate_whisper_inference_path(bad).is_none(),
                "expected rejected path: {bad}"
            );
        }
    }

    #[test]
    fn transcribe_local_whisper_rejects_empty_transcript_and_sanitizes_errors() {
        let response = http_response("200 OK", b"{\"text\":\"   \"}");
        let (base_url, _rx, handle) = spawn_mock_server(response);
        let port = port_from_base_url(&base_url);
        let err = transcribe_local_whisper(port, WHISPER_DEFAULT_INFERENCE_PATH, b"RIFF-audio")
            .expect_err("empty transcript");
        handle.join().expect("server thread");
        assert_eq!(err, ProviderError::Api("empty transcript".to_string()));

        let error_body = "{\"error\":\"boom Bearer hidden-token-value sk-secretvalue123456\"}";
        let response = http_response("500 Internal Server Error", error_body.as_bytes());
        let (base_url, _rx, handle) = spawn_mock_server(response);
        let port = port_from_base_url(&base_url);
        let err = transcribe_local_whisper(port, WHISPER_DEFAULT_INFERENCE_PATH, b"RIFF-audio")
            .expect_err("500 is an error");
        handle.join().expect("server thread");
        match &err {
            ProviderError::Http { status, body } => {
                assert_eq!(*status, 500);
                assert!(!body.contains("hidden-token-value"), "body: {body}");
                assert!(!body.contains("sk-secretvalue123456"), "body: {body}");
                assert!(body.contains("[redacted]"), "body: {body}");
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn transcribe_local_whisper_rejects_empty_audio_zero_port_and_bad_path_without_network() {
        assert_eq!(
            transcribe_local_whisper(1, WHISPER_DEFAULT_INFERENCE_PATH, &[]),
            Err(ProviderError::Api("empty audio payload".to_string()))
        );
        assert_eq!(
            transcribe_local_whisper(0, WHISPER_DEFAULT_INFERENCE_PATH, b"RIFF"),
            Err(ProviderError::Api("invalid whisper port".to_string()))
        );
        assert_eq!(
            transcribe_local_whisper(1, "/inference-evil", b"RIFF"),
            Err(ProviderError::Api(
                "invalid whisper inference path".to_string()
            ))
        );
    }
}
