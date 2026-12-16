//! Typed, allow-listed bridge to the `opencode-master` (`ocm`) CLI.
//!
//! The app never exposes raw secret values. Commands are executed directly
//! (no shell), classified before execution, and stdout/stderr are redacted.
//! `ocm secrets reveal` and literal value flags are denied outright.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OcmAccess {
    Allow,
    RequiresApproval,
    Denied(String),
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum OcmError {
    #[error("command denied by MultiDive OCM policy: {0}")]
    Denied(String),
    #[error("command requires explicit approval: {0}")]
    ApprovalRequired(String),
    #[error("failed to start opencode-master CLI: {0}")]
    Spawn(String),
    #[error("failed to read CLI output: {0}")]
    Io(String),
}

/// Commands that only read state and are safe to run for status/diagnostics.
const READ_ONLY_COMMANDS: &[&str] = &[
    "version",
    "doctor",
    "list",
    "models",
    "tools",
    "detect",
    "demo",
    "memory",
    "sessions",
    "instincts",
    "agentshield",
    "canvas",
];

/// Read-only subcommands allowed without approval for mixed commands.
const SAFE_READ_SUBCOMMANDS: &[&str] = &[
    "list", "show", "status", "inspect", "current", "doctor", "detect", "help", "version",
];

/// Flags that are safe on read-only mixed commands.
const SAFE_READ_FLAGS: &[&str] = &[
    "--json",
    "--all",
    "--verbose",
    "-v",
    "--help",
    "-h",
    "--version",
];

/// Classify `ocm <args...>` before execution.
pub fn classify_args(args: &[String]) -> OcmAccess {
    let lowered: Vec<String> = args.iter().map(|a| a.trim().to_ascii_lowercase()).collect();
    let Some(command) = lowered.first().map(String::as_str) else {
        return OcmAccess::Denied("empty command".to_string());
    };
    if command.is_empty() || command.starts_with('-') {
        return OcmAccess::Denied("missing subcommand".to_string());
    }

    if lowered
        .iter()
        .any(|arg| arg == "reveal" || arg.starts_with("--reveal") || arg.starts_with("--value"))
    {
        return OcmAccess::Denied(
            "secret reveal/value flags are not exposed to the app".to_string(),
        );
    }

    if command == "secrets" {
        let Some(sub) = lowered.get(1) else {
            return OcmAccess::Denied("secrets requires a subcommand".to_string());
        };
        return match sub.as_str() {
            "list" | "show" => {
                if lowered[2..]
                    .iter()
                    .all(|arg| SAFE_READ_FLAGS.contains(&arg.as_str()))
                {
                    OcmAccess::Allow
                } else {
                    OcmAccess::RequiresApproval
                }
            }
            "exec" | "add" | "update" | "remove" => OcmAccess::RequiresApproval,
            _ => OcmAccess::Denied(format!("unsupported secrets subcommand: {sub}")),
        };
    }

    if matches!(command, "rules" | "skills" | "mcp" | "worktree") {
        // Bare command prints help/usage; any explicit subcommand must be on
        // the read-only allow-list and trailing flags must be read-only too.
        // Unknown subcommands/flags fail closed to RequiresApproval.
        let rest = &lowered[1..];
        if rest.is_empty() {
            return OcmAccess::Allow;
        }
        let first_safe = SAFE_READ_SUBCOMMANDS.contains(&rest[0].as_str());
        let trailing_safe = rest[1..]
            .iter()
            .all(|arg| SAFE_READ_FLAGS.contains(&arg.as_str()));
        if first_safe && trailing_safe {
            return OcmAccess::Allow;
        }
        return OcmAccess::RequiresApproval;
    }

    if READ_ONLY_COMMANDS.contains(&command) {
        let rest = &lowered[1..];
        if rest
            .iter()
            .all(|arg| SAFE_READ_FLAGS.contains(&arg.as_str()))
        {
            return OcmAccess::Allow;
        }
        return OcmAccess::RequiresApproval;
    }

    OcmAccess::Denied(format!("command `{command}` is not in the allow-list"))
}

