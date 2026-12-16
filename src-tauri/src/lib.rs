use base64::Engine as _;
use mda_core::{Action, ActionKind, NormalizedPoint};
use mda_ocm::{redact_sensitive, OcmBridge};
use mda_platform::CaptureConfig;
use mda_provider::{
    ChatMessage, DeepSeekAsyncClient, DeepSeekConfig, ProviderError, StreamAction, StreamChunk,
    DEFAULT_DEEPSEEK_BASE_URL, DEFAULT_DEEPSEEK_MODEL,
};
use mda_safety::{PolicyConfig, RiskLevel, SafetyGate, Verdict};
use mda_session::{
    build_dry_run_messages, run_dry_run_messages, DryRunOptions, DryRunStep, PlannerTransport,
    SessionError, StreamFlow, MAX_GOAL_CHARS,
};
use mda_win::pipeline::EmitReason;
use mda_win::{
    run_capture_stream, CaptureBackend, StreamControl, StreamOptions, StreamStats, StreamSummary,
    WindowsCapture,
};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, State};

struct AppState {
    safety: Mutex<SafetyGate>,
    preview_only: Mutex<bool>,
    perception: Arc<PerceptionShared>,
    capture_thread: Mutex<Option<ActiveCapture>>,
    dry_run: Arc<DryRunShared>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            safety: Mutex::new(SafetyGate::new(PolicyConfig::default())),
            preview_only: Mutex::new(true),
            perception: Arc::new(PerceptionShared::default()),
            capture_thread: Mutex::new(None),
            dry_run: Arc::new(DryRunShared::default()),
        }
    }
}

static NEXT_PLAN_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
struct DryRunShared {
    active: Mutex<Option<ActiveDryRun>>,
}

struct ActiveDryRun {
    plan_id: u64,
    cancel: Arc<AtomicBool>,
}

/// Keeps the single-flight dry-run slot reserved until the command returns.
struct PlanRegistration {
    shared: Arc<DryRunShared>,
    plan_id: u64,
    cancel: Arc<AtomicBool>,
}

impl PlanRegistration {
    fn new(shared: Arc<DryRunShared>) -> Result<Self, String> {
        let plan_id = NEXT_PLAN_ID.fetch_add(1, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut active = shared
                .active
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if active.is_some() {
                return Err(
                    "Já existe um plano dry-run em execução. Cancele-o antes de iniciar outro."
                        .to_string(),
                );
            }
            *active = Some(ActiveDryRun {
                plan_id,
                cancel: cancel.clone(),
            });
        }
        Ok(Self {
            shared,
            plan_id,
            cancel,
        })
    }
}

