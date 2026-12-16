use mda_core::{Action, ActionKind};
use mda_ocm::{redact_sensitive, OcmBridge};
use mda_provider::{DeepSeekConfig, DEFAULT_DEEPSEEK_BASE_URL, DEFAULT_DEEPSEEK_MODEL};
use mda_safety::{PolicyConfig, RiskLevel, SafetyGate, Verdict};
use serde::Serialize;
use std::sync::Mutex;
use tauri::State;

struct AppState {
    safety: Mutex<SafetyGate>,
    preview_only: Mutex<bool>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            safety: Mutex::new(SafetyGate::new(PolicyConfig::default())),
            preview_only: Mutex::new(true),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AppInfo {
    name: &'static str,
    version: &'static str,
    platform: &'static str,
    engine: &'static str,
    provider: &'static str,
    model: String,
    base_url: String,
    screen_model: &'static str,
    api_key_present: bool,
    preview_only: bool,
    features: Vec<FeatureView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FeatureView {
    id: &'static str,
    label: &'static str,
    status: &'static str,
    detail: &'static str,
}

#[tauri::command]
fn get_app_info(state: State<AppState>) -> AppInfo {
    let config = DeepSeekConfig::from_env();
    let api_key_present = config
        .api_key
        .as_deref()
        .is_some_and(|key| !key.trim().is_empty());
    let model = if config.model.trim().is_empty() {
        DEFAULT_DEEPSEEK_MODEL.to_string()
    } else {
        config.model.clone()
    };
    let base_url = if config.base_url.trim().is_empty() {
        DEFAULT_DEEPSEEK_BASE_URL.to_string()
    } else {
        config.base_url.clone()
    };
    let preview_only = state
        .preview_only
        .lock()
        .map(|guard| *guard)
        .unwrap_or(true);

    AppInfo {
        name: "MultiDive AI",
        version: env!("CARGO_PKG_VERSION"),
        platform: std::env::consts::OS,
        engine: "Rust + Tauri 2 + WebView2",
        provider: "DeepSeek",
        model,
        base_url,
        screen_model: DEFAULT_DEEPSEEK_MODEL,
        api_key_present,
        preview_only,
        features: vec![
            FeatureView {
                id: "safety",
                label: "Safety gate fail-closed",
                status: "ready",
                detail: "Regras de risco, bloqueio de comandos destrutivos e confirmação humana.",
            },
            FeatureView {
                id: "provider",
                label: "DeepSeek vision payload + SSE",
                status: "ready",
                detail:
                    "Payload multimodal, thinking desligado e decoder SSE incremental testados.",
            },
            FeatureView {
                id: "ocm",
                label: "Ponte opencode-master",
                status: "ready",
                detail: "Allowlist, execução sem shell e redação de segredos no CLI ocm.",
            },
            FeatureView {
                id: "capture",
                label: "Captura Windows WGC + D3D11",
                status: "next",
                detail: "Próxima fase: captura change-gated, ring buffer e overlay nativo.",
            },
            FeatureView {
                id: "input",
                label: "UI Automation + SendInput",
                status: "next",
                detail: "Próxima fase: ações em background e Drive com interrupção do usuário.",
            },
            FeatureView {
                id: "voice",
                label: "Voz WASAPI + STT",
                status: "planned",
                detail: "Fase 3: captura de áudio, transcrição parcial e barge-in.",
            },
        ],
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DryRunResult {
    status: &'static str,
    label: &'static str,
    risk: RiskLevel,
    summary: String,
    detail: String,
    preview_only: bool,
    redacted_preview: String,
}

#[tauri::command]
fn dry_run_intent(text: String, state: State<AppState>) -> DryRunResult {
    let trimmed = text.trim().to_string();
    let redacted = redact_sensitive(&trimmed);
    let preview_only = state
        .preview_only
        .lock()
        .map(|guard| *guard)
        .unwrap_or(true);
    let gate = state
        .safety
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let action = Action::type_text(trimmed.clone());
    let evaluation = gate.evaluate(&action);

    let (status, label, summary, detail) = match evaluation.risk {
        RiskLevel::Blocked => (
            "blocked",
            "Bloqueado",
            "A política bloqueou esta intenção antes de qualquer injeção de input.".to_string(),
            match evaluation.verdict {
                Verdict::Block { reason } => reason,
                _ => "blocked by policy".to_string(),
            },
        ),
        RiskLevel::Destructive => (
            "confirm",
            "Confirmação obrigatória",
            "Comando destrutivo: nunca executa sem aprovação explícita do usuário.".to_string(),
            "O gate fail-closed mantém a ação retida até o usuário confirmar na UI.".to_string(),
        ),
        RiskLevel::Sensitive => (
            "confirm",
            "Ação sensível",
            "Texto sensível ou atalho crítico: exige confirmação humana.".to_string(),
            "O modelo nunca pode aprovar a própria ação.".to_string(),
        ),
        RiskLevel::Safe => {
            if preview_only {
                (
                    "preview",
                    "Preview / dry-run",
                    "Intenção segura. Em Preview nada é executado no desktop.".to_string(),
                    "A captura nativa + plano DeepSeek em streaming entram na Fase 1.".to_string(),
                )
            } else {
                (
                    "allowed",
                    "Permitido pela política",
                    "Sem risco detectado pelas regras locais.".to_string(),
                    "O executor real de desktop ainda não está conectado nesta build de fundação."
                        .to_string(),
                )
            }
        }
    };

    DryRunResult {
        status,
        label,
        risk: evaluation.risk,
        summary,
        detail,
        preview_only,
        redacted_preview: redacted,
    }
}

#[tauri::command]
fn set_preview_mode(enabled: bool, state: State<AppState>) -> bool {
    let mut preview = state
        .preview_only
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *preview = enabled;
    let mut gate = state
        .safety
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *gate = SafetyGate::new(PolicyConfig {
        preview_only: enabled,
        sensitive_terms: Vec::new(),
    });
    enabled
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OcmCheck {
    available: bool,
    detail: String,
    version_line: Option<String>,
    exit_code: Option<i32>,
}

#[tauri::command]
fn check_ocm() -> OcmCheck {
    let bridge = OcmBridge::from_env();
    let args = vec!["version".to_string()];
    match bridge.run(&args) {
        Ok(output) => {
            let version_line = output
                .stdout
                .lines()
                .chain(output.stderr.lines())
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map(|line| line.chars().take(160).collect::<String>());
            OcmCheck {
                available: output.success,
                detail: if output.success {
                    format!("CLI ocm respondeu via `{}`.", bridge.program().display())
                } else {
                    format!(
                        "CLI ocm encontrado, mas retornou código {:?}.",
                        output.exit_code
                    )
                },
                version_line,
                exit_code: output.exit_code,
            }
        }
        Err(err) => OcmCheck {
            available: false,
            detail: format!("{err}. Defina MDA_OCM_BIN ou instale o CLI `ocm` no PATH."),
            version_line: None,
            exit_code: None,
        },
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ActionPreview {
    kind: &'static str,
    normalized: bool,
}

/// Small IPC sanity helper used by the foundation UI to visualize actions.
#[tauri::command]
fn describe_action_kind(kind: String) -> Option<ActionPreview> {
    ActionKind::parse(&kind).ok().map(|parsed| ActionPreview {
        kind: parsed.as_str(),
        normalized: parsed.mutates_desktop(),
    })
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            get_app_info,
            dry_run_intent,
            set_preview_mode,
            check_ocm,
            describe_action_kind
        ])
        .run(tauri::generate_context!())
        .expect("error while running MultiDive AI");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_state_is_preview_only() {
        let state = AppState::default();
        assert!(*state.preview_only.lock().unwrap());
        assert!(state.safety.lock().unwrap().config().preview_only);
    }

    #[test]
    fn redaction_guards_preview_text() {
        let redacted = redact_sensitive("use DEEPSEEK_API_KEY=sk-1234567890abcdef");
        assert!(!redacted.contains("sk-1234567890abcdef"));
    }
}