/// Redact likely secrets from CLI output before it reaches logs or the UI.
pub fn redact_sensitive(input: &str) -> String {
    static JSON_FIELDS: OnceLock<Regex> = OnceLock::new();
    static ENV_ASSIGNMENTS: OnceLock<Regex> = OnceLock::new();
    static BEARER: OnceLock<Regex> = OnceLock::new();
    static SK_KEYS: OnceLock<Regex> = OnceLock::new();
    static GITHUB_TOKENS: OnceLock<Regex> = OnceLock::new();

    let json_fields = JSON_FIELDS.get_or_init(|| {
        Regex::new(r#"(?i)"(api[_-]?key|token|secret|password|authorization|credential|private[_-]?key)"\s*:\s*"[^"]*""#)
            .expect("valid regex")
    });
    let env_assignments = ENV_ASSIGNMENTS.get_or_init(|| {
        Regex::new(r#"(?i)\b([A-Z0-9_]*(?:KEY|TOKEN|SECRET|PASSWORD|PASSWD|CREDENTIAL)[A-Z0-9_]*)\s*[=:]\s*("[^"]*"|'[^']*'|[^\s,;]+)"#)
            .expect("valid regex")
    });
    let bearer = BEARER
        .get_or_init(|| Regex::new(r"(?i)\bBearer\s+[A-Za-z0-9._~+/=-]{8,}").expect("valid regex"));
    let sk_keys =
        SK_KEYS.get_or_init(|| Regex::new(r"\bsk-[A-Za-z0-9_-]{8,}").expect("valid regex"));
    let github_tokens = GITHUB_TOKENS.get_or_init(|| {
        Regex::new(r"\b(?:gh[pousr]|github_pat)_[A-Za-z0-9_]{8,}").expect("valid regex")
    });

    let text = json_fields
        .replace_all(input, |caps: &regex::Captures| {
            format!("\"{}\":\"***\"", &caps[1])
        })
        .into_owned();
    let text = env_assignments
        .replace_all(&text, |caps: &regex::Captures| format!("{}=***", &caps[1]))
        .into_owned();
    let text = bearer.replace_all(&text, "Bearer ***").into_owned();
    let text = sk_keys.replace_all(&text, "sk-***").into_owned();
    github_tokens.replace_all(&text, "***").into_owned()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcmOutput {
    pub access: OcmAccess,
    pub success: bool,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Direct (shell-free) runner for allow-listed OCM commands.
#[derive(Debug, Clone)]
pub struct OcmBridge {
    program: PathBuf,
}

impl Default for OcmBridge {
    fn default() -> Self {
        Self::from_env()
    }
}

impl OcmBridge {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
        }
    }

    pub fn from_env() -> Self {
        let program = std::env::var_os("MDA_OCM_BIN")
            .or_else(|| std::env::var_os("OCM_BIN"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("ocm"));
        Self { program }
    }

    pub fn program(&self) -> &Path {
        &self.program
    }

    /// Build a command only if the policy permits it without approval.
    pub fn build_command(&self, args: &[String]) -> Result<Command, OcmError> {
        self.build_command_with_approval(args, false)
    }

    /// Build a command; mutating commands are only permitted when the caller
    /// has already obtained explicit user approval for these exact args.
    pub fn build_command_with_approval(
        &self,
        args: &[String],
        approved: bool,
    ) -> Result<Command, OcmError> {
        match classify_args(args) {
            OcmAccess::Allow => {}
            OcmAccess::RequiresApproval if approved => {}
            OcmAccess::RequiresApproval => {
                return Err(OcmError::ApprovalRequired(args.join(" ")));
            }
            OcmAccess::Denied(reason) => return Err(OcmError::Denied(reason)),
        }
        let mut command = Command::new(&self.program);
        command.args(args);
        Ok(command)
    }

    /// Run an allow-listed command and return redacted output.
    pub fn run(&self, args: &[String]) -> Result<OcmOutput, OcmError> {
        self.run_with_approval(args, false)
    }

    /// Run an allow-listed command with optional explicit approval for a
    /// mutating command. Denied commands stay denied even when `approved`.
    pub fn run_with_approval(
        &self,
        args: &[String],
        approved: bool,
    ) -> Result<OcmOutput, OcmError> {
        let access = classify_args(args);
        let mut command = self.build_command_with_approval(args, approved)?;
        let output = command
            .output()
            .map_err(|err| OcmError::Spawn(err.to_string()))?;
        Ok(OcmOutput {
            access,
            success: output.status.success(),
            exit_code: output.status.code(),
            stdout: redact_sensitive(&String::from_utf8_lossy(&output.stdout)),
            stderr: redact_sensitive(&String::from_utf8_lossy(&output.stderr)),
        })
    }
}

/// Supported OpenCode/OCM automation profiles exposed by the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OcmAutomationProfile {
    Orchestrate,
    Plan,
}

impl OcmAutomationProfile {
    /// Parse a profile name, trimming and ASCII-lowercasing the input.
    ///
    /// Unknown profiles fail closed with a message listing the allowed values.
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "orchestrate" => Ok(Self::Orchestrate),
            "plan" => Ok(Self::Plan),
            other => {
                let preview: String = other.chars().take(40).collect();
                Err(format!(
                    "unsupported OCM automation profile `{preview}`; allowed profiles: orchestrate, plan"
                ))
            }
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Orchestrate => "orchestrate",
            Self::Plan => "plan",
        }
    }

    pub fn slash_command(self) -> &'static str {
        match self {
            Self::Orchestrate => "/orchestrate",
            Self::Plan => "/plan",
        }
    }
}

/// Maximum accepted length (Unicode scalar values) of an automation task.
pub const MAX_OCM_AUTOMATION_TASK_CHARS: usize = 1000;

/// Characters that are unsafe to type into a terminal even though they are
/// not C0/C1 controls: Unicode line/paragraph separators, invisible format
/// characters (`Cf` category) and bidi overrides that could spoof or split
/// the rendered task text.
fn is_unsafe_task_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            // Line and paragraph separators.
            '\u{2028}' | '\u{2029}'
                // Unicode `Cf` (format) characters, explicit ranges.
                | '\u{00AD}'
                | '\u{0600}'..='\u{0605}'
                | '\u{061C}'
                | '\u{06DD}'
                | '\u{070F}'
                | '\u{0890}'..='\u{0891}'
                | '\u{08E2}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{206F}'
                | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{110BD}'
                | '\u{110CD}'
                | '\u{13430}'..='\u{1343F}'
                | '\u{13440}'..='\u{13455}'
                | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0001}'
                | '\u{E0020}'..='\u{E007F}'
        )
}

/// Build the text to type/submit in a terminal for an OCM automation profile.
///
/// This is plain text only: no shell quoting or concatenation is performed.
/// Control characters in the raw task (including `\r`, `\n`, `\t`, NUL) are
/// rejected because a newline would submit the slash command early. Invisible
/// format/bidi characters are rejected as well to prevent terminal text spoofing.
pub fn build_ocm_slash_command(profile: &str, task: Option<&str>) -> Result<String, String> {
    let profile = OcmAutomationProfile::parse(profile)?;
    let slash = profile.slash_command();
    let Some(task) = task else {
        return Ok(slash.to_string());
    };
    if task.chars().any(is_unsafe_task_char) {
        return Err(
            "task must not contain control characters or invisible format/bidi characters"
                .to_string(),
        );
    }
    let trimmed = task.trim();
    if trimmed.is_empty() {
        return Ok(slash.to_string());
    }
    let len = trimmed.chars().count();
    if len > MAX_OCM_AUTOMATION_TASK_CHARS {
        return Err(format!(
            "task is too long ({len} chars, max {MAX_OCM_AUTOMATION_TASK_CHARS})"
        ));
    }
    Ok(format!("{slash} {trimmed}"))
}

