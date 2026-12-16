//! Fail-closed safety policy for desktop actions.
//!
//! The model can never approve its own actions. Rules classify actions as
//! safe, sensitive, destructive or blocked; anything that is not explicitly
//! safe is either held for explicit human confirmation or rejected.

use mda_core::{Action, ActionKind};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    Safe,
    Sensitive,
    Destructive,
    Blocked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum Verdict {
    Allow,
    Confirm { reason: String },
    Block { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evaluation {
    pub action: Action,
    pub risk: RiskLevel,
    pub verdict: Verdict,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchDecision {
    /// Actions that may execute immediately.
    pub allowed: Vec<Evaluation>,
    /// Actions waiting for human confirmation (never auto-executed).
    pub held: Vec<Evaluation>,
    /// Actions rejected outright.
    pub blocked: Vec<Evaluation>,
}

impl BatchDecision {
    pub fn requires_human(&self) -> bool {
        !self.held.is_empty()
    }

    pub fn is_empty(&self) -> bool {
        self.allowed.is_empty() && self.held.is_empty() && self.blocked.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyConfig {
    /// Even safe actions are held when true (Preview / Guide modes).
    pub preview_only: bool,
    /// Extra comma-separated substrings that must always be confirmed.
    pub sensitive_terms: Vec<String>,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        Self {
            preview_only: true,
            sensitive_terms: Vec::new(),
        }
    }
}

/// Destructive command fragments: blocked unless the user explicitly creates
/// a scoped exception in their own policy (never auto-approved by the model).
const BLOCKED_COMMANDS: &[&str] = &[
    "rm -rf /",
    "rm -rf ~",
    "rm -rf *",
    "del /f /s /q c:\\",
    "del /s /q c:\\",
    "rd /s /q c:\\",
    "rmdir /s /q c:\\",
    "format c:",
    "diskpart",
    "mkfs",
    "dd if=",
    "cipher /w",
    "bcdedit",
    "vssadmin delete",
    "shutdown /s",
    "shutdown -h",
    "shutdown -s",
    "restart-computer",
    "stop-computer",
    ":(){ :|:& };:",
    "reg delete hklm",
    "remove-item -recurse -force c:\\",
];

const CONFIRM_COMMANDS: &[&str] = &[
    "rm -rf",
    "rm -r",
    "del ",
    "erase ",
    "rmdir ",
    "remove-item",
    "format ",
    "uninstall",
    "shutdown",
    "restart",
    "stop-service",
    "sc delete",
    "net user",
    "net localgroup",
    "takeown",
    "icacls",
    "reg add",
    "reg delete",
    "regedit",
    "taskkill",
    "git push --force",
    "git reset --hard",
    "git clean -fd",
    "git clean -fdx",
    "npm publish",
    "cargo publish",
    "pip install",
    "winget uninstall",
    "chmod 777",
    "sudo ",
    "powershell -enc",
    "powershell -encodedcommand",
    "curl | sh",
    "iwr | iex",
    "invoke-webrequest | iex",
];

/// OS-level shortcuts that need explicit review because they can close apps,
/// open privileged dialogs or hand control to another process.
const SENSITIVE_HOTKEYS: &[&str] = &[
    "alt+f4",
    "ctrl+alt+del",
    "ctrl+shift+esc",
    "win+r",
    "win+x",
    "win+l",
];

pub struct SafetyGate {
    config: PolicyConfig,
}

impl SafetyGate {
    pub fn new(config: PolicyConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &PolicyConfig {
        &self.config
    }

    /// Toggle Preview/dry-run without discarding other policy fields such as
    /// the user's custom sensitive terms.
    pub fn set_preview_only(&mut self, preview_only: bool) {
        self.config.preview_only = preview_only;
    }

    pub fn evaluate(&self, action: &Action) -> Evaluation {
        let risk = classify(action, &self.config);
        let verdict = self.verdict_for(action, risk);
        Evaluation {
            action: action.clone(),
            risk,
            verdict,
        }
    }

    fn verdict_for(&self, action: &Action, risk: RiskLevel) -> Verdict {
        match risk {
            RiskLevel::Blocked => Verdict::Block {
                reason: "blocked by destructive-command policy".to_string(),
            },
            RiskLevel::Destructive => Verdict::Confirm {
                reason: "destructive action requires explicit confirmation".to_string(),
            },
            RiskLevel::Sensitive => Verdict::Confirm {
                reason: "sensitive action requires explicit confirmation".to_string(),
            },
            RiskLevel::Safe => {
                if self.config.preview_only && action.kind.mutates_desktop() {
                    Verdict::Confirm {
                        reason: "preview mode: action requires approval before execution"
                            .to_string(),
                    }
                } else {
                    Verdict::Allow
                }
            }
        }
    }

    /// Evaluate a planner batch is not allowed to auto-approve; use
    /// `approve` for held items individually after human input.
    pub fn evaluate_batch(&self, actions: &[Action]) -> BatchDecision {
        let mut decision = BatchDecision {
            allowed: Vec::new(),
            held: Vec::new(),
            blocked: Vec::new(),
        };
        for action in actions {
            let evaluation = self.evaluate(action);
            match evaluation.verdict {
                Verdict::Allow => decision.allowed.push(evaluation),
                Verdict::Confirm { .. } => decision.held.push(evaluation),
                Verdict::Block { .. } => decision.blocked.push(evaluation),
            }
        }
        decision
    }
}

fn classify(action: &Action, config: &PolicyConfig) -> RiskLevel {
    match action.kind {
        ActionKind::Done | ActionKind::Ask | ActionKind::Wait | ActionKind::Move => RiskLevel::Safe,
        ActionKind::Click
        | ActionKind::DoubleClick
        | ActionKind::RightClick
        | ActionKind::Scroll => RiskLevel::Safe,
        ActionKind::Type => classify_text(action.text.as_deref().unwrap_or_default(), config),
        ActionKind::Key | ActionKind::Hotkey => {
            let key = action
                .key
                .as_deref()
                .unwrap_or_default()
                .to_ascii_lowercase()
                .replace(' ', "");
            if SENSITIVE_HOTKEYS.contains(&key.as_str()) || key == "delete" || key == "shift+delete"
            {
                RiskLevel::Sensitive
            } else {
                RiskLevel::Safe
            }
        }
    }
}

/// Classify typed text. A command typed into a terminal or Run dialog is
/// still an action from the user's point of view, so destructive fragments
/// are blocked or confirmed before the keys leave the process.
pub fn classify_text(text: &str, config: &PolicyConfig) -> RiskLevel {
    let normalized = text.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return RiskLevel::Safe;
    }
    if BLOCKED_COMMANDS
        .iter()
        .any(|pattern| normalized.contains(pattern))
    {
        return RiskLevel::Blocked;
    }
    if CONFIRM_COMMANDS
        .iter()
        .any(|pattern| normalized.contains(pattern))
    {
        return RiskLevel::Destructive;
    }
    if normalized.contains("password")
        || normalized.contains("senha")
        || normalized.contains("api_key")
        || normalized.contains("api key")
        || normalized.contains("secret")
        || normalized.contains("token")
        || normalized.contains("cpf")
        || normalized.contains("credit card")
        || normalized.contains("cartão")
    {
        return RiskLevel::Sensitive;
    }
    if config
        .sensitive_terms
        .iter()
        .any(|term| !term.is_empty() && normalized.contains(&term.to_lowercase()))
    {
        return RiskLevel::Sensitive;
    }
    RiskLevel::Safe
}

#[cfg(test)]
mod tests {
    use super::*;
    use mda_core::NormalizedPoint;

    fn click() -> Action {
        Action::click(NormalizedPoint::new(100, 100).unwrap())
    }

    #[test]
    fn preview_mode_holds_mutating_actions() {
        let gate = SafetyGate::new(PolicyConfig::default());
        let decision = gate.evaluate_batch(&[click(), Action::done("ok")]);
        assert_eq!(decision.allowed.len(), 1);
        assert_eq!(decision.held.len(), 1);
        assert!(decision.requires_human());
        assert!(matches!(decision.held[0].verdict, Verdict::Confirm { .. }));
    }

    #[test]
    fn live_mode_allows_safe_click_but_confirms_danger() {
        let gate = SafetyGate::new(PolicyConfig {
            preview_only: false,
            sensitive_terms: vec![],
        });
        let allowed = gate.evaluate(&click());
        assert_eq!(allowed.risk, RiskLevel::Safe);
        assert_eq!(allowed.verdict, Verdict::Allow);

        let danger = gate.evaluate(&Action::type_text("rm -rf ./build"));
        assert_eq!(danger.risk, RiskLevel::Destructive);
        assert!(matches!(danger.verdict, Verdict::Confirm { .. }));
    }

    #[test]
    fn blocks_catastrophic_commands_even_in_live_mode() {
        let gate = SafetyGate::new(PolicyConfig {
            preview_only: false,
            sensitive_terms: vec![],
        });
        for command in [
            "rm -rf /",
            "del /s /q C:\\",
            "format c:",
            "shutdown /s /t 0",
        ] {
            let evaluation = gate.evaluate(&Action::type_text(command));
            assert_eq!(evaluation.risk, RiskLevel::Blocked, "command: {command}");
            assert!(matches!(evaluation.verdict, Verdict::Block { .. }));
        }
    }

    #[test]
    fn sensitive_text_and_hotkeys_need_confirmation() {
        let gate = SafetyGate::new(PolicyConfig {
            preview_only: false,
            sensitive_terms: vec!["cliente".to_string()],
        });
        assert_eq!(
            gate.evaluate(&Action::type_text("meu token é abc")).risk,
            RiskLevel::Sensitive
        );
        assert_eq!(
            gate.evaluate(&Action::type_text("dados do cliente")).risk,
            RiskLevel::Sensitive
        );
        let hotkey = Action {
            kind: ActionKind::Hotkey,
            point: None,
            text: None,
            key: Some("Alt+F4".to_string()),
            amount: None,
            reason: None,
        };
        assert_eq!(gate.evaluate(&hotkey).risk, RiskLevel::Sensitive);
    }

    #[test]
    fn deny_rules_are_not_overridden_by_preview_only() {
        let gate = SafetyGate::new(PolicyConfig::default());
        let decision = gate.evaluate_batch(&[Action::type_text("diskpart")]);
        assert!(decision.held.is_empty());
        assert!(decision.allowed.is_empty());
        assert_eq!(decision.blocked.len(), 1);
    }

    #[test]
    fn preview_toggle_preserves_custom_sensitive_terms() {
        let mut gate = SafetyGate::new(PolicyConfig {
            preview_only: true,
            sensitive_terms: vec!["cliente".to_string()],
        });
        gate.set_preview_only(false);
        assert!(!gate.config().preview_only);
        assert_eq!(gate.config().sensitive_terms, vec!["cliente".to_string()]);
        assert_eq!(
            gate.evaluate(&Action::type_text("dados do cliente")).risk,
            RiskLevel::Sensitive
        );
        gate.set_preview_only(true);
        assert!(gate.config().preview_only);
        assert_eq!(gate.config().sensitive_terms, vec!["cliente".to_string()]);
    }
}
