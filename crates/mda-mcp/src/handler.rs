use std::sync::Arc;

use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::{
    ActRequest, AgentBackend, RunGoalRequest, ScreenshotRequest, MAX_CLIENT_TOKEN_CHARS,
    MAX_GOAL_CHARS, MAX_MONITOR_ID_CHARS, MCP_PROTOCOL_VERSION, MCP_SERVER_NAME,
};

pub(crate) const ERR_PARSE_ERROR: i64 = -32700;
const ERR_METHOD_NOT_FOUND: i64 = -32601;
const ERR_INVALID_PARAMS: i64 = -32602;
const JSONRPC_VERSION: &str = "2.0";
const MAX_TOOL_NAME_ERROR_CHARS: usize = 64;
const MAX_ARGUMENT_ERROR_CHARS: usize = 256;

/// JSON-RPC 2.0 handler mapping MCP methods onto an [`AgentBackend`].
pub struct McpHandler<B: AgentBackend> {
    backend: Arc<B>,
}

impl<B: AgentBackend> McpHandler<B> {
    pub fn new(backend: Arc<B>) -> Self {
        Self { backend }
    }

    /// Handle one decoded JSON-RPC message.
    ///
    /// Returns `None` for notifications (messages without an `id`) and the
    /// JSON-RPC response otherwise.
    pub fn handle(&self, request: Value) -> Option<Value> {
        let Value::Object(object) = request else {
            return Some(error_response(
                Value::Null,
                ERR_INVALID_PARAMS,
                "request must be a JSON object",
            ));
        };

        let id = {
            let id = object.get("id")?;
            if !(id.is_string() || id.is_number() || id.is_null()) {
                return Some(error_response(
                    Value::Null,
                    ERR_INVALID_PARAMS,
                    "request id must be a string, number or null",
                ));
            }
            id.clone()
        };

        match object.get("jsonrpc").and_then(Value::as_str) {
            Some(JSONRPC_VERSION) => {}
            _ => {
                return Some(error_response(
                    id,
                    ERR_INVALID_PARAMS,
                    "jsonrpc must be \"2.0\"",
                ))
            }
        }

        let Some(method) = object.get("method").and_then(Value::as_str) else {
            return Some(error_response(
                id,
                ERR_INVALID_PARAMS,
                "method must be a string",
            ));
        };

        let result = match method {
            "initialize" => Ok(json!({
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": MCP_SERVER_NAME,
                    "version": env!("CARGO_PKG_VERSION"),
                }
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tool_definitions() })),
            "tools/call" => self.handle_tools_call(object.get("params")),
            _ => Err(RpcError::new(ERR_METHOD_NOT_FOUND, "method not found")),
        };

        Some(match result {
            Ok(result) => success_response(id, result),
            Err(error) => error_response(id, error.code, &error.message),
        })
    }

    fn handle_tools_call(&self, params: Option<&Value>) -> Result<Value, RpcError> {
        let Some(params) = params.and_then(Value::as_object) else {
            return Err(RpcError::invalid_params("params must be an object"));
        };
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return Err(RpcError::invalid_params("params.name must be a string"));
        };
        let arguments = match params.get("arguments") {
            None => Value::Object(Map::new()),
            Some(Value::Object(arguments)) => Value::Object(arguments.clone()),
            Some(_) => {
                return Err(RpcError::invalid_params(
                    "params.arguments must be an object",
                ))
            }
        };

        let outcome = self.dispatch_tool(name, arguments)?;
        Ok(match outcome {
            ToolOutcome::Success(value) => json!({
                "content": [{ "type": "text", "text": value.to_string() }],
                "isError": false,
            }),
            ToolOutcome::BackendError(message) => json!({
                "content": [{ "type": "text", "text": message }],
                "isError": true,
            }),
        })
    }

    fn dispatch_tool(&self, name: &str, args: Value) -> Result<ToolOutcome, RpcError> {
        match name {
            "observe" => {
                parse_args::<NoArgs>(name, args)?;
                Ok(outcome_from_result(self.backend.observe()))
            }
            "screenshot" => {
                let request: ScreenshotRequest = parse_args(name, args)?;
                let request = validate_screenshot(request).map_err(RpcError::invalid_params)?;
                Ok(outcome_from_result(self.backend.screenshot(request)))
            }
            "act" => {
                let request: ActRequest = parse_args(name, args)?;
                let request = validate_act(request).map_err(RpcError::invalid_params)?;
                Ok(outcome_from_result(self.backend.act(request)))
            }
            "run_goal" => {
                let request: RunGoalRequest = parse_args(name, args)?;
                let request = validate_run_goal(request).map_err(RpcError::invalid_params)?;
                Ok(outcome_from_result(self.backend.run_goal(request)))
            }
            "status" => {
                parse_args::<NoArgs>(name, args)?;
                Ok(outcome_from_result(self.backend.status()))
            }
            "stop" => {
                parse_args::<NoArgs>(name, args)?;
                Ok(outcome_from_result(self.backend.stop()))
            }
            other => Err(RpcError::invalid_params(format!(
                "unknown tool: {}",
                truncate_for_error(other, MAX_TOOL_NAME_ERROR_CHARS)
            ))),
        }
    }
}