/// Maximum accepted length (Unicode scalar values) of a project directory path.
pub const MAX_PROJECT_DIR_CHARS: usize = 1024;

/// Validate a raw project directory path without touching the filesystem.
///
/// Trims surrounding whitespace, rejects empty input, control characters,
/// overlong input and relative paths. Returns the trimmed path string.
pub fn validate_project_dir_raw(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("project directory must not contain control characters".to_string());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("project directory must not be empty".to_string());
    }
    let len = trimmed.chars().count();
    if len > MAX_PROJECT_DIR_CHARS {
        return Err(format!(
            "project directory is too long ({len} chars, max {MAX_PROJECT_DIR_CHARS})"
        ));
    }
    if trimmed.starts_with("\\\\") || trimmed.starts_with("//") {
        return Err(
            "Use um caminho local absoluto de unidade, ex.: C:\\projetos\\app.".to_string(),
        );
    }
    if !Path::new(trimmed).is_absolute() {
        return Err("project directory must be an absolute path".to_string());
    }
    Ok(trimmed.to_string())
}

const INVALID_LOCAL_PROJECT_DIR: &str =
    "Use um caminho local absoluto de unidade, ex.: C:\\projetos\\app.";

/// Strip the Windows verbatim prefix (`\\?\`) from canonical drive-letter paths.
///
/// `\\?\C:\Users\app` (and forward-slash variants) becomes `C:\Users\app`.
/// UNC (`\\?\UNC\server\share`) and other device forms such as
/// `\\?\Volume{guid}\...` are rejected; non-verbatim paths pass through.
fn strip_verbatim_prefix(path: &Path) -> Result<PathBuf, String> {
    let Some(text) = path.to_str() else {
        return Err(INVALID_LOCAL_PROJECT_DIR.to_string());
    };
    let Some(rest) = text.strip_prefix(r"\\?\") else {
        return Ok(path.to_path_buf());
    };
    let bytes = rest.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
    {
        return Ok(PathBuf::from(rest.replace('/', "\\")));
    }
    Err(INVALID_LOCAL_PROJECT_DIR.to_string())
}

fn validate_resolved_project_path(path: &Path) -> Result<(), String> {
    let Some(text) = path.to_str() else {
        return Err(INVALID_LOCAL_PROJECT_DIR.to_string());
    };
    if text.chars().any(char::is_control)
        || text.starts_with("\\\\")
        || text.starts_with("//")
        || !path.is_absolute()
    {
        return Err(INVALID_LOCAL_PROJECT_DIR.to_string());
    }
    #[cfg(windows)]
    {
        let bytes = text.as_bytes();
        if bytes.len() < 3
            || !bytes[0].is_ascii_alphabetic()
            || bytes[1] != b':'
            || !matches!(bytes[2], b'\\' | b'/')
        {
            return Err(INVALID_LOCAL_PROJECT_DIR.to_string());
        }
    }
    Ok(())
}

/// Validate and resolve an existing project directory to a canonical path.
///
/// The directory does not need to be a git repository. Windows verbatim
/// prefixes are stripped so the returned path works with `cmd.exe` and other
/// child tooling.
pub fn resolve_project_dir(raw: &str) -> Result<PathBuf, String> {
    let trimmed = validate_project_dir_raw(raw)?;
    let path = Path::new(&trimmed);
    if !path.is_dir() {
        return Err("project directory does not exist or is not a directory".to_string());
    }
    let canonical = std::fs::canonicalize(path)
        .map_err(|err| format!("failed to resolve project directory: {err}"))?;
    let normalized = strip_verbatim_prefix(&canonical)?;
    validate_resolved_project_path(&normalized)?;
    Ok(normalized)
}

/// Server name used for the MultiDive MCP entry in OpenCode/OCM config.
pub const OCM_MCP_SERVER_NAME: &str = "multidive";

const OCM_MCP_REDACTED_AUTHORIZATION: &str = "Bearer ***";
const MIN_OCM_MCP_TOKEN_CHARS: usize = 16;
const MAX_OCM_MCP_TOKEN_CHARS: usize = 512;

/// Generated OpenCode/OCM MCP preset for the MultiDive server.
#[derive(Clone, PartialEq, Eq)]
pub struct OcmMcpPreset {
    pub server_name: &'static str,
    pub url: String,
    /// Pretty-printed JSON containing the real bearer token (copy to clipboard only).
    pub config_json: String,
    /// Same JSON with the Authorization header replaced by `Bearer ***`.
    pub redacted_config_json: String,
}

impl std::fmt::Debug for OcmMcpPreset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OcmMcpPreset")
            .field("server_name", &self.server_name)
            .field("url", &self.url)
            .field("config_json", &"<redacted>")
            .field("redacted_config_json", &self.redacted_config_json)
            .finish()
    }
}

