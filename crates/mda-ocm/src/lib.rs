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

const MUTATING_SUBCOMMANDS: &[&str] = &[
    "add",
    "remove",
    "enable",
    "disable",
    "create",
    "delete",
    "update",
    "reset",
    "install",
    "uninstall",
    "set",
    "clear",
    "prune",
    "sync",
];

/// Classify `ocm <args...>` before execution.
pub fn classify_args(args: &[String]) -> OcmAccess {
    let Some(first) = args.first() else {
        return OcmAccess::Denied("empty command".to_string());
    };
    let command = first.trim();
    if command.is_empty() || command.starts_with('-') {
        return OcmAccess::Denied("missing subcommand".to_string());
    }
    let lowered: Vec<String> = args.iter().map(|a| a.to_ascii_lowercase()).collect();

    if lowered
        .iter()
        .any(|arg| arg == "reveal" || arg == "--reveal" || arg.starts_with("--value"))
    {
        return OcmAccess::Denied(
            "secret reveal/value flags are not exposed to the app".to_string(),
        );
    }

    if command == "secrets" {
        let Some(sub) = args.get(1).map(|s| s.to_ascii_lowercase()) else {
            return OcmAccess::Denied("secrets requires a subcommand".to_string());
        };
        return match sub.as_str() {
            "list" | "show" => OcmAccess::Allow,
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
        let trailing_safe = rest[1..].iter().all(|arg| {
            if arg.starts_with('-') {
                SAFE_READ_FLAGS.contains(&arg.as_str())
            } else {
                !MUTATING_SUBCOMMANDS.contains(&arg.as_str())
            }
        });
        if first_safe && trailing_safe {
            return OcmAccess::Allow;
        }
        return OcmAccess::RequiresApproval;
    }

    if READ_ONLY_COMMANDS.contains(&command) {
        return OcmAccess::Allow;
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
            vec!["rules", "list", "--enable"],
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
}
