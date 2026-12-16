use std::io::{BufRead, ErrorKind, Write};
use std::sync::Arc;

use serde_json::Value;

use crate::handler::parse_error_response;
use crate::{AgentBackend, McpHandler, MAX_STDIO_LINE_BYTES};

/// Serve MCP JSON-RPC messages over newline-delimited stdio.
///
/// Empty lines are skipped, invalid UTF-8 or malformed JSON lines produce a
/// JSON-RPC parse error response with a `null` id, and lines whose content
/// (excluding the trailing `\n`) exceeds 1 MiB return an error that stops the
/// loop. A line of exactly 1 MiB of content plus its trailing newline is
/// accepted.
pub fn serve_stdio<B: AgentBackend, R: BufRead, W: Write>(
    backend: Arc<B>,
    reader: R,
    writer: W,
) -> Result<(), String> {
    let handler = McpHandler::new(backend);
    let mut reader = reader;
    let mut writer = writer;
    let mut line: Vec<u8> = Vec::new();

    loop {
        if read_bounded_line(&mut reader, &mut line, MAX_STDIO_LINE_BYTES)?.is_none() {
            break;
        }
        let Ok(text) = std::str::from_utf8(&line) else {
            write_value(&mut writer, &parse_error_response())?;
            continue;
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let request: Value = match serde_json::from_str(trimmed) {
            Ok(value) => value,
            Err(_) => {
                write_value(&mut writer, &parse_error_response())?;
                continue;
            }
        };
        if let Some(response) = handler.handle(request) {
            write_value(&mut writer, &response)?;
        }
    }

    Ok(())
}

fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    line: &mut Vec<u8>,
    limit: usize,
) -> Result<Option<usize>, String> {
    line.clear();
    loop {
        let (chunk_len, found_newline) = {
            let available = match reader.fill_buf() {
                Ok(available) => available,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => return Err(format!("failed to read MCP stdio input: {err}")),
            };
            if available.is_empty() {
                if line.is_empty() {
                    return Ok(None);
                }
                return Ok(Some(line.len()));
            }
            match available.iter().position(|&byte| byte == b'\n') {
                Some(position) => {
                    // The trailing newline delimiter does not count toward
                    // the content limit: MAX bytes + '\n' is accepted.
                    if line.len() + position > limit {
                        return Err(oversized_line_error(limit));
                    }
                    let take = position + 1;
                    line.extend_from_slice(&available[..take]);
                    (take, true)
                }
                None => {
                    let take = available.len();
                    if line.len() + take > limit {
                        return Err(oversized_line_error(limit));
                    }
                    line.extend_from_slice(available);
                    (take, false)
                }
            }
        };
        reader.consume(chunk_len);
        if found_newline {
            return Ok(Some(line.len()));
        }
    }
}

fn oversized_line_error(limit: usize) -> String {
    format!("MCP stdio input line exceeds the maximum of {limit} bytes")
}

