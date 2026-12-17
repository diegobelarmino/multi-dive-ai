//! Cloud and local model providers for MultiDive AI.
//!
//! DeepSeek is a first-class provider: OpenAI-compatible chat completions,
//! vision via `deepseek-flash`, and `thinking` disabled by default for
//! predictable screen-action latency.

use serde::{Deserialize, Serialize};
use std::fmt;
use thiserror::Error;

pub mod client;
pub mod client_async;
pub mod download;
pub mod sse;
pub mod stt;

pub use client::{DeepSeekClient, StreamAction};
pub use client_async::DeepSeekAsyncClient;
pub use sse::{parse_stream_chunk, SseDecoder, SseEvent, StreamChunk, StreamDelta};
pub use stt::{SttConfig, SttKeySource, SttProvider};

pub const DEFAULT_DEEPSEEK_BASE_URL: &str = "https://api.deepseek.com";
pub const DEFAULT_DEEPSEEK_MODEL: &str = "deepseek-flash";

#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum ProviderError {
    #[error("model `{0}` does not support image input and cannot plan screen actions")]
    TextOnlyModel(String),
    #[error("invalid base URL: {0}")]
    InvalidBaseUrl(String),
    #[error("missing API key (set DEEPSEEK_API_KEY or store it in the OS credential manager)")]
    MissingApiKey,
    #[error("missing STT API key (set STT_API_KEY, OPENAI_API_KEY/ELEVENLABS_API_KEY or store it in the OS credential manager)")]
    MissingSttApiKey,
    #[error("API error: {0}")]
    Api(String),
    #[error("invalid streaming JSON: {0}")]
    InvalidJson(String),
    #[error("network error: {0}")]
    Network(String),
    #[error("HTTP {status}: {body}")]
    Http { status: u16, body: String },
}

/// DeepSeek configuration. `Debug` redacts the API key.
#[derive(Clone)]
pub struct DeepSeekConfig {
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
    pub max_tokens: Option<u32>,
    pub thinking_disabled: bool,
}

impl fmt::Debug for DeepSeekConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeepSeekConfig")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("max_tokens", &self.max_tokens)
            .field("thinking_disabled", &self.thinking_disabled)
            .finish()
    }
}

impl Default for DeepSeekConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_DEEPSEEK_BASE_URL.to_string(),
            model: DEFAULT_DEEPSEEK_MODEL.to_string(),
            api_key: None,
            max_tokens: Some(2048),
            thinking_disabled: true,
        }
    }
}

impl DeepSeekConfig {
    /// Build config from `DEEPSEEK_API_KEY` plus optional overrides.
    pub fn from_env() -> Self {
        let api_key = std::env::var("DEEPSEEK_API_KEY")
            .ok()
            .filter(|value| !value.trim().is_empty());
        let base_url = env_override("DEEPSEEK_BASE_URL")
            .unwrap_or_else(|| DEFAULT_DEEPSEEK_BASE_URL.to_string());
        let model =
            env_override("DEEPSEEK_MODEL").unwrap_or_else(|| DEFAULT_DEEPSEEK_MODEL.to_string());
        Self {
            base_url,
            model,
            api_key,
            ..Self::default()
        }
    }

    /// Like [`Self::from_env`], but falls back to a key loaded from the OS
    /// credential store when `DEEPSEEK_API_KEY` is unset or blank. The
    /// environment variable always wins.
    pub fn from_env_with_stored_key(stored_key: Option<String>) -> Self {
        let mut config = Self::from_env();
        if config
            .api_key
            .as_deref()
            .is_none_or(|key| key.trim().is_empty())
        {
            config.api_key = stored_key
                .map(|key| key.trim().to_string())
                .filter(|key| !key.is_empty());
        }
        config
    }

    pub fn validate(&self) -> Result<(), ProviderError> {
        let base = self.base_url.trim();
        if !is_allowed_base_url(base) {
            return Err(ProviderError::InvalidBaseUrl(self.base_url.clone()));
        }
        ensure_screen_model(&self.model)?;
        if self
            .api_key
            .as_deref()
            .is_none_or(|key| key.trim().is_empty())
        {
            return Err(ProviderError::MissingApiKey);
        }
        Ok(())
    }

    pub fn chat_completions_url(&self) -> String {
        format!("{}/chat/completions", self.base_url.trim_end_matches('/'))
    }
}

