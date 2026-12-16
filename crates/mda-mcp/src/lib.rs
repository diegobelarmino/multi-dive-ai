//! Local Model Context Protocol (MCP) server core for MultiDive AI.
//!
//! The crate is transport- and UI-agnostic: an [`AgentBackend`] implementation
//! (wired by the Tauri app) exposes the desktop agent capabilities, while
//! [`McpHandler`] maps MCP JSON-RPC 2.0 requests onto that trait. Two local
//! transports are provided: [`serve_stdio`] for newline-delimited stdio and
//! [`LoopbackHttpServer`] for an authenticated HTTP/1.1 loopback endpoint.

mod handler;
mod http;
mod stdio;

use serde::Deserialize;

pub use handler::{tool_definitions, McpHandler};
pub use http::LoopbackHttpServer;
pub use stdio::serve_stdio;

/// Server name reported by the MCP `initialize` response.
pub const MCP_SERVER_NAME: &str = "multidive-ai";
/// MCP protocol version implemented by this server.
pub const MCP_PROTOCOL_VERSION: &str = "2025-06-18";

pub(crate) const MAX_STDIO_LINE_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_HTTP_HEADER_BYTES: usize = 8 * 1024;
pub(crate) const MAX_HTTP_BODY_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_GOAL_CHARS: usize = 4000;
pub(crate) const MAX_CLIENT_TOKEN_CHARS: usize = 200;
pub(crate) const MAX_MONITOR_ID_CHARS: usize = 120;
pub(crate) const MIN_BEARER_TOKEN_CHARS: usize = 16;

/// Arguments for the `screenshot` tool.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScreenshotRequest {
    pub monitor_id: Option<String>,
}

/// Arguments for the `act` tool.
///
/// There are deliberately no confirmation fields here: a sensitive or
/// destructive step can only be confirmed by the user in the MultiDive AI UI.
/// Unknown fields (including `confirm_risk` or `confirmation_token`) are
/// rejected during deserialization so an MCP client cannot self-confirm.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActRequest {
    pub plan_id: u64,
    pub sequence: u64,
    pub client_token: String,
}

impl std::fmt::Debug for ActRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActRequest")
            .field("plan_id", &self.plan_id)
            .field("sequence", &self.sequence)
            .field("client_token", &"<redacted>")
            .finish()
    }
}

/// Arguments for the `run_goal` tool (dry-run planning only).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunGoalRequest {
    pub goal: String,
    #[serde(default)]
    pub include_screenshot: bool,
    #[serde(default)]
    pub continue_cycle: bool,
}

/// Backend implemented by the application to expose agent capabilities over MCP.
pub trait AgentBackend: Send + Sync {
    fn observe(&self) -> Result<serde_json::Value, String>;
    fn screenshot(&self, request: ScreenshotRequest) -> Result<serde_json::Value, String>;
    fn act(&self, request: ActRequest) -> Result<serde_json::Value, String>;
    fn run_goal(&self, request: RunGoalRequest) -> Result<serde_json::Value, String>;
    fn status(&self) -> Result<serde_json::Value, String>;
    fn stop(&self) -> Result<serde_json::Value, String>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn act_request_debug_redacts_client_token() {
        let request = ActRequest {
            plan_id: 7,
            sequence: 2,
            client_token: "secret-token-123".to_string(),
        };
        let debug = format!("{request:?}");
        assert!(!debug.contains("secret-token-123"));
        assert!(debug.contains("<redacted>"));
        assert!(debug.contains("plan_id: 7"));
        assert!(debug.contains("sequence: 2"));
    }
}
