//! Action parsing from model output.
//!
//! Planners can emit NDJSON objects, a JSON array, a single JSON object, or
//! objects wrapped in prose / fenced code fences. The streaming parser
//! extracts each complete JSON object as soon as its closing brace arrives so
//! actions can be reviewed and executed while the model is still writing.

use crate::{Action, CoreError};

/// Parse a full model response into validated actions.
pub fn parse_actions(raw: &str) -> Result<Vec<Action>, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::NoActionsFound);
    }

    if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) {
        let mut actions = Vec::new();
        collect_from_value(&value, &mut actions);
        if !actions.is_empty() {
            return Ok(actions);
        }
    }

    let mut actions = Vec::new();
    for candidate in balanced_objects(trimmed, false) {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&candidate.text) {
            if let Ok(action) = Action::from_value(&value) {
                actions.push(action);
            }
        }
    }
    if actions.is_empty() {
        Err(CoreError::NoActionsFound)
    } else {
        Ok(actions)
    }
}

fn collect_from_value(value: &serde_json::Value, out: &mut Vec<Action>) {
    match value {
        serde_json::Value::Array(items) => {
            for item in items {
                collect_from_value(item, out);
            }
        }
        serde_json::Value::Object(map) => {
            if let Some(serde_json::Value::Array(items)) = map.get("actions") {
                for item in items {
                    collect_from_value(item, out);
                }
            } else if let Ok(action) = Action::from_value(value) {
                out.push(action);
            }
        }
        _ => {}
    }
}

/// Incremental parser for streamed model output.
#[derive(Debug, Default)]
pub struct ActionStreamParser {
    buffer: String,
}

impl ActionStreamParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed a new text delta and return any actions that just became complete.
    pub fn push(&mut self, chunk: &str) -> Vec<Action> {
        self.buffer.push_str(chunk);
        let candidates = balanced_objects(&self.buffer, true);
        let mut actions = Vec::new();
        let mut consumed = 0usize;
        for candidate in candidates {
            consumed = candidate.end;
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&candidate.text) {
                if let Ok(action) = Action::from_value(&value) {
                    actions.push(action);
                }
            }
        }
        if consumed > 0 {
            self.buffer.drain(..consumed);
        }
        // Bound memory if prose never contains an object.
        if self.buffer.len() > 256 * 1024 && !self.buffer.contains('{') {
            self.buffer.clear();
        }
        actions
    }

    /// Flush trailing content (best effort at end of stream).
    pub fn finish(&mut self) -> Vec<Action> {
        let rest = std::mem::take(&mut self.buffer);
        let mut actions = Vec::new();
        for candidate in balanced_objects(&rest, false) {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&candidate.text) {
                if let Ok(action) = Action::from_value(&value) {
                    actions.push(action);
                }
            }
        }
        actions
    }

    pub fn buffered_len(&self) -> usize {
        self.buffer.len()
    }
}

struct Candidate {
    text: String,
    end: usize,
}

/// Find top-level balanced `{ ... }` regions while respecting JSON strings.
/// When `only_complete` is true, an unterminated trailing object is ignored.
fn balanced_objects(input: &str, only_complete: bool) -> Vec<Candidate> {
    let bytes = input.as_bytes();
    let mut results = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'{' {
            i += 1;
            continue;
        }
        let start = i;
        let mut depth = 0i32;
        let mut in_string = false;
        let mut escaped = false;
        let mut ended = false;
        while i < bytes.len() {
            let byte = bytes[i];
            if in_string {
                if escaped {
                    escaped = false;
                } else if byte == b'\\' {
                    escaped = true;
                } else if byte == b'"' {
                    in_string = false;
                }
            } else {
                match byte {
                    b'"' => in_string = true,
                    b'{' => depth += 1,
                    b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            results.push(Candidate {
                                text: input[start..=i].to_string(),
                                end: i + 1,
                            });
                            i += 1;
                            ended = true;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            i += 1;
        }
        if !ended {
            if only_complete {
                break;
            }
            // Unterminated object: skip past its opening brace.
            i = start + 1;
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ActionKind, NormalizedPoint};

    #[test]
    fn parses_ndjson_actions() {
        let raw = r#"
            {"action":"click","x":500,"y":250,"reason":"select field"}
            {"action":"type","text":"hello world"}
            {"action":"done","reason":"finished"}
        "#;
        let actions = parse_actions(raw).unwrap();
        assert_eq!(actions.len(), 3);
        assert_eq!(actions[0].kind, ActionKind::Click);
        assert_eq!(
            actions[0].point,
            Some(NormalizedPoint::new(500, 250).unwrap())
        );
        assert_eq!(actions[1].text.as_deref(), Some("hello world"));
        assert_eq!(actions[2].kind, ActionKind::Done);
    }

    #[test]
    fn parses_array_and_fenced_json() {
        let raw = "```json\n[{\"kind\":\"scroll\",\"direction\":\"down\"},{\"kind\":\"key\",\"key\":\"enter\"}]\n```";
        let actions = parse_actions(raw).unwrap();
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[0].amount, Some(-3));
        assert_eq!(actions[1].key.as_deref(), Some("enter"));
    }

    #[test]
    fn merges_keys_array_for_hotkeys() {
        let action = Action::from_value(
            &serde_json::json!({"kind": "hotkey", "keys": ["ctrl", "shift", "t"]}),
        )
        .unwrap();
        assert_eq!(action.key.as_deref(), Some("ctrl+shift+t"));
    }

    #[test]
    fn rejects_invalid_coordinates_and_missing_fields() {
        let bad = Action::from_value(&serde_json::json!({"action": "click", "x": 1200, "y": 10}));
        assert!(bad.is_err());
        let missing = Action::from_value(&serde_json::json!({"action": "type"}));
        assert!(missing.is_err());
        let unknown = Action::from_value(&serde_json::json!({"action": "teleport"}));
        assert!(unknown.is_err());
    }

    #[test]
    fn stream_parser_emits_when_object_completes() {
        let mut parser = ActionStreamParser::new();
        assert!(parser.push("Thinking... {\"action\":\"cl").is_empty());
        let first = parser.push("ick\",\"x\":100,\"y\":200}");
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].kind, ActionKind::Click);

        let second = parser.push("\n{\"action\":\"type\",\"text\":\"olá ");
        assert!(second.is_empty());
        let third = parser.push("mundo\"}{\"action\":\"done\"}");
        assert_eq!(third.len(), 2);
        assert_eq!(third[0].text.as_deref(), Some("olá mundo"));
        assert_eq!(third[1].kind, ActionKind::Done);
        assert_eq!(parser.buffered_len(), 0);
    }

    #[test]
    fn stream_parser_handles_braces_inside_strings() {
        let mut parser = ActionStreamParser::new();
        let actions = parser.push(r#"{"action":"type","text":"a } b { c"}"#);
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].text.as_deref(), Some("a } b { c"));
    }

    #[test]
    fn ignores_prose_and_invalid_objects() {
        let raw = "Sure! {not json} Then: {\"action\":\"move\",\"x\":0,\"y\":1000} Done.";
        let actions = parse_actions(raw).unwrap();
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].kind, ActionKind::Move);
    }
}