/// Remote providers must use HTTPS. Plain HTTP is accepted only for loopback
/// gateways used in local development and tests.
pub(crate) fn is_allowed_base_url(base: &str) -> bool {
    if let Some(rest) = base.strip_prefix("https://") {
        return !rest.trim_matches('/').is_empty();
    }
    let Some(rest) = base.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let (host, port) = if let Some(stripped) = authority.strip_prefix('[') {
        let Some((host, after)) = stripped.split_once(']') else {
            return false;
        };
        let host = format!("[{host}]");
        let port = match after {
            "" => None,
            _ => match after.strip_prefix(':') {
                Some(port) => Some(port),
                None => return false,
            },
        };
        (host, port)
    } else {
        match authority.split_once(':') {
            Some((host, port)) => (host.to_string(), Some(port)),
            None => (authority.to_string(), None),
        }
    };
    let is_loopback_host = matches!(
        host.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "[::1]"
    );
    if !is_loopback_host {
        return false;
    }
    match port {
        None => true,
        Some(port) => {
            !port.is_empty()
                && port.bytes().all(|b| b.is_ascii_digit())
                && port.parse::<u16>().is_ok_and(|p| p > 0)
        }
    }
}

pub(crate) fn env_override(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// DeepSeek models that are text-only. They must never receive screenshots.
const TEXT_ONLY_MODELS: &[&str] = &[
    "deepseek-v4-pro",
    "deepseek-chat",
    "deepseek-reasoner",
    "deepseek-v3",
];

/// Ensure a model can accept image input before it is used to plan screen actions.
pub fn ensure_screen_model(model: &str) -> Result<(), ProviderError> {
    let normalized = model.trim().to_ascii_lowercase();
    if normalized.is_empty()
        || TEXT_ONLY_MODELS
            .iter()
            .any(|name| normalized == *name || normalized.starts_with(&format!("{name}-")))
    {
        return Err(ProviderError::TextOnlyModel(model.to_string()));
    }
    let looks_like_vision = normalized.contains("flash")
        || normalized.contains("vision")
        || normalized.contains("vl")
        || normalized.starts_with("gpt-4o")
        || normalized.starts_with("gpt-5")
        || normalized.contains("gemini")
        || normalized.contains("claude")
        || normalized.contains("qwen");
    if looks_like_vision {
        Ok(())
    } else {
        Err(ProviderError::TextOnlyModel(model.to_string()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MessageContent {
    Text(String),
    Parts(Vec<ContentPart>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageUrl {
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentPart {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_url: Option<ImageUrl>,
}

impl ContentPart {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            kind: "text".to_string(),
            text: Some(text.into()),
            image_url: None,
        }
    }

    pub fn image_data_uri(mime: &str, bytes: &[u8]) -> Self {
        let encoded = base64_encode(bytes);
        Self {
            kind: "image_url".to_string(),
            text: None,
            image_url: Some(ImageUrl {
                url: format!("data:{mime};base64,{encoded}"),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: Role,
    pub content: MessageContent,
}

impl ChatMessage {
    pub fn system(text: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            content: MessageContent::Text(text.into()),
        }
    }

    pub fn user_text(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: MessageContent::Text(text.into()),
        }
    }

    pub fn assistant_text(text: impl Into<String>) -> Self {
        Self {
            role: Role::Assistant,
            content: MessageContent::Text(text.into()),
        }
    }

    pub fn user_with_image(prompt: impl Into<String>, mime: &str, image_bytes: &[u8]) -> Self {
        Self {
            role: Role::User,
            content: MessageContent::Parts(vec![
                ContentPart::text(prompt),
                ContentPart::image_data_uri(mime, image_bytes),
            ]),
        }
    }
}

/// Build a DeepSeek chat-completions payload (without network I/O).
pub fn build_chat_request(
    config: &DeepSeekConfig,
    messages: &[ChatMessage],
    stream: bool,
) -> Result<serde_json::Value, ProviderError> {
    ensure_screen_model(&config.model)?;
    let mut payload = serde_json::json!({
        "model": config.model,
        "stream": stream,
        "messages": messages,
    });
    if let Some(max_tokens) = config.max_tokens {
        payload["max_tokens"] = serde_json::json!(max_tokens);
    }
    if config.thinking_disabled {
        payload["thinking"] = serde_json::json!({ "type": "disabled" });
    }
    Ok(payload)
}

/// Parse a model listing response and keep only vision-capable models.
pub fn vision_models_from_listing(value: &serde_json::Value) -> Vec<String> {
    value
        .get("data")
        .and_then(|data| data.as_array())
        .map(|items| {
            items
                .iter()
                .filter(|item| {
                    item.get("input_modalities")
                        .and_then(|modalities| modalities.as_array())
                        .is_some_and(|modalities| {
                            modalities.iter().any(|m| {
                                m.as_str().is_some_and(|s| s.eq_ignore_ascii_case("image"))
                            })
                        })
                })
                .filter_map(|item| {
                    item.get("id")
                        .and_then(|id| id.as_str())
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map(u32::from).unwrap_or(0);
        let b2 = chunk.get(2).copied().map(u32::from).unwrap_or(0);
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_key_is_used_only_when_env_key_is_missing() {
        let with_fallback =
            DeepSeekConfig::from_env_with_stored_key(Some("  sk-stored-123456  ".to_string()));
        if std::env::var("DEEPSEEK_API_KEY")
            .ok()
            .is_some_and(|value| !value.trim().is_empty())
        {
            assert_eq!(
                with_fallback.api_key,
                std::env::var("DEEPSEEK_API_KEY").ok()
            );
        } else {
            assert_eq!(with_fallback.api_key.as_deref(), Some("sk-stored-123456"));
        }
        let none = DeepSeekConfig::from_env_with_stored_key(Some("   ".to_string()));
        if std::env::var("DEEPSEEK_API_KEY")
            .ok()
            .is_none_or(|value| value.trim().is_empty())
        {
            assert_eq!(none.api_key, None);
        }
    }

    #[test]
    fn debug_redacts_api_key() {
        let config = DeepSeekConfig {
            api_key: Some("sk-super-secret".to_string()),
            ..DeepSeekConfig::default()
        };
        let debug = format!("{config:?}");
        assert!(!debug.contains("sk-super-secret"));
        assert!(debug.contains("<redacted>"));
    }

    #[test]
    fn rejects_text_only_models_for_screen() {
        for model in [
            "deepseek-v4-pro",
            "deepseek-chat",
            "deepseek-reasoner",
            "gpt-3.5",
        ] {
            assert!(ensure_screen_model(model).is_err(), "model: {model}");
        }
        assert!(ensure_screen_model("deepseek-flash").is_ok());
        assert!(ensure_screen_model("deepseek-vl2").is_ok());
    }

    #[test]
    fn validate_requires_https_and_key() {
        let mut config = DeepSeekConfig::default();
        assert_eq!(config.validate(), Err(ProviderError::MissingApiKey));
        config.api_key = Some("test-key".to_string());
        assert!(config.validate().is_ok());
        config.base_url = "http://api.deepseek.com".to_string();
        assert!(config.validate().is_err());
    }

    #[test]
    fn payload_disables_thinking_and_embeds_image_data_uri() {
        let config = DeepSeekConfig::default();
        let message = ChatMessage::user_with_image("What is on screen?", "image/jpeg", b"abc");
        let payload = build_chat_request(&config, &[message], true).unwrap();
        assert_eq!(payload["model"], "deepseek-flash");
        assert_eq!(payload["stream"], true);
        assert_eq!(payload["thinking"]["type"], "disabled");
        assert_eq!(
            payload["messages"][0]["content"][1]["image_url"]["url"],
            "data:image/jpeg;base64,YWJj"
        );
    }

    #[test]
    fn payload_can_keep_thinking_enabled() {
        let config = DeepSeekConfig {
            thinking_disabled: false,
            ..DeepSeekConfig::default()
        };
        let payload = build_chat_request(&config, &[ChatMessage::user_text("hi")], false).unwrap();
        assert!(payload.get("thinking").is_none());
    }

    #[test]
    fn text_only_model_is_rejected_before_building_payload() {
        let config = DeepSeekConfig {
            model: "deepseek-v4-pro".to_string(),
            ..DeepSeekConfig::default()
        };
        let err = build_chat_request(&config, &[ChatMessage::user_text("hi")], true).unwrap_err();
        assert_eq!(err, ProviderError::TextOnlyModel("deepseek-v4-pro".into()));
    }

    #[test]
    fn filters_vision_models_from_listing() {
        let listing = serde_json::json!({
            "data": [
                {"id": "deepseek-flash", "input_modalities": ["text", "image"]},
                {"id": "deepseek-v4-pro", "input_modalities": ["text"]}
            ]
        });
        assert_eq!(
            vision_models_from_listing(&listing),
            vec!["deepseek-flash".to_string()]
        );
    }

    #[test]
    fn validates_loopback_http_but_rejects_remote_http() {
        let mut config = DeepSeekConfig {
            api_key: Some("test-key".to_string()),
            ..DeepSeekConfig::default()
        };
        for base in [
            "http://127.0.0.1",
            "http://127.0.0.1:8080",
            "http://127.0.0.1:8080/v1",
            "http://localhost:3000/chat/completions",
            "http://[::1]:9000/v1",
        ] {
            config.base_url = base.to_string();
            assert!(config.validate().is_ok(), "expected allowed: {base}");
        }
        for base in [
            "http://api.deepseek.com",
            "http://localhost.evil.com",
            "http://127.0.0.1.evil.com:8080",
            "http://user@localhost:8080",
            "http://localhost:notaport",
            "ftp://127.0.0.1",
            "https://",
        ] {
            config.base_url = base.to_string();
            assert_eq!(
                config.validate(),
                Err(ProviderError::InvalidBaseUrl(base.to_string())),
                "expected rejected: {base}"
            );
        }
    }

    #[test]
    fn chat_url_normalizes_trailing_slash() {
        let config = DeepSeekConfig::default();
        assert_eq!(
            config.chat_completions_url(),
            "https://api.deepseek.com/chat/completions"
        );
    }
}