impl Drop for PlanRegistration {
    fn drop(&mut self) {
        let mut active = self
            .shared
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if active
            .as_ref()
            .is_some_and(|current| current.plan_id == self.plan_id)
        {
            *active = None;
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PlanStepEvent {
    plan_id: u64,
    client_token: String,
    sequence: u64,
    action_kind: String,
    risk: String,
    verdict: String,
    verdict_reason: Option<String>,
    point: Option<NormalizedPoint>,
    text: Option<String>,
    key: Option<String>,
    amount: Option<i32>,
    reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PlanOutcome {
    plan_id: u64,
    ok: bool,
    error: Option<String>,
    cancelled: bool,
    screenshot_attached: bool,
    model: String,
    duration_ms: u64,
    steps: Vec<PlanStepEvent>,
    narrative: String,
    finish_reason: Option<String>,
    saw_done_marker: bool,
    truncated: bool,
    stopped_by_callback: bool,
    chunks: u64,
}

#[derive(Default)]
struct PerceptionShared {
    status: Mutex<PerceptionStatus>,
    latest: Mutex<Option<PerceptionFrameEvent>>,
    /// Raw JPEG bytes of the latest emitted perception frame, kept in memory
    /// so dry-run planning can reuse it without base64 decoding.
    latest_jpeg: Mutex<Option<Vec<u8>>>,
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
        let mut latest_jpeg = shared
            .latest_jpeg
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *latest_jpeg = None;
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
                if let Ok(mut latest_jpeg) = shared_cb.latest_jpeg.lock() {
                    *latest_jpeg = Some(update.jpeg);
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
            // Frames stay in memory only: release the cached JPEG/timestamp as
            // soon as a capture session ends so a stopped session cannot feed
            // a later cloud plan request.
            if let Ok(mut latest_jpeg) = shared_thread.latest_jpeg.lock() {
                *latest_jpeg = None;
            }
            if let Ok(mut latest) = shared_thread.latest.lock() {
                *latest = None;
            }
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
    if let Ok(mut latest_jpeg) = shared.latest_jpeg.lock() {
        *latest_jpeg = None;
    }
    if let Ok(mut latest) = shared.latest.lock() {
        *latest = None;
    }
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

fn validate_plan_goal(goal: &str) -> Result<String, String> {
    let trimmed = goal.trim();
    if trimmed.is_empty() {
        return Err("Digite um objetivo para gerar o plano dry-run.".to_string());
    }
    let count = trimmed.chars().count();
    if count > MAX_GOAL_CHARS {
        return Err(format!(
            "Objetivo muito longo ({count} caracteres; máximo {MAX_GOAL_CHARS})."
        ));
    }
    Ok(trimmed.to_string())
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    if input.chars().count() <= max_chars {
        return input.to_string();
    }
    let mut out: String = input.chars().take(max_chars).collect();
    out.push('…');
    out
}

fn risk_label(risk: RiskLevel) -> &'static str {
    match risk {
        RiskLevel::Safe => "safe",
        RiskLevel::Sensitive => "sensitive",
        RiskLevel::Destructive => "destructive",
        RiskLevel::Blocked => "blocked",
    }
}

fn verdict_parts(verdict: &Verdict) -> (&'static str, Option<String>) {
    match verdict {
        Verdict::Allow => ("allow", None),
        Verdict::Confirm { reason } => ("confirm", Some(reason.clone())),
        Verdict::Block { reason } => ("block", Some(reason.clone())),
    }
}

#[allow(clippy::too_many_arguments)]
fn plan_step_view(
    plan_id: u64,
    client_token: &str,
    sequence: u64,
    action: &Action,
    risk: RiskLevel,
    verdict: &Verdict,
) -> PlanStepEvent {
    let (verdict_kind, verdict_reason) = verdict_parts(verdict);
    PlanStepEvent {
        plan_id,
        client_token: client_token.to_string(),
        sequence,
        action_kind: action.kind.as_str().to_string(),
        risk: risk_label(risk).to_string(),
        verdict: verdict_kind.to_string(),
        verdict_reason,
        point: action.point,
        text: action.text.clone(),
        key: action.key.clone(),
        amount: action.amount,
        reason: action.reason.clone(),
    }
}

fn normalize_client_token(token: Option<String>, plan_id: u64) -> String {
    let sanitized: String = token
        .unwrap_or_default()
        .trim()
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        .take(64)
        .collect();
    if sanitized.is_empty() {
        format!("plan-{plan_id}")
    } else {
        sanitized
    }
}

fn map_provider_config_error(err: ProviderError) -> String {
    match err {
        ProviderError::MissingApiKey => {
            "Chave DeepSeek ausente: defina DEEPSEEK_API_KEY ou salve a chave no cofre do Windows antes de gerar o plano.".to_string()
        }
        ProviderError::TextOnlyModel(model) => format!(
            "O modelo DeepSeek configurado (`{model}`) não aceita imagens; use `deepseek-flash`."
        ),
        other => truncate_chars(&format!("Configuração DeepSeek inválida: {other}"), 400),
    }
}

fn map_session_error(err: SessionError) -> String {
    match err {
        SessionError::EmptyGoal => "Digite um objetivo para gerar o plano dry-run.".to_string(),
        SessionError::GoalTooLong { actual, max } => {
            format!("Objetivo muito longo ({actual} caracteres; máximo {max}).")
        }
        SessionError::Provider(message) => truncate_chars(&format!("DeepSeek: {message}"), 400),
    }
}

/// Bridge between the synchronous dry-run session and the async streaming
/// network task. Chunks arrive over the channel; a terminal action or
/// callback stop sets `session_stop` so the network task drops the response.
struct ChannelTransport {
    rx: mpsc::Receiver<Result<StreamChunk, ProviderError>>,
    session_stop: Arc<AtomicBool>,
    interrupted: bool,
}

impl PlannerTransport for ChannelTransport {
    fn stream(
        &mut self,
        _config: &DeepSeekConfig,
        _messages: &[ChatMessage],
        on_chunk: &mut dyn FnMut(StreamChunk) -> Result<StreamFlow, ProviderError>,
    ) -> Result<(), ProviderError> {
        loop {
            match self.rx.recv() {
                Ok(Ok(chunk)) => match on_chunk(chunk) {
                    Ok(StreamFlow::Continue) => {}
                    Ok(StreamFlow::Stop) => {
                        self.interrupted = true;
                        self.session_stop.store(true, Ordering::Relaxed);
                        return Ok(());
                    }
                    Err(err) => {
                        self.interrupted = true;
                        self.session_stop.store(true, Ordering::Relaxed);
                        return Err(err);
                    }
                },
                Ok(Err(err)) => {
                    self.interrupted = true;
                    self.session_stop.store(true, Ordering::Relaxed);
                    return Err(err);
                }
                Err(_) => {
                    self.interrupted = true;
                    return Ok(());
                }
            }
        }
    }

    fn flush_trailing(&self) -> bool {
        !self.interrupted
    }
}

/// Attach a frame only when the caller explicitly opts in: reuse the live
/// perception frame while the capture loop is running, otherwise take a fresh
/// one-shot capture. Never falls back to a frame from a stopped session.
fn acquire_plan_screenshot(include: bool, shared: &PerceptionShared) -> Option<Vec<u8>> {
    if !include {
        return None;
    }
    let running = shared
        .status
        .lock()
        .map(|status| status.running)
        .unwrap_or(false);
    if running {
        if let Ok(guard) = shared.latest_jpeg.lock() {
            if let Some(jpeg) = guard.as_ref() {
                return Some(jpeg.clone());
            }
        }
    }
    let mut capture = WindowsCapture::new();
    let config = CaptureConfig {
        max_edge: 1280,
        jpeg_quality: 78,
        ..CaptureConfig::default()
    };
    capture
        .capture_encoded(None, &config)
        .ok()
        .map(|frame| frame.jpeg)
}

fn cancelled_plan_outcome(plan_id: u64, model: &str, started: Instant) -> PlanOutcome {
    PlanOutcome {
        plan_id,
        ok: true,
        error: None,
        cancelled: true,
        screenshot_attached: false,
        model: model.to_string(),
        duration_ms: started.elapsed().as_millis() as u64,
        steps: Vec::new(),
        narrative: "Plano cancelado antes do envio ao DeepSeek. Nenhum frame ou texto foi enviado."
            .to_string(),
        finish_reason: None,
        saw_done_marker: false,
        truncated: false,
        stopped_by_callback: false,
        chunks: 0,
    }
}

/// Run one DeepSeek `deepseek-flash` dry-run plan. Emits `plan://step` as each
/// action passes the safety gate and returns the final outcome; nothing is
/// injected into the desktop and frames stay in memory.
///
/// The network stream runs on the async runtime (cancellable within ~25 ms),
/// while the session state machine runs on a blocking thread. The plan
/// registration guard lives in the session thread, so a dropped command future
/// cannot free the single-flight slot while the worker is still active.
#[tauri::command]
async fn run_dry_run_plan(
    goal: String,
    include_screenshot: Option<bool>,
    client_token: Option<String>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<PlanOutcome, String> {
    let started = Instant::now();
    let goal = validate_plan_goal(&goal)?;
    let config = DeepSeekConfig::from_env();
    config.validate().map_err(map_provider_config_error)?;
    let classification_policy = {
        let gate = state
            .safety
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut policy = gate.config().clone();
        // The dry-run itself already guarantees no execution; classify actions
        // as if the user were in live-policy mode so safe/destructive/blocked
        // verdicts stay informative.
        policy.preview_only = false;
        policy
    };
    let client = DeepSeekAsyncClient::with_timeout(Duration::from_secs(60))
        .map_err(|err| truncate_chars(&format!("Falha ao criar o cliente DeepSeek: {err}"), 300))?;
    let registration = PlanRegistration::new(state.dry_run.clone())?;
    let plan_id = registration.plan_id;
    let cancel = registration.cancel.clone();
    let client_token = normalize_client_token(client_token, plan_id);

    if cancel.load(Ordering::Relaxed) {
        drop(registration);
        return Ok(cancelled_plan_outcome(plan_id, &config.model, started));
    }

    let perception = state.perception.clone();
    let include = include_screenshot.unwrap_or(false);
    let cancel_capture = cancel.clone();
    let screenshot = tauri::async_runtime::spawn_blocking(move || {
        if cancel_capture.load(Ordering::Relaxed) {
            return None;
        }
        let shot = acquire_plan_screenshot(include, &perception);
        if cancel_capture.load(Ordering::Relaxed) {
            None
        } else {
            shot
        }
    })
    .await
    .map_err(|err| format!("plan capture task failed: {err}"))?;

    if cancel.load(Ordering::Relaxed) {
        drop(registration);
        return Ok(cancelled_plan_outcome(plan_id, &config.model, started));
    }

    let messages =
        build_dry_run_messages(&goal, screenshot.as_deref(), &[]).map_err(map_session_error)?;
    if cancel.load(Ordering::Relaxed) {
        drop(registration);
        return Ok(cancelled_plan_outcome(plan_id, &config.model, started));
    }

    let (tx, rx) = mpsc::channel::<Result<StreamChunk, ProviderError>>();
    let session_stop = Arc::new(AtomicBool::new(false));
    let net_stop = session_stop.clone();
    let step_token = client_token.clone();
    let app_steps = app.clone();
    let cancel_steps = cancel.clone();
    let config_session = config.clone();
    let messages_session = messages.clone();
    let model = config.model.clone();
    let session_task = tauri::async_runtime::spawn_blocking(move || {
        // Keep the single-flight registration alive until the worker finishes.
        let _registration = registration;
        let mut transport = ChannelTransport {
            rx,
            session_stop,
            interrupted: false,
        };
        let mut on_step = |step: &DryRunStep| -> bool {
            if cancel_steps.load(Ordering::Relaxed) {
                return false;
            }
            let event = plan_step_view(
                plan_id,
                &step_token,
                step.sequence,
                &step.action,
                step.risk,
                &step.verdict,
            );
            let _ = app_steps.emit("plan://step", event);
            true
        };
        run_dry_run_messages(
            &mut transport,
            &config_session,
            &messages_session,
            classification_policy,
            &DryRunOptions::default(),
            &mut on_step,
        )
    });

    let tx_net = tx.clone();
    let mut net_on_chunk = move |chunk: StreamChunk| -> Result<StreamAction, ProviderError> {
        match tx_net.send(Ok(chunk)) {
            Ok(()) => Ok(StreamAction::Continue),
            Err(_) => Ok(StreamAction::Stop),
        }
    };
    let cancel_net = cancel.clone();
    let network_result = client
        .stream_chat(
            &config,
            &messages,
            &cancel_net,
            &net_stop,
            &mut net_on_chunk,
        )
        .await;
    drop(net_on_chunk);
    if let Err(err) = network_result {
        if !cancel.load(Ordering::Relaxed) {
            let _ = tx.send(Err(err));
        }
    }
    drop(tx);

    let session_result = session_task
        .await
        .map_err(|err| format!("dry-run session task failed: {err}"))?;
    let duration_ms = started.elapsed().as_millis() as u64;
    let cancelled = cancel.load(Ordering::Relaxed);
    match session_result {
        Ok(report) => {
            let cancelled_before_response = cancelled && report.chunks == 0;
            let steps: Vec<PlanStepEvent> = report
                .steps
                .iter()
                .map(|step| {
                    plan_step_view(
                        plan_id,
                        &client_token,
                        step.sequence,
                        &step.action,
                        step.risk,
                        &step.verdict,
                    )
                })
                .collect();
            Ok(PlanOutcome {
                plan_id,
                ok: true,
                error: None,
                cancelled,
                screenshot_attached: screenshot.is_some() && !cancelled_before_response,
                model,
                duration_ms,
                steps,
                narrative: if cancelled_before_response {
                    "Plano cancelado antes do envio ao DeepSeek. Nenhum frame ou texto foi enviado."
                        .to_string()
                } else {
                    truncate_chars(&report.narrative, 4000)
                },
                finish_reason: report.finish_reason,
                saw_done_marker: report.saw_done_marker,
                truncated: report.truncated,
                stopped_by_callback: report.stopped_by_callback,
                chunks: report.chunks,
            })
        }
        Err(err) => Err(map_session_error(err)),
    }
}

#[tauri::command]
fn cancel_dry_run(state: State<AppState>) -> bool {
    let active = state
        .dry_run
        .active
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(active) = active.as_ref() {
        active.cancel.store(true, Ordering::Relaxed);
        true
    } else {
        false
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
            describe_action_kind,
            list_displays,
            capture_screen_preview,
            start_perception,
            stop_perception,
            get_perception_status,
            get_latest_frame,
            run_dry_run_plan,
            cancel_dry_run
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
    fn plan_goal_validation_trims_and_bounds() {
        assert_eq!(
            validate_plan_goal("  abrir bloco de notas  ").unwrap(),
            "abrir bloco de notas"
        );
        assert!(validate_plan_goal("   ").is_err());
        let long = "á".repeat(MAX_GOAL_CHARS + 1);
        let err = validate_plan_goal(&long).unwrap_err();
        assert!(err.contains("máximo"));
    }

    #[test]
    fn plan_step_view_maps_action_and_safety() {
        let action = Action::click(NormalizedPoint::new(500, 250).unwrap());
        let allow = plan_step_view(7, "token-1", 1, &action, RiskLevel::Safe, &Verdict::Allow);
        assert_eq!(allow.plan_id, 7);
        assert_eq!(allow.client_token, "token-1");
        assert_eq!(allow.sequence, 1);
        assert_eq!(allow.action_kind, "click");
        assert_eq!(allow.risk, "safe");
        assert_eq!(allow.verdict, "allow");
        assert_eq!(allow.point, Some(NormalizedPoint { x: 500, y: 250 }));
        assert!(allow.verdict_reason.is_none());

        let blocked_action = Action::type_text("rm -rf /");
        let blocked = plan_step_view(
            8,
            "token-2",
            2,
            &blocked_action,
            RiskLevel::Blocked,
            &Verdict::Block {
                reason: "blocked by destructive-command policy".to_string(),
            },
        );
        assert_eq!(blocked.action_kind, "type");
        assert_eq!(blocked.risk, "blocked");
        assert_eq!(blocked.verdict, "block");
        assert_eq!(blocked.text.as_deref(), Some("rm -rf /"));
        assert_eq!(
            blocked.verdict_reason.as_deref(),
            Some("blocked by destructive-command policy")
        );
    }

    #[test]
    fn client_token_is_sanitized_and_has_a_fallback() {
        assert_eq!(normalize_client_token(None, 42), "plan-42");
        assert_eq!(normalize_client_token(Some("   ".into()), 9), "plan-9");
        assert_eq!(
            normalize_client_token(Some("abc-123_./X Y<script>".into()), 1),
            "abc-123_.XYscript"
        );
        assert_eq!(normalize_client_token(Some("a".repeat(100)), 1).len(), 64);
    }

    #[test]
    fn cancelled_outcome_is_marked_and_has_no_steps() {
        let outcome = cancelled_plan_outcome(11, "deepseek-flash", Instant::now());
        assert_eq!(outcome.plan_id, 11);
        assert!(outcome.ok);
        assert!(outcome.cancelled);
        assert!(!outcome.screenshot_attached);
        assert!(outcome.steps.is_empty());
        assert_eq!(outcome.model, "deepseek-flash");
    }

    #[test]
    fn channel_transport_stops_network_and_skips_trailing_flush() {
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let mut transport = ChannelTransport {
            rx,
            session_stop: stop.clone(),
            interrupted: false,
        };
        let config = DeepSeekConfig::default();
        tx.send(Ok(StreamChunk::Delta(mda_provider::StreamDelta {
            content: Some("{\"action\":\"done\"}".to_string()),
            reasoning: None,
            finish_reason: None,
        })))
        .unwrap();
        let mut seen = 0;
        let result = transport.stream(&config, &[], &mut |_chunk| {
            seen += 1;
            Ok(StreamFlow::Stop)
        });
        assert!(result.is_ok());
        assert_eq!(seen, 1);
        assert!(stop.load(Ordering::Relaxed));
        assert!(!transport.flush_trailing());
        drop(tx);
    }

    #[test]
    fn channel_transport_closed_channel_is_interrupted() {
        let (tx, rx) = mpsc::channel();
        drop(tx);
        let stop = Arc::new(AtomicBool::new(false));
        let mut transport = ChannelTransport {
            rx,
            session_stop: stop,
            interrupted: false,
        };
        let result = transport.stream(&DeepSeekConfig::default(), &[], &mut |_| {
            Ok(StreamFlow::Continue)
        });
        assert!(result.is_ok());
        assert!(!transport.flush_trailing());
    }

    #[test]
    fn plan_registration_is_single_flight_and_clears_on_drop() {
        let shared = Arc::new(DryRunShared::default());
        let first = PlanRegistration::new(shared.clone()).unwrap();
        assert!(PlanRegistration::new(shared.clone()).is_err());
        let id = first.plan_id;
        assert_eq!(
            shared.active.lock().unwrap().as_ref().map(|a| a.plan_id),
            Some(id)
        );
        drop(first);
        assert!(shared.active.lock().unwrap().is_none());
        let second = PlanRegistration::new(shared.clone()).unwrap();
        assert_ne!(second.plan_id, id);
        assert!(!second.cancel.load(Ordering::Relaxed));
    }

    #[test]
    fn cached_screenshot_used_only_when_requested_and_perception_runs() {
        let shared = PerceptionShared::default();
        {
            let mut status = shared.status.lock().unwrap();
            status.running = true;
        }
        *shared.latest_jpeg.lock().unwrap() = Some(vec![0xff, 0xd8, 1, 2]);

        assert_eq!(acquire_plan_screenshot(false, &shared), None);
        assert_eq!(
            acquire_plan_screenshot(true, &shared),
            Some(vec![0xff, 0xd8, 1, 2])
        );
    }

    #[test]
    fn outcome_narrative_is_char_bounded() {
        let long = "é".repeat(50);
        let truncated = truncate_chars(&long, 10);
        assert_eq!(truncated.chars().count(), 11);
        assert!(truncated.ends_with('…'));
        assert_eq!(truncate_chars("curto", 10), "curto");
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
