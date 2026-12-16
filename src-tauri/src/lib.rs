use base64::Engine as _;
use mda_core::{Action, ActionKind};
use mda_ocm::{redact_sensitive, OcmBridge};
use mda_platform::CaptureConfig;
use mda_provider::{DeepSeekConfig, DEFAULT_DEEPSEEK_BASE_URL, DEFAULT_DEEPSEEK_MODEL};
use mda_safety::{PolicyConfig, RiskLevel, SafetyGate, Verdict};
use mda_win::pipeline::EmitReason;
use mda_win::{
    run_capture_stream, CaptureBackend, StreamControl, StreamOptions, StreamStats, StreamSummary,
    WindowsCapture,
};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, State};

struct AppState {
    safety: Mutex<SafetyGate>,
    preview_only: Mutex<bool>,
    perception: Arc<PerceptionShared>,
    capture_thread: Mutex<Option<ActiveCapture>>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            safety: Mutex::new(SafetyGate::new(PolicyConfig::default())),
            preview_only: Mutex::new(true),
            perception: Arc::new(PerceptionShared::default()),
            capture_thread: Mutex::new(None),
        }
    }
}

#[derive(Default)]
struct PerceptionShared {
    status: Mutex<PerceptionStatus>,
    latest: Mutex<Option<PerceptionFrameEvent>>,
}