/// MCP tool definitions returned by `tools/list`.
pub fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "observe",
            "description": "Observe the current MultiDive AI state: privacy and execution mode, perception status, last external foreground target title/process, and a bounded summary of the current plan. Read-only; respects private mode and excluded apps. In private mode target and plan are null and perception is redacted. No pixels, monitor layout, UI Automation snapshot or secrets are returned.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }),
        json!({
            "name": "screenshot",
            "description": "Capture a fresh opt-in screenshot of a monitor and return its geometry. Respects privacy mode and excluded apps; screenshots are never logged, cached or persisted.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "monitor_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_MONITOR_ID_CHARS,
                        "description": "Optional non-empty monitor identifier to capture; when omitted the default/primary monitor is used."
                    }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "act",
            "description": "Execute one step of a plan that was created or approved in the MultiDive AI UI (plans created or approved in the UI can be acted on if the caller has the UI-issued client token). Plans generated through MCP run_goal are dry-run only and cannot be executed via act; to execute actions, generate a plan in the MultiDive AI UI. Sensitive or destructive steps still require user confirmation in the MultiDive AI UI; the MCP client cannot self-confirm, pass confirmation flags or bypass two-step confirmation.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "plan_id": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Identifier of the current plan."
                    },
                    "sequence": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "1-based step sequence within the plan."
                    },
                    "client_token": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_CLIENT_TOKEN_CHARS,
                        "description": "Per-plan client token returned with the plan."
                    }
                },
                "required": ["plan_id", "sequence", "client_token"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "run_goal",
            "description": "Plan a goal in dry-run mode only; it never executes actions or injects input. Plans created this way are dry-run only and cannot be executed via MCP act; to execute actions, generate a plan in the MultiDive AI UI and call act with the UI-issued client token. Returns the dry-run plan including planId, steps and the clientToken bound to that plan.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "goal": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_GOAL_CHARS,
                        "description": "Goal to plan, trimmed, at most 4000 characters."
                    },
                    "include_screenshot": {
                        "type": "boolean",
                        "default": false,
                        "description": "Opt-in fresh screenshot attachment; off by default."
                    },
                    "continue_cycle": {
                        "type": "boolean",
                        "default": false,
                        "description": "Continue a replanning cycle for the same goal after an executed step; never executes anything."
                    }
                },
                "required": ["goal"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "status",
            "description": "Return MultiDive AI status: app version and platform, execution mode, privacy mode, whether a plan is available, and local MCP server state (running, port, URL, token-configured flag and detail). Read-only; never returns secret values or tokens.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }),
        json!({
            "name": "stop",
            "description": "Trigger the global stop: cancel the active dry-run, stop continuous perception and clear the overlay. Never injects input.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }),
    ]
}

pub(crate) fn parse_error_response() -> Value {
    error_response(Value::Null, ERR_PARSE_ERROR, "Parse error")
}

fn success_response(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": JSONRPC_VERSION,
        "id": id,
        "result": result,
    })
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": JSONRPC_VERSION,
        "id": id,
        "error": {
            "code": code,
            "message": message,
        },
    })
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
struct RpcError {
    code: i64,
    message: String,
}

