//! Incremental Server-Sent Events decoding and DeepSeek stream chunks.

use crate::ProviderError;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

/// Byte-oriented SSE decoder safe against arbitrary chunk boundaries,
/// CRLF line endings and multi-byte UTF-8 split across reads.
#[derive(Debug, Default)]
pub struct SseDecoder {
    buffer: Vec<u8>,
    data_lines: Vec<String>,
    event_name: Option<String>,
}

impl SseDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bytes currently retained across the partial line buffer, pending
    /// `data:` lines and event name. Used by the HTTP client to bound memory
    /// growth on hostile streams.
    pub fn buffered_bytes(&self) -> usize {
        self.buffer.len()
            + self.data_lines.iter().map(String::len).sum::<usize>()
            + self.event_name.as_ref().map_or(0, String::len)
    }

    pub fn push(&mut self, bytes: &[u8]) -> Vec<SseEvent> {
        self.buffer.extend_from_slice(bytes);
        let mut events = Vec::new();
        while let Some(pos) = self.buffer.iter().position(|b| *b == b'\n') {
            let mut line: Vec<u8> = self.buffer.drain(..=pos).collect();
            line.pop(); // '\n'
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let line = String::from_utf8_lossy(&line);
            if line.is_empty() {
                self.flush_event(&mut events);
                continue;
            }
            if line.starts_with(':') {
                continue; // SSE comment / keep-alive
            }
            if let Some(rest) = line.strip_prefix("data:") {
                let value = rest.strip_prefix(' ').unwrap_or(rest);
                self.data_lines.push(value.to_string());
            } else if let Some(rest) = line.strip_prefix("event:") {
                self.event_name = Some(rest.trim().to_string());
            }
            // `id:` and `retry:` fields are irrelevant for chat completions.
        }
        events
    }

    /// Flush any trailing line/event when the HTTP stream ends.
    pub fn finish(&mut self) -> Vec<SseEvent> {
        let mut events = Vec::new();
        if !self.buffer.is_empty() {
            let remaining = std::mem::take(&mut self.buffer);
            let line = String::from_utf8_lossy(&remaining);
            let line = line.trim_end_matches('\r');
            if let Some(rest) = line.strip_prefix("data:") {
                let value = rest.strip_prefix(' ').unwrap_or(rest);
                self.data_lines.push(value.to_string());
            }
        }
        self.flush_event(&mut events);
        events
    }

    fn flush_event(&mut self, events: &mut Vec<SseEvent>) {
        if self.data_lines.is_empty() {
            self.event_name = None;
            return;
        }
        let data = self.data_lines.join("\n");
        self.data_lines.clear();
        events.push(SseEvent {
            event: self.event_name.take(),
            data,
        });
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamDelta {
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub reasoning: Option<String>,
    #[serde(default)]
    pub finish_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamChunk {
    Delta(StreamDelta),
    Done,
}

/// Parse one SSE `data` payload from DeepSeek's OpenAI-compatible stream.
pub fn parse_stream_chunk(data: &str) -> Result<StreamChunk, ProviderError> {
    let trimmed = data.trim();
    if trimmed.is_empty() {
        return Ok(StreamChunk::Delta(StreamDelta {
            content: None,
            reasoning: None,
            finish_reason: None,
        }));
    }
    if trimmed == "[DONE]" {
        return Ok(StreamChunk::Done);
    }
    let value: serde_json::Value =
        serde_json::from_str(trimmed).map_err(|err| ProviderError::InvalidJson(err.to_string()))?;
    if let Some(error) = value.get("error") {
        let message = error
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("unknown provider error");
        return Err(ProviderError::Api(message.to_string()));
    }
    let choice = value
        .get("choices")
        .and_then(|choices| choices.as_array())
        .and_then(|choices| choices.first());
    let Some(choice) = choice else {
        return Ok(StreamChunk::Delta(StreamDelta {
            content: None,
            reasoning: None,
            finish_reason: value
                .get("finish_reason")
                .and_then(|r| r.as_str())
                .map(str::to_string),
        }));
    };
    let delta = choice.get("delta");
    let content = delta
        .and_then(|d| d.get("content"))
        .and_then(|c| c.as_str())
        .map(str::to_string);
    let reasoning = delta
        .and_then(|d| d.get("reasoning_content"))
        .and_then(|c| c.as_str())
        .map(str::to_string);
    let finish_reason = choice
        .get("finish_reason")
        .and_then(|r| r.as_str())
        .map(str::to_string);
    Ok(StreamChunk::Delta(StreamDelta {
        content,
        reasoning,
        finish_reason,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_split_chunks_and_crlf() {
        let mut decoder = SseDecoder::new();
        let mut events = Vec::new();
        events.extend(decoder.push(b"data: {\"a\":"));
        events.extend(decoder.push(b"1}\r\n\r\ndata: [DO"));
        events.extend(decoder.push(b"NE]\n\n"));
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].data, "{\"a\":1}");
        assert_eq!(events[1].data, "[DONE]");
    }

    #[test]
    fn joins_multiline_data_and_handles_utf8_split() {
        let mut decoder = SseDecoder::new();
        let payload = "data: ol\u{e1}\ndata: mundo\n\n".as_bytes();
        let split = payload
            .windows(2)
            .position(|w| w == [0xc3, 0xa1])
            .map(|p| p + 1)
            .unwrap();
        let mut events = decoder.push(&payload[..split]);
        events.extend(decoder.push(&payload[split..]));
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "ol\u{e1}\nmundo");
    }

    #[test]
    fn ignores_comments_and_events_names() {
        let mut decoder = SseDecoder::new();
        let events = decoder.push(b": ping\nevent: message\ndata: hi\n\n");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event.as_deref(), Some("message"));
        assert_eq!(events[0].data, "hi");
    }

    #[test]
    fn buffered_bytes_tracks_partial_and_data_lines() {
        let mut decoder = SseDecoder::new();
        assert_eq!(decoder.buffered_bytes(), 0);
        assert!(decoder.push(b"data: par").is_empty());
        assert_eq!(decoder.buffered_bytes(), b"data: par".len());
        assert!(decoder.push(b"tial\n").is_empty());
        assert_eq!(decoder.buffered_bytes(), "partial".len());
        let events = decoder.push(b"data: second\n\n");
        assert_eq!(events.len(), 1);
        assert_eq!(decoder.buffered_bytes(), 0);
    }

    #[test]
    fn finish_flushes_trailing_event_without_blank_line() {
        let mut decoder = SseDecoder::new();
        assert!(decoder.push(b"data: [DONE]").is_empty());
        let events = decoder.finish();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "[DONE]");
    }

    #[test]
    fn parses_content_reasoning_and_done() {
        let chunk = parse_stream_chunk(
            r#"{"choices":[{"delta":{"content":"olá","reasoning_content":"pensando"},"finish_reason":null}]}"#,
        )
        .unwrap();
        assert_eq!(
            chunk,
            StreamChunk::Delta(StreamDelta {
                content: Some("olá".to_string()),
                reasoning: Some("pensando".to_string()),
                finish_reason: None,
            })
        );
        assert_eq!(parse_stream_chunk("[DONE]").unwrap(), StreamChunk::Done);
    }

    #[test]
    fn surfaces_provider_error_payload() {
        let err =
            parse_stream_chunk(r#"{"error":{"message":"insufficient balance"}}"#).unwrap_err();
        assert_eq!(err, ProviderError::Api("insufficient balance".to_string()));
    }
}