struct ActiveCapture {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PerceptionStatus {
    running: bool,
    monitor_id: Option<String>,
    fps: u32,
    max_edge: u32,
    jpeg_quality: u8,
    change_threshold: u8,
    heartbeat_ms: u64,
    backend: Option<String>,
    stats: Option<StreamStats>,
    last_reason: Option<String>,
    last_seq: Option<u64>,
    started_at_ms: Option<u64>,
    last_error: Option<String>,
}

impl Default for PerceptionStatus {
    fn default() -> Self {
        Self {
            running: false,
            monitor_id: None,
            fps: 4,
            max_edge: 1280,
            jpeg_quality: 78,
            change_threshold: 4,
            heartbeat_ms: 2000,
            backend: None,
            stats: None,
            last_reason: None,
            last_seq: None,
            started_at_ms: None,
            last_error: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct PerceptionStartConfig {
    monitor_id: Option<String>,
    fps: Option<u32>,
    max_edge: Option<u32>,
    jpeg_quality: Option<u8>,
    change_threshold: Option<u8>,
    heartbeat_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PerceptionFrameEvent {
    seq: u64,
    monitor_id: String,
    width: u32,
    height: u32,
    source_width: u32,
    source_height: u32,
    backend: String,
    capture_ms: u64,
    encode_ms: u64,
    jpeg_bytes: usize,
    reason: String,
    diff: u8,
    stats: StreamStats,
    captured_at_ms: u64,
    data_url: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PerceptionEnded {
    ok: bool,
    error: Option<String>,
    summary: Option<StreamSummary>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn backend_label(backend: CaptureBackend) -> String {
    match backend {
        CaptureBackend::Wgc => "wgc".to_string(),
        CaptureBackend::Gdi => "gdi".to_string(),
    }
}

fn emit_reason_label(reason: EmitReason) -> &'static str {
    match reason {
        EmitReason::First => "first",
        EmitReason::Changed => "changed",
        EmitReason::Heartbeat => "heartbeat",
        EmitReason::Unchanged => "unchanged",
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
                label: "Captura WGC/D3D11 + loop change-gated",
                status: "ready",
                detail: "Sessão WGC persistente (~4 fps, change gate + heartbeat) e captura sob demanda com fallback GDI; frames JPEG 1280 px apenas em memória.",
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
struct CapturePreview {
    monitor_id: String,
    width: u32,
    height: u32,
    source_width: u32,
    source_height: u32,
    backend: String,
    duration_ms: u64,
    jpeg_bytes: usize,
    data_url: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MonitorView {
    id: String,
    name: Option<String>,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    primary: bool,
}

#[tauri::command]
fn list_displays() -> Result<Vec<MonitorView>, String> {
    let capture = WindowsCapture::new();
    let monitors = capture.list_monitors().map_err(|err| err.to_string())?;
    Ok(monitors
        .into_iter()
        .map(|monitor| MonitorView {
            id: monitor.id,
            name: monitor.name,
            x: monitor.x,
            y: monitor.y,
            width: monitor.width,
            height: monitor.height,
            primary: monitor.primary,
        })
        .collect())
}

/// Capture the selected/primary monitor once and return a base64 JPEG data
/// URL for the UI preview. Frames stay in memory and are never written to disk
/// or logged by the app.
#[tauri::command]
async fn capture_screen_preview(
    monitor_id: Option<String>,
    max_edge: Option<u32>,
    quality: Option<u8>,
) -> Result<CapturePreview, String> {
    let max_edge = max_edge.unwrap_or(1280).clamp(320, 2560);
    let quality = quality.unwrap_or(78).clamp(40, 90);
    tauri::async_runtime::spawn_blocking(move || {
        let mut capture = WindowsCapture::new();
        let config = CaptureConfig {
            max_edge,
            jpeg_quality: quality,
            monitor_id: monitor_id.clone(),
            ..CaptureConfig::default()
        };
        let frame = capture
            .capture_encoded(monitor_id.as_deref(), &config)
            .map_err(|err| err.to_string())?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(&frame.jpeg);
        Ok(CapturePreview {
            monitor_id: frame.monitor_id,
            width: frame.width,
            height: frame.height,
            source_width: frame.source_width,
            source_height: frame.source_height,
            backend: format!("{:?}", frame.backend).to_ascii_lowercase(),
            duration_ms: frame.duration_ms,
            jpeg_bytes: frame.jpeg.len(),
            data_url: format!("data:image/jpeg;base64,{encoded}"),
        })
    })
    .await
    .map_err(|err| format!("capture task failed: {err}"))?
}

fn stop_capture_thread(state: &AppState) -> Result<(), String> {
    let active = state
        .capture_thread
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    if let Some(mut active) = active {
        active.stop.store(true, Ordering::Relaxed);
        if let Some(join) = active.join.take() {
            join.join()
                .map_err(|_| "capture worker thread panicked".to_string())?;
        }
    }
    Ok(())
}

/// Start the persistent change-gated capture loop (~fps samples; emits only
/// changed frames plus heartbeat frames). Frames are streamed to the UI via
/// `perception://frame` events and kept in memory only.
#[tauri::command]
fn start_perception(
    config: Option<PerceptionStartConfig>,
    app: AppHandle,
    state: State<AppState>,
) -> Result<PerceptionStatus, String> {
    let cfg = config.unwrap_or_default();
    let fps = cfg.fps.unwrap_or(4).clamp(1, 15);
    let max_edge = cfg.max_edge.unwrap_or(1280).clamp(320, 2560);
    let jpeg_quality = cfg.jpeg_quality.unwrap_or(78).clamp(30, 95);
    let change_threshold = cfg.change_threshold.unwrap_or(4).max(1);
    let heartbeat_ms = cfg.heartbeat_ms.unwrap_or(2000).clamp(200, 10_000);
    let monitor_id = cfg.monitor_id.filter(|id| !id.trim().is_empty());

    stop_capture_thread(&state)?;

    let shared = state.perception.clone();
    {
        let mut status = shared
            .status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *status = PerceptionStatus {
            running: true,
            monitor_id: monitor_id.clone(),
            fps,
            max_edge,
            jpeg_quality,
            change_threshold,
            heartbeat_ms,
            backend: None,
            stats: None,
            last_reason: None,
            last_seq: None,
            started_at_ms: Some(now_ms()),
            last_error: None,
        };
    }
    {
        let mut latest = shared
            .latest
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *latest = None;
    }

    let stop = Arc::new(AtomicBool::new(false));
    let stop_cb = stop.clone();
    let shared_thread = shared.clone();
    let app_worker = app.clone();
    let options = StreamOptions {
        monitor_id,
        fps,
        max_edge,
        jpeg_quality,
        change_threshold,
        heartbeat: Duration::from_millis(heartbeat_ms),
        stop: stop.clone(),
    };

    let spawn_result = std::thread::Builder::new()
        .name("mda-perception".to_string())
        .spawn(move || {
            let shared_cb = shared_thread.clone();
            let app_cb = app_worker.clone();
            let outcome = run_capture_stream(options, move |update| {
                if stop_cb.load(Ordering::Relaxed) {
                    return StreamControl::Stop;
                }
                let backend = backend_label(update.backend);
                let reason = emit_reason_label(update.reason);
                let captured_at_ms = update
                    .captured_at
                    .duration_since(UNIX_EPOCH)
                    .map(|duration| duration.as_millis() as u64)
                    .unwrap_or(0);
                let event = PerceptionFrameEvent {
                    seq: update.seq,
                    monitor_id: update.monitor_id.clone(),
                    width: update.width,
                    height: update.height,
                    source_width: update.source_width,
                    source_height: update.source_height,
                    backend: backend.clone(),
                    capture_ms: update.capture_ms,
                    encode_ms: update.encode_ms,
                    jpeg_bytes: update.jpeg.len(),
                    reason: reason.to_string(),
                    diff: update.diff,
                    stats: update.stats.clone(),
                    captured_at_ms,
                    data_url: format!(
                        "data:image/jpeg;base64,{}",
                        base64::engine::general_purpose::STANDARD.encode(&update.jpeg)
                    ),
                };
                if let Ok(mut status) = shared_cb.status.lock() {
                    status.running = true;
                    status.backend = Some(backend);
                    status.stats = Some(update.stats.clone());
                    status.last_reason = Some(reason.to_string());
                    status.last_seq = Some(update.seq);
                }
                if let Ok(mut latest) = shared_cb.latest.lock() {
                    *latest = Some(event.clone());
                }
                let _ = app_cb.emit("perception://frame", event);
                StreamControl::Continue
            });

            let ended = match outcome {
                Ok(summary) => {
                    if let Ok(mut status) = shared_thread.status.lock() {
                        status.running = false;
                        status.stats = Some(summary.stats.clone());
                        if let Some(backend) = summary.backend {
                            status.backend = Some(backend_label(backend));
                        }
                        status.last_reason = Some("stopped".to_string());
                    }
                    PerceptionEnded {
                        ok: true,
                        error: None,
                        summary: Some(summary),
                    }
                }
                Err(err) => {
                    let message = err.to_string();
                    if let Ok(mut status) = shared_thread.status.lock() {
                        status.running = false;
                        status.last_reason = Some("error".to_string());
                        status.last_error = Some(message.clone());
                    }
                    PerceptionEnded {
                        ok: false,
                        error: Some(message),
                        summary: None,
                    }
                }
            };
            let _ = app_worker.emit("perception://ended", ended);
        });

    let handle = match spawn_result {
        Ok(handle) => handle,
        Err(err) => {
            let message = format!("failed to start capture thread: {err}");
            if let Ok(mut status) = shared.status.lock() {
                status.running = false;
                status.last_error = Some(message.clone());
            }
            return Err(message);
        }
    };
    *state
        .capture_thread
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(ActiveCapture {
        stop,
        join: Some(handle),
    });
    let status = shared
        .status
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    Ok(status)
}

#[tauri::command]
fn stop_perception(state: State<AppState>) -> Result<PerceptionStatus, String> {
    stop_capture_thread(&state)?;
    let shared = state.perception.clone();
    let mut status = shared
        .status
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    status.running = false;
    if status.last_reason.is_none() {
        status.last_reason = Some("stopped".to_string());
    }
    Ok(status.clone())
}

#[tauri::command]
fn get_perception_status(state: State<AppState>) -> PerceptionStatus {
    state
        .perception
        .status
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

#[tauri::command]
fn get_latest_frame(state: State<AppState>) -> Option<PerceptionFrameEvent> {
    state
        .perception
        .latest
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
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
            describe_action_kind,
            list_displays,
            capture_screen_preview,
            start_perception,
            stop_perception,
            get_perception_status,
            get_latest_frame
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

    #[test]
    #[ignore = "requires an interactive Windows desktop session"]
    fn capture_command_works_on_a_real_desktop() {
        let preview =
            tauri::async_runtime::block_on(capture_screen_preview(None, Some(1280), Some(78)))
                .expect("capture should succeed on an interactive desktop");
        assert!(preview.width <= 1280);
        assert!(preview.height <= 1280);
        assert!(preview.jpeg_bytes > 512);
        assert!(preview.data_url.starts_with("data:image/jpeg;base64,"));
        assert!(
            preview.backend == "wgc" || preview.backend == "gdi",
            "unexpected backend {}",
            preview.backend
        );
    }
}