/// Validate a loopback MCP endpoint URL.
///
/// Accepts only `http://127.0.0.1:<port>/mcp`, `http://localhost:<port>/mcp`
/// or `http://[::1]:<port>/mcp` with a lowercase scheme/host and a port in
/// `1..=65535`. Returns the trimmed canonical URL. Error messages never echo
/// the rejected input.
pub fn validate_mcp_loopback_url(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("MCP URL must not contain control characters".to_string());
    }
    let trimmed = raw.trim();
    if trimmed.chars().any(char::is_whitespace) {
        return Err("MCP URL must not contain whitespace".to_string());
    }
    let Some(rest) = trimmed.strip_prefix("http://") else {
        return Err(
            "MCP URL must use http:// on a loopback host (127.0.0.1, localhost or [::1])"
                .to_string(),
        );
    };
    let Some((authority, path)) = rest.split_once('/') else {
        return Err("MCP URL must end with the path /mcp".to_string());
    };
    if path != "mcp" {
        return Err("MCP URL must use exactly the path /mcp".to_string());
    }
    if authority.contains('@') {
        return Err("MCP URL must not contain userinfo".to_string());
    }
    if authority.contains('?') || authority.contains('#') || path.contains(['?', '#']) {
        return Err("MCP URL must not contain a query or fragment".to_string());
    }

    let (host, port_raw) = if let Some(ipv6_rest) = authority.strip_prefix("[::1]") {
        let Some(port_raw) = ipv6_rest.strip_prefix(':') else {
            return Err("MCP URL must include a loopback port".to_string());
        };
        ("[::1]", port_raw)
    } else if let Some((host, port_raw)) = authority.rsplit_once(':') {
        if host != "localhost" && host != "127.0.0.1" {
            return Err(
                "MCP URL host must be loopback (127.0.0.1, localhost or [::1])".to_string(),
            );
        }
        (host, port_raw)
    } else {
        return Err("MCP URL must include a loopback port".to_string());
    };

    if port_raw.is_empty() || !port_raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err("MCP URL port must be a number in 1..=65535".to_string());
    }
    let port: u16 = port_raw
        .parse()
        .map_err(|_| "MCP URL port must be a number in 1..=65535".to_string())?;
    if port == 0 {
        return Err("MCP URL port must be a number in 1..=65535".to_string());
    }

    Ok(format!("http://{host}:{port}/mcp"))
}

fn is_mcp_token_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'~' | b'+' | b'/' | b'-' | b'=')
}

/// Validate a bearer token intended for the MCP `Authorization` header.
///
/// Length must be 16..=512 ASCII bytes from the header-safe set
/// `[A-Za-z0-9._~+/=-]`. Leading/trailing whitespace is rejected rather than
/// trimmed. Error messages never echo the token.
pub fn validate_mcp_token(raw: &str) -> Result<String, String> {
    let len = raw.len();
    if !(MIN_OCM_MCP_TOKEN_CHARS..=MAX_OCM_MCP_TOKEN_CHARS).contains(&len) {
        return Err(format!(
            "MCP token length must be between {MIN_OCM_MCP_TOKEN_CHARS} and {MAX_OCM_MCP_TOKEN_CHARS} bytes"
        ));
    }
    if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("MCP token must not contain whitespace or control characters".to_string());
    }
    if !raw.bytes().all(is_mcp_token_char) {
        return Err(
            "MCP token may only contain ASCII letters, digits and . _ ~ + / - =".to_string(),
        );
    }
    Ok(raw.to_string())
}

fn build_mcp_config_json(url: &str, authorization: &str) -> Result<String, String> {
    let mut headers = serde_json::Map::new();
    headers.insert(
        "Authorization".to_string(),
        serde_json::Value::String(authorization.to_string()),
    );
    let mut server = serde_json::Map::new();
    server.insert(
        "type".to_string(),
        serde_json::Value::String("remote".to_string()),
    );
    server.insert(
        "url".to_string(),
        serde_json::Value::String(url.to_string()),
    );
    server.insert("headers".to_string(), serde_json::Value::Object(headers));
    server.insert("enabled".to_string(), serde_json::Value::Bool(true));
    let mut mcp = serde_json::Map::new();
    mcp.insert(
        OCM_MCP_SERVER_NAME.to_string(),
        serde_json::Value::Object(server),
    );
    let mut root = serde_json::Map::new();
    root.insert("mcp".to_string(), serde_json::Value::Object(mcp));
    serde_json::to_string_pretty(&serde_json::Value::Object(root))
        .map_err(|err| format!("failed to serialize MCP preset JSON: {err}"))
}

/// Build the OpenCode/OCM MCP preset for the MultiDive server.
pub fn build_ocm_mcp_preset(url: &str, token: &str) -> Result<OcmMcpPreset, String> {
    let url = validate_mcp_loopback_url(url)?;
    let token = validate_mcp_token(token)?;
    let config_json = build_mcp_config_json(&url, &format!("Bearer {token}"))?;
    let redacted_config_json = build_mcp_config_json(&url, OCM_MCP_REDACTED_AUTHORIZATION)?;
    Ok(OcmMcpPreset {
        server_name: OCM_MCP_SERVER_NAME,
        url,
        config_json,
        redacted_config_json,
    })
}