impl RpcError {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(ERR_INVALID_PARAMS, message)
    }
}

enum ToolOutcome {
    Success(Value),
    BackendError(String),
}

fn outcome_from_result(result: Result<Value, String>) -> ToolOutcome {
    match result {
        Ok(value) => ToolOutcome::Success(value),
        Err(message) => ToolOutcome::BackendError(message),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

fn parse_args<T: for<'de> Deserialize<'de>>(tool: &str, args: Value) -> Result<T, RpcError> {
    serde_json::from_value(args).map_err(|err| {
        let detail = truncate_for_error(&err.to_string(), MAX_ARGUMENT_ERROR_CHARS);
        RpcError::invalid_params(format!("invalid arguments for `{tool}`: {detail}"))
    })
}

fn truncate_for_error(value: &str, limit: usize) -> String {
    value.chars().take(limit).collect()
}

fn validate_screenshot(mut request: ScreenshotRequest) -> Result<ScreenshotRequest, String> {
    if let Some(monitor_id) = request.monitor_id.take() {
        if monitor_id.chars().any(char::is_control) {
            return Err("monitor_id must not contain control characters".to_string());
        }
        let normalized = monitor_id.trim().to_string();
        if normalized.is_empty() {
            return Err("monitor_id must not be empty".to_string());
        }
        if normalized.chars().count() > MAX_MONITOR_ID_CHARS {
            return Err(format!(
                "monitor_id must be at most {MAX_MONITOR_ID_CHARS} characters"
            ));
        }
        request.monitor_id = Some(normalized);
    }
    Ok(request)
}

fn validate_act(mut request: ActRequest) -> Result<ActRequest, String> {
    if request.plan_id == 0 {
        return Err("plan_id must be at least 1".to_string());
    }
    if request.sequence == 0 {
        return Err("sequence must be at least 1".to_string());
    }
    if request.client_token.chars().any(char::is_control) {
        return Err("client_token must not contain control characters".to_string());
    }
    let normalized = request.client_token.trim().to_string();
    if normalized.is_empty() {
        return Err("client_token must not be empty".to_string());
    }
    if normalized.chars().count() > MAX_CLIENT_TOKEN_CHARS {
        return Err(format!(
            "client_token must be at most {MAX_CLIENT_TOKEN_CHARS} characters"
        ));
    }
    request.client_token = normalized;
    Ok(request)
}

fn validate_run_goal(mut request: RunGoalRequest) -> Result<RunGoalRequest, String> {
    if request
        .goal
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(
            "goal must not contain control characters other than newline, carriage return or tab"
                .to_string(),
        );
    }
    let normalized = request.goal.trim().to_string();
    if normalized.is_empty() {
        return Err("goal must not be empty".to_string());
    }
    if normalized.chars().count() > MAX_GOAL_CHARS {
        return Err(format!("goal must be at most {MAX_GOAL_CHARS} characters"));
    }
    request.goal = normalized;
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Call {
        Observe,
        Screenshot(ScreenshotRequest),
        Act(ActRequest),
        RunGoal(RunGoalRequest),
        Status,
        Stop,
    }

    struct FakeBackend {
        calls: Mutex<Vec<Call>>,
        fail: AtomicBool,
    }

    impl FakeBackend {
        fn new() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                fail: AtomicBool::new(false),
            }
        }

        fn record(&self, call: Call) -> Result<Value, String> {
            let tool = match &call {
                Call::Observe => "observe",
                Call::Screenshot(_) => "screenshot",
                Call::Act(_) => "act",
                Call::RunGoal(_) => "run_goal",
                Call::Status => "status",
                Call::Stop => "stop",
            };
            self.calls.lock().unwrap().push(call);
            if self.fail.load(Ordering::SeqCst) {
                Err(format!("{tool} backend failure"))
            } else {
                Ok(json!({ "tool": tool, "ok": true }))
            }
        }
    }

    impl AgentBackend for FakeBackend {
        fn observe(&self) -> Result<Value, String> {
            self.record(Call::Observe)
        }

        fn screenshot(&self, request: ScreenshotRequest) -> Result<Value, String> {
            self.record(Call::Screenshot(request))
        }

        fn act(&self, request: ActRequest) -> Result<Value, String> {
            self.record(Call::Act(request))
        }

        fn run_goal(&self, request: RunGoalRequest) -> Result<Value, String> {
            self.record(Call::RunGoal(request))
        }

        fn status(&self) -> Result<Value, String> {
            self.record(Call::Status)
        }

        fn stop(&self) -> Result<Value, String> {
            self.record(Call::Stop)
        }
    }

    fn handler_with_fake() -> (McpHandler<FakeBackend>, Arc<FakeBackend>) {
        let backend = Arc::new(FakeBackend::new());
        (McpHandler::new(Arc::clone(&backend)), backend)
    }

    fn tool_call(id: i64, name: &str, arguments: Value) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments },
        })
    }

    fn assert_rpc_error(response: &Value, expected_code: i64) {
        assert_eq!(response["jsonrpc"], "2.0");
        assert!(response.get("result").is_none());
        assert_eq!(response["error"]["code"], expected_code);
        assert!(response["error"]["message"]
            .as_str()
            .is_some_and(|message| !message.is_empty()));
    }

    fn assert_tool_success(response: &Value, tool: &str, expected_id: i64) {
        assert_eq!(response["jsonrpc"], "2.0");
        assert_eq!(response["id"], expected_id);
        assert!(response.get("error").is_none());
        assert_eq!(response["result"]["isError"], false);
        let content = response["result"]["content"]
            .as_array()
            .expect("content array");
        assert_eq!(content.len(), 1);
        assert_eq!(content[0]["type"], "text");
        let text = content[0]["text"].as_str().expect("text content");
        let parsed: Value = serde_json::from_str(text).expect("tool text is JSON");
        assert_eq!(parsed, json!({ "tool": tool, "ok": true }));
    }

    #[test]
    fn initialize_returns_protocol_and_server_info() {
        let (handler, backend) = handler_with_fake();
        let response = handler
            .handle(json!({
                "jsonrpc": "2.0",
                "id": "init-1",
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": { "name": "test", "version": "1" }
                }
            }))
            .expect("initialize response");
        assert_eq!(response["jsonrpc"], "2.0");
        assert_eq!(response["id"], "init-1");
        assert!(response.get("error").is_none());
        assert_eq!(response["result"]["protocolVersion"], MCP_PROTOCOL_VERSION);
        assert_eq!(response["result"]["capabilities"]["tools"], json!({}));
        assert_eq!(response["result"]["serverInfo"]["name"], MCP_SERVER_NAME);
        assert_eq!(
            response["result"]["serverInfo"]["version"],
            env!("CARGO_PKG_VERSION")
        );
        assert!(backend.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn ping_and_notifications() {
        let (handler, _backend) = handler_with_fake();

        let pong = handler
            .handle(json!({ "jsonrpc": "2.0", "id": 7, "method": "ping" }))
            .expect("ping response");
        assert_eq!(pong["jsonrpc"], "2.0");
        assert_eq!(pong["id"], 7);
        assert_eq!(pong["result"], json!({}));

        assert!(handler
            .handle(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
            .is_none());
        assert!(handler
            .handle(json!({ "jsonrpc": "2.0", "method": "unknown/notification" }))
            .is_none());
        assert!(handler.handle(json!({ "method": 5 })).is_none());
    }

    #[test]
    fn tools_list_exposes_six_tools_and_act_schema_blocks_confirmation() {
        let (handler, backend) = handler_with_fake();
        let response = handler
            .handle(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }))
            .expect("tools/list response");
        assert_eq!(response["id"], 2);
        let tools = response["result"]["tools"].as_array().expect("tools array");
        let names: Vec<&str> = tools
            .iter()
            .map(|tool| tool["name"].as_str().expect("tool name"))
            .collect();
        assert_eq!(
            names,
            vec!["observe", "screenshot", "act", "run_goal", "status", "stop"]
        );
        for tool in tools {
            let description = tool["description"].as_str().expect("description");
            assert!(!description.is_empty());
            let schema = tool["inputSchema"].as_object().expect("inputSchema object");
            assert_eq!(tool["inputSchema"]["type"], "object");
            assert_eq!(schema["additionalProperties"], false);
        }
        assert_eq!(tool_definitions().len(), 6);

        let act = &tools[2];
        let description = act["description"]
            .as_str()
            .expect("act description")
            .to_ascii_lowercase();
        assert!(description.contains("multidive"));
        assert!(description.contains("ui"));
        assert!(description.contains("cannot self-confirm"));
        assert!(description.contains("created or approved in the multidive ai ui"));
        assert!(description.contains("ui-issued client token"));
        assert!(description.contains("run_goal"));
        assert!(description.contains("dry-run only"));
        assert!(description.contains("cannot be executed via act"));
        assert!(description.contains("generate a plan in the multidive ai ui"));
        assert!(!description.contains("user must review"));

        let properties = act["inputSchema"]["properties"]
            .as_object()
            .expect("act properties");
        let mut keys: Vec<&str> = properties.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, vec!["client_token", "plan_id", "sequence"]);
        let required: Vec<&str> = act["inputSchema"]["required"]
            .as_array()
            .expect("act required")
            .iter()
            .map(|value| value.as_str().expect("required field"))
            .collect();
        assert_eq!(required, vec!["plan_id", "sequence", "client_token"]);

        let run_goal_description = tools[3]["description"]
            .as_str()
            .expect("run_goal description")
            .to_ascii_lowercase();
        assert!(run_goal_description.contains("dry-run"));
        assert!(run_goal_description.contains("never executes"));
        assert!(run_goal_description.contains("generate a plan in the multidive ai ui"));
        assert!(run_goal_description.contains("ui-issued client token"));
        assert!(run_goal_description.contains("cannot be executed via mcp act"));
        assert!(!run_goal_description.contains("user review"));
        assert!(run_goal_description.contains("clienttoken"));
        let screenshot_description = tools[1]["description"]
            .as_str()
            .expect("screenshot description")
            .to_ascii_lowercase();
        assert!(screenshot_description.contains("privacy"));
        let screenshot_monitor_description = tools[1]["inputSchema"]["properties"]["monitor_id"]
            ["description"]
            .as_str()
            .expect("screenshot monitor_id description")
            .to_ascii_lowercase();
        assert!(screenshot_monitor_description.contains("default/primary monitor"));
        assert!(!screenshot_monitor_description.contains("current target monitor"));

        let observe_description = tools[0]["description"]
            .as_str()
            .expect("observe description")
            .to_ascii_lowercase();
        assert!(observe_description.contains("privacy and execution mode"));
        assert!(observe_description.contains("perception status"));
        assert!(observe_description.contains("foreground target title/process"));
        assert!(observe_description.contains("bounded summary"));
        assert!(observe_description.contains("no pixels"));
        assert!(!observe_description.contains("latest bounded ui automation snapshot"));

        let status_description = tools[4]["description"]
            .as_str()
            .expect("status description")
            .to_ascii_lowercase();
        assert!(status_description.contains("app version and platform"));
        assert!(status_description.contains("local mcp server state"));
        assert!(status_description.contains("never returns secret values or tokens"));
        assert!(!status_description.contains("secret availability"));
        assert!(backend.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn tools_call_dispatches_all_six_tools_with_expected_arguments() {
        let (handler, backend) = handler_with_fake();

        let observe = handler
            .handle(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": { "name": "observe" }
            }))
            .expect("observe response");
        assert_tool_success(&observe, "observe", 1);

        let screenshot = handler
            .handle(tool_call(
                2,
                "screenshot",
                json!({ "monitor_id": "monitor-2" }),
            ))
            .expect("screenshot response");
        assert_tool_success(&screenshot, "screenshot", 2);

        let act = handler
            .handle(tool_call(
                3,
                "act",
                json!({ "plan_id": 3, "sequence": 2, "client_token": "client-token-123" }),
            ))
            .expect("act response");
        assert_tool_success(&act, "act", 3);

        let run_goal = handler
            .handle(tool_call(
                4,
                "run_goal",
                json!({ "goal": "  Open settings  ", "include_screenshot": true }),
            ))
            .expect("run_goal response");
        assert_tool_success(&run_goal, "run_goal", 4);

        let run_goal_continue = handler
            .handle(tool_call(
                5,
                "run_goal",
                json!({ "goal": "again", "continue_cycle": true }),
            ))
            .expect("run_goal continue response");
        assert_tool_success(&run_goal_continue, "run_goal", 5);

        let status = handler
            .handle(tool_call(6, "status", json!({})))
            .expect("status response");
        assert_tool_success(&status, "status", 6);

        let stop = handler
            .handle(tool_call(7, "stop", json!({})))
            .expect("stop response");
        assert_tool_success(&stop, "stop", 7);

        let calls = backend.calls.lock().unwrap();
        assert_eq!(
            *calls,
            vec![
                Call::Observe,
                Call::Screenshot(ScreenshotRequest {
                    monitor_id: Some("monitor-2".to_string()),
                }),
                Call::Act(ActRequest {
                    plan_id: 3,
                    sequence: 2,
                    client_token: "client-token-123".to_string(),
                }),
                Call::RunGoal(RunGoalRequest {
                    goal: "Open settings".to_string(),
                    include_screenshot: true,
                    continue_cycle: false,
                }),
                Call::RunGoal(RunGoalRequest {
                    goal: "again".to_string(),
                    include_screenshot: false,
                    continue_cycle: true,
                }),
                Call::Status,
                Call::Stop,
            ]
        );
    }

    #[test]
    fn tools_call_backend_error_is_reported_with_is_error_true() {
        let (handler, backend) = handler_with_fake();
        backend.fail.store(true, Ordering::SeqCst);

        let response = handler
            .handle(tool_call(1, "observe", json!({})))
            .expect("observe response");
        assert_eq!(response["jsonrpc"], "2.0");
        assert_eq!(response["id"], 1);
        assert!(response.get("error").is_none());
        assert_eq!(response["result"]["isError"], true);
        let content = response["result"]["content"]
            .as_array()
            .expect("content array");
        assert_eq!(content.len(), 1);
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[0]["text"], "observe backend failure");
    }

    #[test]
    fn tools_call_rejects_unknown_tool_and_invalid_params() {
        let (handler, backend) = handler_with_fake();
        let invalid_requests = vec![
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call" }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": [] }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "arguments": {} }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": { "name": 7, "arguments": {} }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": { "name": "observe", "arguments": [] }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": { "name": "observe", "arguments": null }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": { "name": "observe", "arguments": "x" }
            }),
            tool_call(8, "does_not_exist", json!({})),
        ];
        for request in invalid_requests {
            let response = handler.handle(request).expect("response");
            assert_rpc_error(&response, ERR_INVALID_PARAMS);
        }
        assert!(backend.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn malformed_requests_and_unknown_methods() {
        let (handler, _backend) = handler_with_fake();

        let response = handler.handle(json!("not an object")).expect("response");
        assert_rpc_error(&response, ERR_INVALID_PARAMS);
        assert!(response["id"].is_null());

        let bad_version = handler
            .handle(json!({ "jsonrpc": "1.0", "id": 1, "method": "ping" }))
            .expect("response");
        assert_rpc_error(&bad_version, ERR_INVALID_PARAMS);
        assert_eq!(bad_version["id"], 1);

        let missing_method = handler
            .handle(json!({ "jsonrpc": "2.0", "id": 1 }))
            .expect("response");
        assert_rpc_error(&missing_method, ERR_INVALID_PARAMS);
        assert_eq!(missing_method["id"], 1);

        let bad_id = handler
            .handle(json!({ "jsonrpc": "2.0", "id": true, "method": "ping" }))
            .expect("response");
        assert_rpc_error(&bad_id, ERR_INVALID_PARAMS);
        assert!(bad_id["id"].is_null());

        let unknown_method = handler
            .handle(json!({ "jsonrpc": "2.0", "id": 9, "method": "resources/list" }))
            .expect("response");
        assert_rpc_error(&unknown_method, ERR_METHOD_NOT_FOUND);
        assert_eq!(unknown_method["id"], 9);
    }

    #[test]
    fn act_rejects_confirmation_fields_and_invalid_arguments() {
        let (handler, backend) = handler_with_fake();
        let long_token = "a".repeat(MAX_CLIENT_TOKEN_CHARS + 1);
        let invalid_arguments = vec![
            json!({
                "plan_id": 1, "sequence": 1, "client_token": "token-1", "confirm_risk": true
            }),
            json!({
                "plan_id": 1, "sequence": 1, "client_token": "token-1",
                "confirmation_token": "confirm-1"
            }),
            json!({
                "plan_id": 1, "sequence": 1, "client_token": "token-1", "extra": true
            }),
            json!({ "plan_id": 0, "sequence": 1, "client_token": "token-1" }),
            json!({ "plan_id": 1, "sequence": 0, "client_token": "token-1" }),
            json!({ "plan_id": -1, "sequence": 1, "client_token": "token-1" }),
            json!({ "plan_id": "1", "sequence": 1, "client_token": "token-1" }),
            json!({ "plan_id": 1.5, "sequence": 1, "client_token": "token-1" }),
            json!({ "plan_id": 1, "sequence": 1 }),
            json!({ "plan_id": 1, "sequence": 1, "client_token": "" }),
            json!({ "plan_id": 1, "sequence": 1, "client_token": "   " }),
            json!({ "plan_id": 1, "sequence": 1, "client_token": "abc\ndef" }),
            json!({ "plan_id": 1, "sequence": 1, "client_token": "abc\u{0000}def" }),
            json!({ "plan_id": 1, "sequence": 1, "client_token": long_token }),
        ];
        for arguments in invalid_arguments {
            let response = handler
                .handle(tool_call(1, "act", arguments))
                .expect("response");
            assert_rpc_error(&response, ERR_INVALID_PARAMS);
        }
        assert!(backend.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn run_goal_screenshot_and_no_arg_tools_reject_invalid_arguments() {
        let (handler, backend) = handler_with_fake();
        let long_goal = "g".repeat(MAX_GOAL_CHARS + 1);
        let invalid_run_goal = vec![
            json!({}),
            json!({ "goal": "" }),
            json!({ "goal": "   \n\t  " }),
            json!({ "goal": "has\u{0007}bell" }),
            json!({ "goal": "has\u{0000}nul" }),
            json!({ "goal": long_goal }),
            json!({ "goal": "ok", "include_screenshot": "yes" }),
            json!({ "goal": "ok", "continue_cycle": 1 }),
            json!({ "goal": "ok", "extra": false }),
        ];
        for arguments in invalid_run_goal {
            let response = handler
                .handle(tool_call(1, "run_goal", arguments))
                .expect("response");
            assert_rpc_error(&response, ERR_INVALID_PARAMS);
        }

        let long_monitor = "m".repeat(MAX_MONITOR_ID_CHARS + 1);
        let invalid_screenshot = vec![
            json!({ "monitor_id": "" }),
            json!({ "monitor_id": "   " }),
            json!({ "monitor_id": "mon\titor" }),
            json!({ "monitor_id": "mon\nitor" }),
            json!({ "monitor_id": long_monitor }),
            json!({ "monitor_id": 5 }),
            json!({ "monitor": "monitor-1" }),
        ];
        for arguments in invalid_screenshot {
            let response = handler
                .handle(tool_call(1, "screenshot", arguments))
                .expect("response");
            assert_rpc_error(&response, ERR_INVALID_PARAMS);
        }

        for tool in ["observe", "status", "stop"] {
            for arguments in [
                json!({ "unexpected": true }),
                json!([]),
                json!(null),
                json!("x"),
            ] {
                let response = handler
                    .handle(tool_call(1, tool, arguments))
                    .expect("response");
                assert_rpc_error(&response, ERR_INVALID_PARAMS);
            }
        }
        assert!(backend.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn boundary_values_within_limits_are_accepted() {
        let (handler, backend) = handler_with_fake();

        let token = "t".repeat(MAX_CLIENT_TOKEN_CHARS);
        let response = handler
            .handle(tool_call(
                1,
                "act",
                json!({ "plan_id": 1, "sequence": 1, "client_token": token.clone() }),
            ))
            .expect("act response");
        assert_tool_success(&response, "act", 1);

        let goal = format!(
            "{}\n\t\r{}",
            "g".repeat(100),
            "h".repeat(MAX_GOAL_CHARS - 103)
        );
        assert_eq!(goal.chars().count(), MAX_GOAL_CHARS);
        let padded_goal = format!("  {goal}  ");
        let response = handler
            .handle(tool_call(2, "run_goal", json!({ "goal": padded_goal })))
            .expect("run_goal response");
        assert_tool_success(&response, "run_goal", 2);

        let monitor_id = "m".repeat(MAX_MONITOR_ID_CHARS);
        let response = handler
            .handle(tool_call(
                3,
                "screenshot",
                json!({ "monitor_id": monitor_id.clone() }),
            ))
            .expect("screenshot response");
        assert_tool_success(&response, "screenshot", 3);

        let response = handler
            .handle(tool_call(4, "screenshot", json!({})))
            .expect("screenshot default response");
        assert_tool_success(&response, "screenshot", 4);

        let calls = backend.calls.lock().unwrap();
        assert_eq!(
            *calls,
            vec![
                Call::Act(ActRequest {
                    plan_id: 1,
                    sequence: 1,
                    client_token: token,
                }),
                Call::RunGoal(RunGoalRequest {
                    goal,
                    include_screenshot: false,
                    continue_cycle: false,
                }),
                Call::Screenshot(ScreenshotRequest {
                    monitor_id: Some(monitor_id),
                }),
                Call::Screenshot(ScreenshotRequest { monitor_id: None }),
            ]
        );
    }

    #[test]
    fn argument_and_unknown_tool_errors_are_truncated() {
        let (handler, backend) = handler_with_fake();

        let huge_field = format!("unknown_{}", "x".repeat(1000));
        let mut arguments = Map::new();
        arguments.insert(huge_field, Value::Bool(true));
        let response = handler
            .handle(tool_call(1, "act", Value::Object(arguments)))
            .expect("response");
        assert_rpc_error(&response, ERR_INVALID_PARAMS);
        let message = response["error"]["message"].as_str().expect("message");
        assert!(
            message.chars().count()
                <= "invalid arguments for `act`: ".len() + MAX_ARGUMENT_ERROR_CHARS
        );
        assert!(!message.contains(&"x".repeat(1000)));

        let long_tool_name = "t".repeat(500);
        let response = handler
            .handle(tool_call(2, &long_tool_name, json!({})))
            .expect("response");
        assert_rpc_error(&response, ERR_INVALID_PARAMS);
        let message = response["error"]["message"].as_str().expect("message");
        assert!(message.chars().count() <= "unknown tool: ".len() + MAX_TOOL_NAME_ERROR_CHARS);
        assert!(!message.contains(&long_tool_name));

        assert!(backend.calls.lock().unwrap().is_empty());
    }
}