fn write_value<W: Write>(writer: &mut W, value: &Value) -> Result<(), String> {
    let serialized = value.to_string();
    writer
        .write_all(serialized.as_bytes())
        .and_then(|()| writer.write_all(b"\n"))
        .and_then(|()| writer.flush())
        .map_err(|err| format!("failed to write MCP stdio output: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::sync::{Arc, Mutex};

    use serde_json::json;

    use crate::{
        ActRequest, AgentBackend, RunGoalRequest, ScreenshotRequest, MCP_PROTOCOL_VERSION,
    };

    #[derive(Default)]
    struct FakeBackend {
        calls: Mutex<Vec<String>>,
    }

    impl FakeBackend {
        fn record(&self, tool: &str) -> Result<Value, String> {
            self.calls.lock().unwrap().push(tool.to_string());
            Ok(json!({ "tool": tool, "ok": true }))
        }
    }

    impl AgentBackend for FakeBackend {
        fn observe(&self) -> Result<Value, String> {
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

    #[test]
    fn serve_stdio_handles_requests_notifications_and_parse_errors() {
        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n",
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
            "\n",
            "{not valid json}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"observe\"}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":\"ping-1\",\"method\":\"ping\"}"
        );
        let backend = Arc::new(FakeBackend::default());
        let mut output = Vec::new();
        serve_stdio(
            Arc::clone(&backend),
            Cursor::new(input.as_bytes().to_vec()),
            &mut output,
        )
        .expect("serve stdio");

        let text = String::from_utf8(output).expect("utf8 output");
        assert!(text.ends_with('\n'));
        assert_eq!(text.matches('\n').count(), 4);
        let responses: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).expect("output line is JSON"))
            .collect();
        assert_eq!(responses.len(), 4);

        assert_eq!(responses[0]["id"], 1);
        assert_eq!(
            responses[0]["result"]["protocolVersion"],
            MCP_PROTOCOL_VERSION
        );

        assert!(responses[1]["id"].is_null());
        assert_eq!(responses[1]["error"]["code"], -32700);

        assert_eq!(responses[2]["id"], 2);
        assert_eq!(responses[2]["result"]["isError"], false);
        let tool_text = responses[2]["result"]["content"][0]["text"]
            .as_str()
            .expect("tool text");
        let tool_value: Value = serde_json::from_str(tool_text).expect("tool text is JSON");
        assert_eq!(tool_value, json!({ "tool": "observe", "ok": true }));

        assert_eq!(responses[3]["id"], "ping-1");
        assert_eq!(responses[3]["result"], json!({}));

        assert_eq!(*backend.calls.lock().unwrap(), vec!["observe".to_string()]);
    }

    #[test]
    fn serve_stdio_reports_invalid_utf8_as_parse_error_and_continues() {
        let mut input = Vec::new();
        input.extend_from_slice(&[0xFF, 0xFE, b'\n']);
        input.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"ping\"}\n");
        let backend = Arc::new(FakeBackend::default());
        let mut output = Vec::new();
        serve_stdio(backend, Cursor::new(input), &mut output).expect("serve stdio");

        let text = String::from_utf8(output).expect("utf8 output");
        let responses: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).expect("output line is JSON"))
            .collect();
        assert_eq!(responses.len(), 2);
        assert!(responses[0]["id"].is_null());
        assert_eq!(responses[0]["error"]["code"], -32700);
        assert_eq!(responses[1]["id"], 7);
        assert_eq!(responses[1]["result"], json!({}));
    }

    #[test]
    fn serve_stdio_rejects_oversized_line() {
        let mut input = vec![b'a'; MAX_STDIO_LINE_BYTES + 1];
        input.push(b'\n');
        let backend = Arc::new(FakeBackend::default());
        let mut output = Vec::new();
        let result = serve_stdio(backend, Cursor::new(input), &mut output);
        let error = result.expect_err("oversized line must fail");
        assert!(error.contains("maximum"));
        assert!(output.is_empty());
    }

    #[test]
    fn read_bounded_line_limit_excludes_trailing_newline() {
        let mut line = Vec::new();

        let mut exact = vec![b'a'; MAX_STDIO_LINE_BYTES];
        exact.push(b'\n');
        let mut reader = Cursor::new(exact);
        let read = read_bounded_line(&mut reader, &mut line, MAX_STDIO_LINE_BYTES)
            .expect("exact limit with newline must be accepted");
        assert_eq!(read, Some(MAX_STDIO_LINE_BYTES + 1));
        assert_eq!(line.len(), MAX_STDIO_LINE_BYTES + 1);
        assert!(line[..MAX_STDIO_LINE_BYTES]
            .iter()
            .all(|&byte| byte == b'a'));
        assert_eq!(line.last(), Some(&b'\n'));

        let mut too_long = vec![b'a'; MAX_STDIO_LINE_BYTES + 1];
        too_long.push(b'\n');
        let mut reader = Cursor::new(too_long);
        let error = read_bounded_line(&mut reader, &mut line, MAX_STDIO_LINE_BYTES)
            .expect_err("one byte over limit must fail");
        assert!(error.contains("maximum"));

        let mut eof_exact = vec![b'a'; MAX_STDIO_LINE_BYTES];
        let mut reader = Cursor::new(eof_exact.as_slice());
        let read = read_bounded_line(&mut reader, &mut line, MAX_STDIO_LINE_BYTES)
            .expect("exact limit at EOF must be accepted");
        assert_eq!(read, Some(MAX_STDIO_LINE_BYTES));

        eof_exact.push(b'a');
        let mut reader = Cursor::new(eof_exact.as_slice());
        let error = read_bounded_line(&mut reader, &mut line, MAX_STDIO_LINE_BYTES)
            .expect_err("one byte over limit at EOF must fail");
        assert!(error.contains("maximum"));
    }

    #[test]
    fn serve_stdio_accepts_line_at_exact_max_content_length() {
        let message = br#"{"jsonrpc":"2.0","id":5,"method":"ping"}"#;
        let mut input = vec![b' '; MAX_STDIO_LINE_BYTES - message.len()];
        input.extend_from_slice(message);
        input.push(b'\n');
        assert_eq!(input.len(), MAX_STDIO_LINE_BYTES + 1);

        let backend = Arc::new(FakeBackend::default());
        let mut output = Vec::new();
        serve_stdio(backend, Cursor::new(input), &mut output).expect("serve stdio");
        let text = String::from_utf8(output).expect("utf8 output");
        let responses: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).expect("output line is JSON"))
            .collect();
        assert_eq!(responses.len(), 1);
        assert_eq!(responses[0]["id"], 5);
        assert_eq!(responses[0]["result"], json!({}));
    }
}