/// Redact the MultiDive MCP `Authorization` header inside a preset JSON string.
///
/// Returns an error when the JSON is invalid or does not contain the expected
/// `mcp.multidive.headers.Authorization` string.
pub fn redact_ocm_mcp_config_json(config_json: &str) -> Result<String, String> {
    let mut value: serde_json::Value = serde_json::from_str(config_json)
        .map_err(|err| format!("invalid OCM MCP preset JSON: {err}"))?;
    let root = value
        .as_object_mut()
        .ok_or("OCM MCP preset JSON must be an object")?;
    let mcp = root
        .get_mut("mcp")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or("OCM MCP preset JSON is missing the `mcp` object")?;
    let server = mcp
        .get_mut(OCM_MCP_SERVER_NAME)
        .and_then(serde_json::Value::as_object_mut)
        .ok_or("OCM MCP preset JSON is missing the `mcp.multidive` object")?;
    let headers = server
        .get_mut("headers")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or("OCM MCP preset JSON is missing the `mcp.multidive.headers` object")?;
    let authorization = headers
        .get_mut("Authorization")
        .ok_or("OCM MCP preset JSON is missing `mcp.multidive.headers.Authorization`")?;
    if !authorization.is_string() {
        return Err("OCM MCP preset `Authorization` header must be a string".to_string());
    }
    *authorization = serde_json::Value::String(OCM_MCP_REDACTED_AUTHORIZATION.to_string());
    serde_json::to_string_pretty(&value)
        .map_err(|err| format!("failed to serialize redacted MCP preset JSON: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn mixed_commands_fail_closed_for_unknown_subcommands_and_flags() {
        assert_eq!(
            classify_args(&args(&["skills", "list", "--json"])),
            OcmAccess::Allow
        );
        assert_eq!(classify_args(&args(&["rules"])), OcmAccess::Allow);
        for items in [
            vec!["skills", "import", "x"],
            vec!["skills", "list", "import"],
            vec!["skills", "list", "extra-positional"],
            vec!["rules", "list", "--enable"],
            vec!["rules", "add", "x"],
            vec!["mcp", "apply", "preset"],
            vec!["worktree", "switch", "other"],
            vec!["skills", "profile", "full"],
            vec!["rules", "list", "remove"],
        ] {
            assert_eq!(
                classify_args(&args(&items)),
                OcmAccess::RequiresApproval,
                "expected approval for {items:?}"
            );
        }
    }

    #[test]
    fn allows_read_only_commands() {
        for command in ["version", "doctor", "list", "models", "memory", "sessions"] {
            assert_eq!(classify_args(&args(&[command])), OcmAccess::Allow);
        }
        assert_eq!(classify_args(&args(&["list", "--json"])), OcmAccess::Allow);
        assert_eq!(
            classify_args(&args(&["sessions", "--json", "--verbose"])),
            OcmAccess::Allow
        );
        for items in [
            vec!["memory", "foo"],
            vec!["sessions", "list"],
            vec!["list", "extra"],
            vec!["models", "--enable"],
        ] {
            assert_eq!(
                classify_args(&args(&items)),
                OcmAccess::RequiresApproval,
                "expected approval for {items:?}"
            );
        }
        assert_eq!(
            classify_args(&args(&["secrets", "list", "--json"])),
            OcmAccess::Allow
        );
    }

    #[test]
    fn requires_approval_for_mutations_and_secret_exec() {
        assert_eq!(
            classify_args(&args(&["skills", "enable", "tdd-workflow"])),
            OcmAccess::RequiresApproval
        );
        assert_eq!(
            classify_args(&args(&["rules", "add", "common"])),
            OcmAccess::RequiresApproval
        );
        assert_eq!(
            classify_args(&args(&["worktree", "create", "feat-x"])),
            OcmAccess::RequiresApproval
        );
        assert_eq!(
            classify_args(&args(&["secrets", "exec", "deepseek", "--", "tool"])),
            OcmAccess::RequiresApproval
        );
    }

    #[test]
    fn trims_normalizes_and_strictly_filters_secret_flags() {
        assert_eq!(
            classify_args(&args(&[" Secrets ", " LIST ", " --JSON "])),
            OcmAccess::Allow
        );
        assert_eq!(
            classify_args(&args(&["secrets", "show", "--json"])),
            OcmAccess::Allow
        );
        assert_eq!(
            classify_args(&args(&["secrets", "list", "--json"])),
            OcmAccess::Allow
        );
        for items in [
            vec!["secrets", "show", "anything"],
            vec!["secrets", "list", "extra"],
            vec!["secrets", "list", "--unknown"],
        ] {
            assert_eq!(
                classify_args(&args(&items)),
                OcmAccess::RequiresApproval,
                "expected approval for {items:?}"
            );
        }
        for items in [
            vec!["secrets", "list", "--reveal=true"],
            vec!["secrets", "list", "--reveal=0"],
            vec!["secrets", "list", "--reveal=x"],
            vec![" secrets ", " reveal ", "deepseek"],
            vec!["secrets", "add", "--value=abc"],
        ] {
            let access = classify_args(&args(&items));
            assert!(
                matches!(access, OcmAccess::Denied(_)),
                "expected denied for {items:?}, got {access:?}"
            );
        }
    }

    #[test]
    fn denies_reveal_unknown_and_empty_commands() {
        for items in [
            vec!["secrets", "reveal", "deepseek"],
            vec!["secrets", "add", "--value=abc"],
            vec!["rm", "-rf", "/"],
            vec!["something-unknown"],
            vec!["--help"],
            vec![],
        ] {
            let access = classify_args(&args(&items));
            assert!(
                matches!(access, OcmAccess::Denied(_)),
                "expected denied for {items:?}, got {access:?}"
            );
        }
    }

    #[test]
    fn redacts_keys_tokens_and_json_fields() {
        let raw = "DEEPSEEK_API_KEY=sk-abcdef1234567890\nAuthorization: Bearer eyJhbGciOiJIUzI1NiJ9.payload\n{\"api_key\":\"literal-value\",\"name\":\"ok\"}\ngho_abcdefgh12345678";
        let redacted = redact_sensitive(raw);
        assert!(!redacted.contains("sk-abcdef1234567890"));
        assert!(!redacted.contains("eyJhbGciOiJIUzI1NiJ9"));
        assert!(!redacted.contains("literal-value"));
        assert!(!redacted.contains("gho_abcdefgh12345678"));
        assert!(redacted.contains("DEEPSEEK_API_KEY=***"));
        assert!(redacted.contains("\"name\":\"ok\""));
    }

    #[test]
    fn build_command_rejects_approval_and_denied() {
        let bridge = OcmBridge::new("ocm");
        assert!(matches!(
            bridge.build_command(&args(&["rules", "add", "common"])),
            Err(OcmError::ApprovalRequired(_))
        ));
        assert!(matches!(
            bridge.build_command(&args(&["secrets", "reveal", "x"])),
            Err(OcmError::Denied(_))
        ));
        assert!(bridge.build_command(&args(&["version"])).is_ok());
    }

    #[test]
    fn approval_unlocks_mutations_but_never_denied_commands() {
        let bridge = OcmBridge::new("ocm");
        assert!(bridge
            .build_command_with_approval(&args(&["rules", "add", "common"]), true)
            .is_ok());
        assert!(bridge
            .build_command_with_approval(&args(&["secrets", "exec", "id", "--", "tool"]), true)
            .is_ok());
        assert!(matches!(
            bridge.build_command_with_approval(&args(&["secrets", "reveal", "id"]), true),
            Err(OcmError::Denied(_))
        ));
        assert!(matches!(
            bridge.build_command_with_approval(&args(&["secrets", "add", "--value", "x"]), true),
            Err(OcmError::Denied(_))
        ));
        assert!(matches!(
            bridge.build_command_with_approval(&args(&["rules", "add", "common"]), false),
            Err(OcmError::ApprovalRequired(_))
        ));
    }

    #[test]
    fn parses_automation_profiles_and_rejects_unknown() {
        assert_eq!(
            OcmAutomationProfile::parse("orchestrate"),
            Ok(OcmAutomationProfile::Orchestrate)
        );
        assert_eq!(
            OcmAutomationProfile::parse(" Plan "),
            Ok(OcmAutomationProfile::Plan)
        );
        assert_eq!(
            OcmAutomationProfile::parse("ORCHESTRATE"),
            Ok(OcmAutomationProfile::Orchestrate)
        );
        assert_eq!(OcmAutomationProfile::Plan.as_str(), "plan");
        assert_eq!(OcmAutomationProfile::Orchestrate.as_str(), "orchestrate");
        assert_eq!(
            OcmAutomationProfile::Orchestrate.slash_command(),
            "/orchestrate"
        );
        assert_eq!(OcmAutomationProfile::Plan.slash_command(), "/plan");

        for bad in ["", "  ", "tdd", "orchestrate plan", "/plan"] {
            let err = OcmAutomationProfile::parse(bad).expect_err("unknown profile must fail");
            assert!(err.contains("orchestrate") && err.contains("plan"), "{err}");
        }
    }

    #[test]
    fn builds_slash_commands_without_rewriting_task_text() {
        assert_eq!(
            build_ocm_slash_command("orchestrate", Some("  fix the build  ")),
            Ok("/orchestrate fix the build".to_string())
        );
        assert_eq!(
            build_ocm_slash_command("plan", None),
            Ok("/plan".to_string())
        );
        assert_eq!(
            build_ocm_slash_command("plan", Some("   ")),
            Ok("/plan".to_string())
        );
        // User text is preserved as-is (no shell quoting), including internal punctuation.
        assert_eq!(
            build_ocm_slash_command(" PLAN ", Some("add \"quoted\" $(echo x) && y")),
            Ok("/plan add \"quoted\" $(echo x) && y".to_string())
        );
        assert!(build_ocm_slash_command("unknown", Some("task")).is_err());
    }

    #[test]
    fn rejects_control_and_overlong_tasks() {
        for task in [
            "line1\nline2",
            "line1\rline2",
            "line1\tline2",
            "task\u{0}with nul",
            "\nleading newline",
        ] {
            let err = build_ocm_slash_command("plan", Some(task))
                .expect_err("control char task must fail");
            assert!(err.contains("control"), "{err}");
        }
        let max_task = "a".repeat(MAX_OCM_AUTOMATION_TASK_CHARS);
        assert_eq!(
            build_ocm_slash_command("plan", Some(&max_task)),
            Ok(format!("/plan {max_task}"))
        );
        let overlong = "a".repeat(MAX_OCM_AUTOMATION_TASK_CHARS + 1);
        let err =
            build_ocm_slash_command("plan", Some(&overlong)).expect_err("overlong task must fail");
        assert!(err.contains("too long"), "{err}");
    }

    #[test]
    fn rejects_bidi_and_invisible_format_task_characters() {
        for task in [
            "spoof\u{202E}txt.exe",
            "zero\u{200B}width",
            "lrm\u{200E}mark",
            "between\u{2060}joiner",
            "bom\u{FEFF}prefix",
            "soft\u{00AD}hyphen",
            "line\u{2028}separator",
            "paragraph\u{2029}separator",
            "arabic\u{061C}letter mark",
            "mongolian\u{180E}vowel separator",
            "hieroglyph\u{13440}control",
            "hieroglyph\u{13455}control",
            "interlinear\u{FFF9}anchor",
            "shorthand\u{1BCA0}format",
            "musical\u{1D173}symbol",
            "tag\u{E0001}char",
            "tag\u{E0020}space",
            "kaithi\u{110BD}number",
            "kaithi\u{110CD}number",
        ] {
            let err = build_ocm_slash_command("plan", Some(task))
                .expect_err("format/bidi task char must fail");
            assert!(err.contains("control"), "{err}");
        }
        // Normal accented/typographic text stays accepted as-is.
        assert_eq!(
            build_ocm_slash_command("plan", Some("Ação correta — revisar código")),
            Ok("/plan Ação correta — revisar código".to_string())
        );
    }

    #[test]
    fn validates_project_dir_raw() {
        let base = std::env::temp_dir().to_string_lossy().to_string();
        assert!(validate_project_dir_raw(&format!("  {base}  ")).is_ok());
        let trimmed = validate_project_dir_raw(&format!("  {base}  ")).unwrap();
        assert_eq!(trimmed, base);

        for bad in ["", "   ", "relative/dir", "./relative", "dir"] {
            assert!(
                validate_project_dir_raw(bad).is_err(),
                "expected relative/empty path to fail: {bad:?}"
            );
        }

        let sep = std::path::MAIN_SEPARATOR;
        let with_control = format!("{base}{sep}bad\nname");
        assert!(validate_project_dir_raw(&with_control).is_err());
        let overlong = format!("{base}{sep}{}", "a".repeat(MAX_PROJECT_DIR_CHARS));
        assert!(validate_project_dir_raw(&overlong).is_err());

        // UNC and device-style paths are rejected on every OS.
        for unc in [r"\\server\share", r"//server/share", r"\\?\C:\x"] {
            let err = validate_project_dir_raw(unc)
                .expect_err(&format!("expected UNC/device path to fail: {unc}"));
            assert!(err.contains("caminho local"), "{err}");
        }
        #[cfg(windows)]
        assert_eq!(
            validate_project_dir_raw(r"C:\projetos\app"),
            Ok(r"C:\projetos\app".to_string())
        );
    }

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "mda-ocm-test-{label}-{}-{nanos}",
            std::process::id()
        ))
    }

    #[test]
    fn strips_verbatim_prefix_and_rejects_device_paths() {
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\C:\Users\app")),
            Ok(PathBuf::from(r"C:\Users\app"))
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\C:/Users/app")),
            Ok(PathBuf::from(r"C:\Users\app"))
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"C:\Users\app")),
            Ok(PathBuf::from(r"C:\Users\app"))
        );
        for bad in [
            r"\\?\UNC\server\share",
            r"\\?\UNC\server\share\dir",
            r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\dir",
            r"\\?\GLOBALROOT\Device\HarddiskVolume1",
        ] {
            let err = strip_verbatim_prefix(Path::new(bad))
                .expect_err(&format!("expected device path to fail: {bad}"));
            assert!(err.contains("caminho local"), "{err}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn resolved_project_dir_has_no_verbatim_prefix() {
        let dir = unique_temp_dir("strip-verbatim");
        std::fs::create_dir_all(&dir).expect("create unique temp dir");
        let resolved = resolve_project_dir(&dir.to_string_lossy()).expect("temp dir resolves");
        let _ = std::fs::remove_dir_all(&dir);
        let text = resolved.to_string_lossy().to_string();
        assert!(!text.starts_with(r"\\?\"), "verbatim prefix leaked: {text}");
        let bytes = text.as_bytes();
        assert!(
            bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && matches!(bytes[2], b'\\' | b'/'),
            "expected drive-letter path, got {text}"
        );
    }

    #[test]
    fn resolves_existing_project_dir_and_rejects_missing() {
        let dir = unique_temp_dir("project");
        std::fs::create_dir_all(&dir).expect("create unique temp dir");
        let raw = dir.to_string_lossy().to_string();
        let resolved = resolve_project_dir(&raw);
        let resolved_is_dir = resolved.as_ref().map(|p| p.is_dir()).unwrap_or(false);
        let _ = std::fs::remove_dir_all(&dir);
        resolved.expect("existing directory must resolve");
        assert!(resolved_is_dir);
        assert!(!dir.exists(), "temp dir must be cleaned up");

        let missing = unique_temp_dir("missing");
        assert!(
            resolve_project_dir(&missing.to_string_lossy()).is_err(),
            "missing directory must fail"
        );
        // File instead of directory is also rejected.
        let file_path = unique_temp_dir("file");
        std::fs::write(&file_path, b"x").expect("create temp file");
        let file_result = resolve_project_dir(&file_path.to_string_lossy());
        let _ = std::fs::remove_file(&file_path);
        assert!(
            file_result.is_err(),
            "file path must not resolve as directory"
        );
    }

    #[test]
    fn validates_loopback_mcp_urls() {
        for (input, expected) in [
            ("http://127.0.0.1:8765/mcp", "http://127.0.0.1:8765/mcp"),
            (" http://localhost:8080/mcp ", "http://localhost:8080/mcp"),
            ("http://[::1]:443/mcp", "http://[::1]:443/mcp"),
            ("http://127.0.0.1:080/mcp", "http://127.0.0.1:80/mcp"),
        ] {
            assert_eq!(
                validate_mcp_loopback_url(input),
                Ok(expected.to_string()),
                "input {input:?}"
            );
        }

        for bad in [
            "https://127.0.0.1:8765/mcp",
            "http://example.com:8765/mcp",
            "http://127.0.0.1.evil:8765/mcp",
            "http://localhost.evil:8765/mcp",
            "http://0.0.0.0:8765/mcp",
            "http://127.0.0.1/mcp",
            "http://127.0.0.1:0/mcp",
            "http://127.0.0.1:65536/mcp",
            "http://127.0.0.1:abc/mcp",
            "http://127.0.0.1:+80/mcp",
            "http://LOCALHOST:8765/mcp",
            "http://user:pass@127.0.0.1:8765/mcp",
            "http://127.0.0.1:8765/mcp?token=supersecretvalue",
            "http://127.0.0.1:8765/mcp#frag",
            "http://127.0.0.1:8765/mcp/",
            "http://127.0.0.1:8765/mcp/extra",
            "http://127.0.0.1:8765/../mcp",
            "http://127.0.0.1:8765/other",
            "http://127.0.0.1:8765",
            "http://127.0.0.1:8765/ mcp",
            "http://127.0.0.1 :8765/mcp",
            "http://local host:8765/mcp",
            "http://127.0.0.1:8765/mcp\n",
            "http://127.0.0.1\t:8765/mcp",
            "http://[::2]:8765/mcp",
        ] {
            let err = validate_mcp_loopback_url(bad)
                .expect_err(&format!("expected URL to be rejected: {bad:?}"));
            assert!(
                !err.contains("supersecretvalue"),
                "error must not leak URL content: {err}"
            );
        }
    }

    #[test]
    fn validates_mcp_tokens() {
        let valid = "tok_abcdef1234567890-_.~+/=";
        assert_eq!(validate_mcp_token(valid), Ok(valid.to_string()));
        assert_eq!(validate_mcp_token(&"a".repeat(16)), Ok("a".repeat(16)));
        assert_eq!(validate_mcp_token(&"a".repeat(512)), Ok("a".repeat(512)));

        for bad in [
            "".to_string(),
            "short".to_string(),
            "a".repeat(15),
            "a".repeat(513),
            format!(" {valid}"),
            format!("{valid} "),
            "abcdefghijklmnop qrstuvwxyz".to_string(),
            "abcdefghijklmnop\"qrstuvwx".to_string(),
            "abcdefghijklmnop'qrstuvwx".to_string(),
            "abcdefghijklmnop\nqrstuvwx".to_string(),
            "abcdefghijklmnop\tqrstuvwx".to_string(),
            "abcdefghijklmnop\u{0}qrstuvwx".to_string(),
            "abcdefghijklmnop:qrstuvwx".to_string(),
            "abcdefghijklmnopéqrstuvwx".to_string(),
        ] {
            let err = validate_mcp_token(&bad)
                .expect_err(&format!("expected token to be rejected: {bad:?}"));
            assert!(
                !err.contains("qrstuvwx") && !err.contains("abcdefgh"),
                "error must not echo token: {err}"
            );
        }
    }

    #[test]
    fn builds_and_redacts_mcp_preset_json() {
        let url = "http://127.0.0.1:8765/mcp";
        let token = "tok_abcdef1234567890_XYZ";
        let preset = build_ocm_mcp_preset(&format!(" {url} "), token).expect("valid preset");
        assert_eq!(preset.server_name, OCM_MCP_SERVER_NAME);
        assert_eq!(preset.url, url);

        let parsed: serde_json::Value =
            serde_json::from_str(&preset.config_json).expect("config_json parses");
        let server = &parsed["mcp"][OCM_MCP_SERVER_NAME];
        assert_eq!(server["type"], "remote");
        assert_eq!(server["url"], url);
        assert_eq!(server["enabled"], true);
        assert_eq!(
            server["headers"]["Authorization"],
            format!("Bearer {token}")
        );
        assert!(preset.config_json.contains(&format!("Bearer {token}")));

        let redacted: serde_json::Value =
            serde_json::from_str(&preset.redacted_config_json).expect("redacted JSON parses");
        assert_eq!(redacted["mcp"][OCM_MCP_SERVER_NAME]["type"], "remote");
        assert_eq!(redacted["mcp"][OCM_MCP_SERVER_NAME]["url"], url);
        assert_eq!(redacted["mcp"][OCM_MCP_SERVER_NAME]["enabled"], true);
        assert_eq!(
            redacted["mcp"][OCM_MCP_SERVER_NAME]["headers"]["Authorization"],
            "Bearer ***"
        );
        assert!(!preset.redacted_config_json.contains(token));

        // Structural redaction helper reproduces the redacted preset and is idempotent.
        let helper_redacted =
            redact_ocm_mcp_config_json(&preset.config_json).expect("redacts valid config");
        assert_eq!(helper_redacted, preset.redacted_config_json);
        assert_eq!(
            redact_ocm_mcp_config_json(&helper_redacted).expect("redaction is idempotent"),
            preset.redacted_config_json
        );
        assert!(!helper_redacted.contains(token));
    }

    #[test]
    fn mcp_preset_debug_never_prints_token() {
        let url = "http://127.0.0.1:8765/mcp";
        let token = "tok_abcdef1234567890_XYZ";
        let preset = build_ocm_mcp_preset(url, token).expect("valid preset");

        let debug = format!("{preset:?}");
        assert!(!debug.contains(token), "debug leaked token: {debug}");
        assert!(
            !debug.contains("Bearer tok_"),
            "debug leaked header: {debug}"
        );
        assert!(debug.contains("<redacted>"), "{debug}");
        assert!(debug.contains("OcmMcpPreset"), "{debug}");
        assert!(debug.contains(url), "{debug}");
        assert!(debug.contains("Bearer ***"), "{debug}");
        // Clone/PartialEq still work after replacing the derived Debug.
        assert_eq!(preset.clone(), preset);
    }

    #[test]
    fn mcp_preset_and_redaction_errors() {
        assert!(
            build_ocm_mcp_preset("http://example.com:8765/mcp", "tok_abcdef1234567890").is_err()
        );
        assert!(build_ocm_mcp_preset("http://127.0.0.1:8765/mcp", "short").is_err());

        assert!(redact_ocm_mcp_config_json("not json").is_err());
        assert!(redact_ocm_mcp_config_json("[]").is_err());
        assert!(redact_ocm_mcp_config_json("{}").is_err());
        assert!(redact_ocm_mcp_config_json(r#"{"mcp":{"other":{}}}"#).is_err());
        assert!(redact_ocm_mcp_config_json(r#"{"mcp":{"multidive":{"headers":{}}}}"#).is_err());
        assert!(redact_ocm_mcp_config_json(
            r#"{"mcp":{"multidive":{"headers":{"Authorization":123}}}}"#
        )
        .is_err());
    }
}
