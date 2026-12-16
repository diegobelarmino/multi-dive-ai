use base64::Engine as _;
use mda_core::{Action, ActionKind, NormalizedPoint};
use mda_ocm::{classify_args, redact_sensitive, OcmAccess, OcmBridge, OcmError, OcmOutput};
use mda_platform::{CaptureConfig, MonitorInfo, SecretKind, SecretStore};
use mda_provider::{
    ChatMessage, DeepSeekAsyncClient, DeepSeekConfig, ProviderError, StreamAction, StreamChunk,
    DEFAULT_DEEPSEEK_BASE_URL, DEFAULT_DEEPSEEK_MODEL,
};
use mda_safety::{PolicyConfig, RiskLevel, SafetyGate, Verdict};
use mda_session::{
    build_dry_run_messages, run_dry_run_messages, DryRunOptions, DryRunStep, PlannerTransport,
    SessionError, StreamFlow, MAX_GOAL_CHARS,
};
use mda_win::hotkey::{register_global_stop_hotkey, GlobalStopHotkey, STOP_HOTKEY_LABEL};
use mda_win::input::{execute_action, external_foreground_target, ExternalTarget, InputError};
use mda_win::pipeline::EmitReason;
use mda_win::secret::{validate_api_key, WindowsSecretStore};
use mda_win::uia::{execute_action_background, snapshot_target, AccessibilitySnapshot};
use mda_win::{
    run_capture_stream, CaptureBackend, StreamControl, StreamOptions, StreamStats, StreamSummary,
    WindowsCapture,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExecutionMode {
    Preview,
    Guide,
    Background,
    Drive,
}

impl ExecutionMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Preview => "preview",
            Self::Guide => "guide",
            Self::Background => "background",
            Self::Drive => "drive",
        }
    }

    fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "preview" => Ok(Self::Preview),
            "guide" => Ok(Self::Guide),
            "background" => Ok(Self::Background),
            "drive" => Ok(Self::Drive),
            other => Err(format!(
                "Modo de execução inválido: `{other}` (use preview, guide, background ou drive)."
            )),
        }
    }

    /// Preview and Guide never execute desktop actions.
    fn is_preview(self) -> bool {
        matches!(self, Self::Preview)
    }

    fn can_execute(self) -> bool {
        matches!(self, Self::Background | Self::Drive)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct PersistedSettings {
    excluded_processes: Vec<String>,
    auto_replan: bool,
}

fn settings_file_path() -> PathBuf {
    if let Some(appdata) = std::env::var_os("APPDATA") {
        return PathBuf::from(appdata)
            .join("MultiDiveAI")
            .join("settings.json");
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(xdg)
            .join("multi-dive-ai")
            .join("settings.json");
    }
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        return PathBuf::from(home)
            .join(".config")
            .join("multi-dive-ai")
            .join("settings.json");
    }
    PathBuf::from("multidive-settings.json")
}

fn load_settings_from_path(path: &Path) -> PersistedSettings {
    let Ok(text) = std::fs::read_to_string(path) else {
        return PersistedSettings::default();
    };
    let mut settings: PersistedSettings = serde_json::from_str(&text).unwrap_or_default();
    let valid: Vec<String> = settings
        .excluded_processes
        .iter()
        .filter_map(|raw| normalize_excluded_apps(std::slice::from_ref(raw)).ok())
        .flatten()
        .collect();
    settings.excluded_processes = normalize_excluded_apps(&valid).unwrap_or_default();
    settings
}

fn save_settings_to_path(path: &Path, settings: &PersistedSettings) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("Falha ao criar diretório de configurações: {err}"))?;
    }
    let text = serde_json::to_string_pretty(settings)
        .map_err(|err| format!("Falha ao serializar configurações: {err}"))?;
    std::fs::write(path, text)
        .map_err(|err| format!("Falha ao salvar configurações em {}: {err}", path.display()))
}

struct PrivacyState {
    private_mode: Mutex<bool>,
    excluded_processes: Mutex<Vec<String>>,
    auto_replan: Mutex<bool>,
    settings_path: PathBuf,
}

impl Default for PrivacyState {
    fn default() -> Self {
        let settings_path = settings_file_path();
        let persisted = load_settings_from_path(&settings_path);
        Self {
            private_mode: Mutex::new(false),
            excluded_processes: Mutex::new(persisted.excluded_processes),
            auto_replan: Mutex::new(persisted.auto_replan),
            settings_path,
        }
    }
}

impl PrivacyState {
    fn persist(&self) -> Result<(), String> {
        let excluded_processes = self
            .excluded_processes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let auto_replan = *self
            .auto_replan
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        save_settings_to_path(
            &self.settings_path,
            &PersistedSettings {
                excluded_processes,
                auto_replan,
            },
        )
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct AppSettingsStatus {
    auto_replan: bool,
}

fn app_settings_status_of(state: &AppState) -> AppSettingsStatus {
    AppSettingsStatus {
        auto_replan: *state
            .privacy
            .auto_replan
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
    }
}

#[tauri::command]
fn get_app_settings(state: State<AppState>) -> AppSettingsStatus {
    app_settings_status_of(&state)
}

#[tauri::command]
fn set_auto_replan(enabled: bool, state: State<AppState>) -> Result<AppSettingsStatus, String> {
    {
        let mut flag = state
            .privacy
            .auto_replan
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *flag = enabled;
    }
    state.privacy.persist()?;
    Ok(app_settings_status_of(&state))
}

const MAX_EXCLUDED_APPS: usize = 64;
const MAX_EXCLUDED_APP_CHARS: usize = 80;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PrivacyStatus {
    private_mode: bool,
    excluded_processes: Vec<String>,
}

fn normalize_excluded_apps(apps: &[String]) -> Result<Vec<String>, String> {
    let mut normalized = Vec::new();
    for raw in apps {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed
            .chars()
            .any(|ch| ch.is_control() || ch == '/' || ch == '\\')
        {
            return Err(
                "Informe apenas o nome do executável (ex.: notepad.exe), sem caminho.".to_string(),
            );
        }
        if trimmed.chars().count() > MAX_EXCLUDED_APP_CHARS {
            return Err(format!(
                "Nome de app muito longo (máximo {MAX_EXCLUDED_APP_CHARS} caracteres)."
            ));
        }
        let lower = trimmed.to_ascii_lowercase();
        if !normalized
            .iter()
            .any(|existing: &String| app_name_matches(existing, &lower))
        {
            normalized.push(lower);
        }
        if normalized.len() > MAX_EXCLUDED_APPS {
            return Err(format!("Máximo de {MAX_EXCLUDED_APPS} apps excluídos."));
        }
    }
    Ok(normalized)
}

fn app_name_matches(entry: &str, process_name: &str) -> bool {
    let entry = entry.trim().to_ascii_lowercase();
    let process = process_name.trim().to_ascii_lowercase();
    if entry.is_empty() || process.is_empty() {
        return false;
    }
    if entry == process {
        return true;
    }
    let entry_stem = entry.strip_suffix(".exe").unwrap_or(&entry);
    let process_stem = process.strip_suffix(".exe").unwrap_or(&process);
    entry_stem == process_stem
}

fn target_is_excluded(target: &ExternalTarget, excluded: &[String]) -> bool {
    target
        .process_name()
        .is_some_and(|name| excluded.iter().any(|entry| app_name_matches(entry, name)))
}

fn is_private_mode(state: &AppState) -> bool {
    *state
        .privacy
        .private_mode
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn privacy_status_of(state: &AppState) -> PrivacyStatus {
    let private_mode = is_private_mode(state);
    let excluded_processes = state
        .privacy
        .excluded_processes
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    PrivacyStatus {
        private_mode,
        excluded_processes,
    }
}

fn clear_target_and_caches(state: &AppState) {
    let execution = &state.execution;
    if let Ok(mut guard) = execution.last_target.lock() {
        *guard = None;
    }
    if let Ok(mut cache) = execution.last_uia_snapshot.lock() {
        *cache = None;
    }
    if let Ok(mut cached) = execution.last_overlay_payload.lock() {
        *cached = None;
    }
}

struct AppState {
    safety: Mutex<SafetyGate>,
    execution_mode: Mutex<ExecutionMode>,
    perception: Arc<PerceptionShared>,
    capture_thread: Mutex<Option<ActiveCapture>>,
    dry_run: Arc<DryRunShared>,
    execution: Arc<ExecutionState>,
    ocm: Arc<OcmState>,
    privacy: Arc<PrivacyState>,
    global_hotkey: Mutex<Option<GlobalStopHotkey>>,
    hotkey_ready: Mutex<bool>,
    hotkey_error: Mutex<Option<String>>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            safety: Mutex::new(SafetyGate::new(PolicyConfig::default())),
            execution_mode: Mutex::new(ExecutionMode::Preview),
            perception: Arc::new(PerceptionShared::default()),
            capture_thread: Mutex::new(None),
            dry_run: Arc::new(DryRunShared::default()),
            execution: Arc::new(ExecutionState::default()),
            ocm: Arc::new(OcmState::default()),
            privacy: Arc::new(PrivacyState::default()),
            global_hotkey: Mutex::new(None),
            hotkey_ready: Mutex::new(false),
            hotkey_error: Mutex::new(None),
        }
    }
}

#[tauri::command]
fn get_privacy_status(state: State<AppState>) -> PrivacyStatus {
    privacy_status_of(&state)
}

#[tauri::command]
fn set_private_mode(enabled: bool, app: AppHandle, state: State<AppState>) -> PrivacyStatus {
    if let Ok(mut mode) = state.privacy.private_mode.lock() {
        *mode = enabled;
    }
    if enabled {
        if let Ok(active) = state.dry_run.active.lock() {
            if let Some(active) = active.as_ref() {
                active.cancel.store(true, Ordering::Relaxed);
            }
        };
        let _ = stop_capture_thread(&state);
        let shared = state.perception.clone();
        if let Ok(mut latest) = shared.latest.lock() {
            *latest = None;
        }
        if let Ok(mut status) = shared.status.lock() {
            status.running = false;
            status.last_reason = Some("private_mode".to_string());
        };
        clear_target_and_caches(&state);
        clear_overlay_state(&state, &app);
        if let Ok(mut plan) = state.execution.last_plan.lock() {
            *plan = None;
        };
    }
    privacy_status_of(&state)
}

#[tauri::command]
fn set_excluded_apps(
    apps: Vec<String>,
    app: AppHandle,
    state: State<AppState>,
) -> Result<PrivacyStatus, String> {
    let normalized = normalize_excluded_apps(&apps)?;
    if let Ok(mut guard) = state.privacy.excluded_processes.lock() {
        *guard = normalized;
    }
    state.privacy.persist()?;
    let excluded = state
        .privacy
        .excluded_processes
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let current_excluded = state
        .execution
        .last_target
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
        .is_some_and(|target| target_is_excluded(&target, &excluded));
    if current_excluded {
        clear_target_and_caches(&state);
        clear_overlay_state(&state, &app);
    }
    Ok(privacy_status_of(&state))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct GlobalStopPayload {
    reason: String,
    cancelled_plan: bool,
    stopped_perception: bool,
}

/// Cancel any active dry-run, stop continuous perception and clear the
/// overlay. Called from the global stop hotkey and the tray menu.
fn trigger_global_stop(app: &AppHandle, reason: &str) {
    let state = app.state::<AppState>();
    let cancelled_plan = state
        .dry_run
        .active
        .lock()
        .ok()
        .and_then(|active| {
            active.as_ref().map(|active| {
                active.cancel.store(true, Ordering::Relaxed);
                true
            })
        })
        .unwrap_or(false);
    let had_capture = state
        .capture_thread
        .lock()
        .map(|guard| guard.is_some())
        .unwrap_or(false);
    if had_capture {
        let _ = stop_capture_thread(&state);
        let shared = state.perception.clone();
        if let Ok(mut latest) = shared.latest.lock() {
            *latest = None;
        }
        if let Ok(mut status) = shared.status.lock() {
            status.running = false;
            status.last_reason = Some("global_stop".to_string());
        };
    }
    clear_overlay_state(&state, app);
    let _ = app.emit(
        "app://global-stop",
        GlobalStopPayload {
            reason: reason.to_string(),
            cancelled_plan,
            stopped_perception: had_capture,
        },
    );
}

fn show_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

fn setup_tray(app: &tauri::App) -> tauri::Result<()> {
    let show_item = MenuItem::with_id(app, "show", "Mostrar MultiDive AI", true, None::<&str>)?;
    let stop_item = MenuItem::with_id(app, "stop", "Parar plano / percepção", true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, "quit", "Sair", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[
            &show_item,
            &stop_item,
            &PredefinedMenuItem::separator(app)?,
            &quit_item,
        ],
    )?;
    let mut tray = TrayIconBuilder::with_id("multidive-tray")
        .menu(&menu)
        .tooltip(format!("MultiDive AI · {STOP_HOTKEY_LABEL} para parar"))
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => show_main_window(app),
            "stop" => trigger_global_stop(app, "bandeja"),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon().cloned() {
        tray = tray.icon(icon);
    }
    tray.build(app)?;
    Ok(())
}

/// Single-flight guard and pending two-step confirmation for mutating OCM
/// commands (`rules add`, `skills enable`, `secrets exec`, ...).
#[derive(Default)]
struct OcmState {
    lock: Mutex<()>,
    pending: Mutex<Option<PendingOcmApproval>>,
}

#[derive(Clone)]
struct PendingOcmApproval {
    args: Vec<String>,
    nonce: String,
    expires_at_ms: u64,
}

const OCM_APPROVAL_TTL_MS: u64 = 10_000;

const PHASE_IDLE: u8 = 0;
const PHASE_PLANNING: u8 = 1;
const PHASE_EXECUTING: u8 = 2;

#[derive(Default)]
struct ExecutionState {
    last_plan: Mutex<Option<StoredPlan>>,
    last_target: Arc<Mutex<Option<ExternalTarget>>>,
    /// 0 idle, 1 planning, 2 executing — serializes plan generation and
    /// approved execution so they cannot overlap.
    phase: Arc<AtomicU8>,
    /// Serializes mode changes against execution phase acquisition and its
    /// mode/gate snapshot.
    mode_lock: Mutex<()>,
    last_uia_snapshot: Mutex<Option<(ExternalTarget, AccessibilitySnapshot)>>,
    last_overlay_payload: Mutex<Option<OverlayPayload>>,
}

/// Monitor geometry that the planner's normalized coordinates were bound to
/// when the plan was generated. Capture, overlay and execution must all use
/// this exact monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PlanMonitor {
    id: String,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

impl PlanMonitor {
    fn from_info(monitor: &MonitorInfo) -> Self {
        Self {
            id: monitor.id.clone(),
            x: monitor.x,
            y: monitor.y,
            width: monitor.width,
            height: monitor.height,
        }
    }

    fn matches(&self, monitor: &MonitorInfo) -> bool {
        self.id == monitor.id
            && self.x == monitor.x
            && self.y == monitor.y
            && self.width == monitor.width
            && self.height == monitor.height
    }
}

fn resolve_plan_monitor(
    monitors: &[MonitorInfo],
    stored: &PlanMonitor,
) -> Result<MonitorInfo, String> {
    monitors
        .iter()
        .find(|monitor| stored.matches(monitor))
        .cloned()
        .ok_or_else(|| {
            "O monitor aprovado do plano não está mais disponível ou mudou de posição/resolução. Gere um novo plano."
                .to_string()
        })
}

#[derive(Clone)]
struct StoredPlan {
    plan_id: u64,
    client_token: String,
    /// Original goal of this plan cycle (used to continue the cycle safely).
    goal: String,
    steps: Vec<StoredStep>,
    /// Target window identity snapshotted when the plan completed; execution
    /// is only allowed while the current external foreground target is the
    /// same window/process.
    target: Option<ExternalTarget>,
    /// Monitor whose coordinate space the plan steps use.
    monitor: PlanMonitor,
    pending_confirmation: Option<PendingConfirmation>,
}

#[derive(Clone)]
struct PendingConfirmation {
    sequence: u64,
    nonce: String,
    expires_at_ms: u64,
}

#[derive(Clone)]
struct StoredStep {
    sequence: u64,
    action: Action,
    risk: RiskLevel,
    #[allow(dead_code)]
    verdict: Verdict,
    executed: bool,
}

struct ExecutionPhaseGuard(Arc<AtomicU8>);

impl ExecutionPhaseGuard {
    fn begin_plan(execution: &ExecutionState) -> Result<Self, String> {
        match execution.phase.compare_exchange(
            PHASE_IDLE,
            PHASE_PLANNING,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => Ok(Self(execution.phase.clone())),
            Err(PHASE_PLANNING) => {
                Err("Já existe um plano em execução. Aguarde ou cancele o plano atual.".to_string())
            }
            Err(_) => Err(
                "Aguarde a execução da ação aprovada terminar antes de gerar um novo plano."
                    .to_string(),
            ),
        }
    }

    fn begin_execution(execution: &ExecutionState) -> Result<Self, String> {
        match execution.phase.compare_exchange(
            PHASE_IDLE,
            PHASE_EXECUTING,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => Ok(Self(execution.phase.clone())),
            Err(PHASE_PLANNING) => {
                Err("Aguarde o plano atual terminar antes de executar ações.".to_string())
            }
            Err(_) => Err("Já existe uma ação aprovada em execução. Aguarde terminar.".to_string()),
        }
    }
}

impl Drop for ExecutionPhaseGuard {
    fn drop(&mut self) {
        self.0.store(PHASE_IDLE, Ordering::Release);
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
    /// Title of the last external foreground window, used as the execution
    /// target hint while the user works in the app.
    target_title: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExecuteOutcome {
    plan_id: u64,
    sequence: u64,
    /// "executed" or "needs_confirmation".
    status: String,
    message: String,
    duration_ms: u64,
    target_title: Option<String>,
    input_events: usize,
    /// Backend-issued one-time nonce required on the confirming second call.
    confirmation_token: Option<String>,
}

#[derive(Debug)]
enum StepDecision {
    Ready {
        action: Action,
    },
    NeedsConfirmation {
        reason: String,
        confirmation_token: String,
    },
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

/// Monotonic millisecond clock for approval TTLs (immune to wall-clock changes).
fn monotonic_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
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
    api_key_source: &'static str,
    global_hotkey: String,
    preview_only: bool,
    execution_mode: &'static str,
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

fn stored_deepseek_key() -> Option<String> {
    WindowsSecretStore
        .get(SecretKind::DeepSeekApiKey)
        .ok()
        .flatten()
}

/// Resolve DeepSeek config from `DEEPSEEK_API_KEY` (env wins) or the OS
/// credential store, returning the config and the key source label.
fn resolve_deepseek_config() -> (DeepSeekConfig, &'static str) {
    let env_present = std::env::var("DEEPSEEK_API_KEY")
        .ok()
        .is_some_and(|value| !value.trim().is_empty());
    let stored = if env_present {
        None
    } else {
        stored_deepseek_key()
    };
    let config = DeepSeekConfig::from_env_with_stored_key(stored);
    let present = config
        .api_key
        .as_deref()
        .is_some_and(|key| !key.trim().is_empty());
    let source = if !present {
        "missing"
    } else if env_present {
        "env"
    } else {
        "store"
    };
    (config, source)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SecretStatus {
    api_key_present: bool,
    api_key_source: &'static str,
    detail: String,
}

fn secret_status() -> SecretStatus {
    let (config, source) = resolve_deepseek_config();
    let present = config
        .api_key
        .as_deref()
        .is_some_and(|key| !key.trim().is_empty());
    let detail = match source {
        "env" => "Chave detectada em DEEPSEEK_API_KEY (o ambiente tem prioridade sobre o cofre)."
            .to_string(),
        "store" => "Chave salva no Windows Credential Manager.".to_string(),
        _ => "Nenhuma chave configurada. Salve no cofre do Windows ou defina DEEPSEEK_API_KEY."
            .to_string(),
    };
    SecretStatus {
        api_key_present: present,
        api_key_source: source,
        detail,
    }
}

/// Store the DeepSeek API key in Windows Credential Manager. The key is
/// validated, never logged, and never returned to the frontend.
#[tauri::command]
fn save_deepseek_api_key(key: String) -> Result<SecretStatus, String> {
    let normalized = validate_api_key(&key)?;
    WindowsSecretStore
        .set(SecretKind::DeepSeekApiKey, &normalized)
        .map_err(|err| format!("Falha ao salvar a chave no cofre do Windows: {err}"))?;
    Ok(secret_status())
}

#[tauri::command]
fn clear_deepseek_api_key() -> Result<SecretStatus, String> {
    WindowsSecretStore
        .delete(SecretKind::DeepSeekApiKey)
        .map_err(|err| format!("Falha ao remover a chave do cofre do Windows: {err}"))?;
    Ok(secret_status())
}

#[tauri::command]
fn get_secret_status() -> SecretStatus {
    secret_status()
}

#[tauri::command]
fn get_app_info(state: State<AppState>) -> AppInfo {
    let (config, api_key_source) = resolve_deepseek_config();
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
    let execution_mode = *state
        .execution_mode
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let preview_only = !execution_mode.can_execute();
    let hotkey_ready = *state
        .hotkey_ready
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let hotkey_error = state
        .hotkey_error
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let global_hotkey = if hotkey_ready {
        STOP_HOTKEY_LABEL.to_string()
    } else {
        hotkey_error.unwrap_or_else(|| "indisponível".to_string())
    };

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
        api_key_source,
        global_hotkey,
        preview_only,
        execution_mode: execution_mode.as_str(),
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
                label: "Execução aprovada: Drive SendInput + Background UIA",
                status: "ready",
                detail: "Drive injeta input no alvo em primeiro plano (HWND exato, WindowFromPoint, Esc 2×/troca de foco). Background usa UI Automation (Invoke/Toggle/Selection/Expand/Scroll) sem mover o mouse. Guide destaca o passo num overlay click-through sem executar nada.",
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
        .execution_mode
        .lock()
        .map(|guard| guard.is_preview())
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

fn apply_execution_mode(mode: ExecutionMode, state: &AppState) -> Result<ExecutionMode, String> {
    let execution = state.execution.clone();
    let _mode_lock = execution
        .mode_lock
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if execution.phase.load(Ordering::Acquire) == PHASE_EXECUTING {
        return Err("Aguarde a ação aprovada terminar antes de trocar o modo.".to_string());
    }
    // A mode change invalidates any pending OCM mutation approval too.
    {
        let mut pending = state
            .ocm
            .pending
            .lock()
            .map_err(|_| "Estado de confirmação OCM indisponível.".to_string())?;
        *pending = None;
    }
    // Any pending two-step confirmation belongs to the previous mode/gate
    // snapshot and must not survive a mode transition (Drive -> Guide ->
    // Drive within the nonce TTL).
    if let Ok(mut plan) = execution.last_plan.lock() {
        if let Some(plan) = plan.as_mut() {
            plan.pending_confirmation = None;
        }
    }
    {
        let mut gate = state
            .safety
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        gate.set_preview_only(!mode.can_execute());
    }
    let mut current = state
        .execution_mode
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *current = mode;
    Ok(mode)
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct OverlayAnnotation {
    /// "ring", "click_ripple" or "text".
    kind: &'static str,
    point: NormalizedPoint,
    label: Option<String>,
    text: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct OverlayPayload {
    title: String,
    sequence: u64,
    annotations: Vec<OverlayAnnotation>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct GuideOutcome {
    plan_id: u64,
    sequence: u64,
    status: &'static str,
    message: String,
    target_title: Option<String>,
    monitor_id: String,
    monitor_x: i32,
    monitor_y: i32,
    monitor_width: u32,
    monitor_height: u32,
    label: String,
}

const OVERLAY_MAX_LABEL_CHARS: usize = 96;

fn monitor_contains_point(monitor: &MonitorInfo, x: i64, y: i64) -> bool {
    if monitor.width == 0 || monitor.height == 0 {
        return false;
    }
    let left = i64::from(monitor.x);
    let top = i64::from(monitor.y);
    x >= left
        && x < left + i64::from(monitor.width)
        && y >= top
        && y < top + i64::from(monitor.height)
}

fn rect_intersection_area(bounds: (i32, i32, i32, i32), monitor: &MonitorInfo) -> i64 {
    let (left, top, right, bottom) = bounds;
    let ix1 = i64::from(left).max(i64::from(monitor.x));
    let iy1 = i64::from(top).max(i64::from(monitor.y));
    let ix2 = i64::from(right).min(i64::from(monitor.x) + i64::from(monitor.width));
    let iy2 = i64::from(bottom).min(i64::from(monitor.y) + i64::from(monitor.height));
    if ix2 <= ix1 || iy2 <= iy1 {
        0
    } else {
        (ix2 - ix1) * (iy2 - iy1)
    }
}

/// Pick the monitor containing the target window center, falling back to the
/// largest intersection, then the primary monitor.
fn select_monitor_for_target(
    monitors: &[MonitorInfo],
    bounds: Option<(i32, i32, i32, i32)>,
) -> Option<&MonitorInfo> {
    if let Some(bounds @ (left, top, right, bottom)) = bounds {
        let cx = i64::from(left) + (i64::from(right) - i64::from(left)) / 2;
        let cy = i64::from(top) + (i64::from(bottom) - i64::from(top)) / 2;
        if let Some(monitor) = monitors
            .iter()
            .find(|monitor| monitor_contains_point(monitor, cx, cy))
        {
            return Some(monitor);
        }
        if let Some(monitor) = monitors
            .iter()
            .map(|monitor| (monitor, rect_intersection_area(bounds, monitor)))
            .filter(|(_, area)| *area > 0)
            .max_by_key(|(_, area)| *area)
            .map(|(monitor, _)| monitor)
        {
            return Some(monitor);
        }
    }
    monitors
        .iter()
        .find(|monitor| monitor.primary)
        .or_else(|| monitors.first())
}

fn normalized_point_in_monitor(x_px: i64, y_px: i64, monitor: &MonitorInfo) -> NormalizedPoint {
    let width = i64::from(monitor.width.max(1));
    let height = i64::from(monitor.height.max(1));
    let x = ((x_px - i64::from(monitor.x)) * 1000 / width).clamp(0, 1000) as u16;
    let y = ((y_px - i64::from(monitor.y)) * 1000 / height).clamp(0, 1000) as u16;
    NormalizedPoint { x, y }
}

fn guide_label(sequence: u64, action: &Action) -> String {
    let detail = match action.kind {
        ActionKind::Click => "Clique".to_string(),
        ActionKind::DoubleClick => "Duplo clique".to_string(),
        ActionKind::RightClick => "Clique direito".to_string(),
        ActionKind::Move => "Mover o mouse".to_string(),
        ActionKind::Type => format!(
            "Digite: {}",
            truncate_chars(action.text.as_deref().unwrap_or(""), 48)
        ),
        ActionKind::Key => format!(
            "Tecla: {}",
            truncate_chars(action.key.as_deref().unwrap_or(""), 24)
        ),
        ActionKind::Hotkey => format!(
            "Atalho: {}",
            truncate_chars(action.key.as_deref().unwrap_or(""), 32)
        ),
        ActionKind::Scroll => format!("Scroll ({})", action.amount.unwrap_or(-3)),
        ActionKind::Wait => format!(
            "Aguardar {} ms",
            action.amount.unwrap_or(100).clamp(0, 5000)
        ),
        ActionKind::Done => "Concluir".to_string(),
        ActionKind::Ask => "Perguntar".to_string(),
    };
    truncate_chars(&format!("#{sequence} {detail}"), OVERLAY_MAX_LABEL_CHARS)
}

fn guide_annotation(
    sequence: u64,
    action: &Action,
    target_bounds: Option<(i32, i32, i32, i32)>,
    monitor: &MonitorInfo,
) -> OverlayAnnotation {
    let label = guide_label(sequence, action);
    let has_point = action.point.is_some()
        || matches!(
            action.kind,
            ActionKind::Click
                | ActionKind::DoubleClick
                | ActionKind::RightClick
                | ActionKind::Move
                | ActionKind::Scroll
        );
    let point = match action.point {
        Some(point) => point,
        None => {
            let (cx, cy) = match target_bounds {
                Some((left, top, right, bottom)) => (
                    i64::from(left) + (i64::from(right) - i64::from(left)) / 2,
                    i64::from(top) + (i64::from(bottom) - i64::from(top)) / 2,
                ),
                None => (
                    i64::from(monitor.x) + i64::from(monitor.width) / 2,
                    i64::from(monitor.y) + i64::from(monitor.height) / 2,
                ),
            };
            normalized_point_in_monitor(cx, cy, monitor)
        }
    };
    if has_point {
        OverlayAnnotation {
            kind: match action.kind {
                ActionKind::RightClick => "click_ripple",
                _ => "ring",
            },
            point,
            label: Some(label),
            text: None,
        }
    } else {
        OverlayAnnotation {
            kind: "text",
            point,
            label: None,
            text: Some(label),
        }
    }
}

fn hide_overlay_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("overlay") {
        let _ = window.emit("overlay://clear", ());
        let _ = window.hide();
    }
}

fn clear_overlay_for(execution: &ExecutionState, app: &AppHandle) {
    if let Ok(mut cached) = execution.last_overlay_payload.lock() {
        *cached = None;
    }
    hide_overlay_window(app);
}

fn clear_overlay_state(state: &AppState, app: &AppHandle) {
    clear_overlay_for(&state.execution, app);
}

#[tauri::command]
fn set_execution_mode(
    mode: String,
    app: AppHandle,
    state: State<AppState>,
) -> Result<String, String> {
    let parsed = ExecutionMode::parse(&mode)?;
    let applied = apply_execution_mode(parsed, &state)?;
    if applied != ExecutionMode::Guide {
        clear_overlay_state(&state, &app);
    }
    Ok(applied.as_str().to_string())
}

/// Compatibility alias: Preview (true) or Drive (false).
#[tauri::command]
fn set_preview_mode(enabled: bool, app: AppHandle, state: State<AppState>) -> Result<bool, String> {
    let mode = if enabled {
        ExecutionMode::Preview
    } else {
        ExecutionMode::Drive
    };
    apply_execution_mode(mode, &state)?;
    clear_overlay_state(&state, &app);
    Ok(enabled)
}

#[tauri::command]
fn hide_overlay(app: AppHandle, state: State<AppState>) -> bool {
    clear_overlay_state(&state, &app);
    true
}

#[tauri::command]
fn get_overlay_payload(state: State<AppState>) -> Option<OverlayPayload> {
    state
        .execution
        .last_overlay_payload
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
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

const OCM_MAX_ARGS: usize = 16;
const OCM_MAX_ARG_CHARS: usize = 200;
const OCM_MAX_OUTPUT_CHARS: usize = 6000;

fn validate_ocm_args(args: &[String]) -> Result<Vec<String>, String> {
    if args.is_empty() {
        return Err("Informe um comando OCM (ex.: list).".to_string());
    }
    if args.len() > OCM_MAX_ARGS {
        return Err(format!(
            "Comando OCM com argumentos demais (máximo {OCM_MAX_ARGS})."
        ));
    }
    let mut validated = Vec::with_capacity(args.len());
    for arg in args {
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            return Err("Argumento OCM vazio.".to_string());
        }
        if trimmed.chars().count() > OCM_MAX_ARG_CHARS {
            return Err(format!(
                "Argumento OCM muito longo (máximo {OCM_MAX_ARG_CHARS} caracteres)."
            ));
        }
        if trimmed.chars().any(char::is_control) {
            return Err("Argumento OCM contém caracteres de controle.".to_string());
        }
        validated.push(trimmed.to_string());
    }
    Ok(validated)
}

fn ocm_command_preview(args: &[String]) -> String {
    truncate_chars(&redact_sensitive(&args.join(" ")), 160)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct OcmCommandOutcome {
    /// "executed" or "approval_required".
    status: String,
    access: OcmAccess,
    approved: bool,
    command: String,
    message: String,
    success: bool,
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
    approval_token: Option<String>,
    expires_in_ms: Option<u64>,
}

fn ocm_outcome_from_output(
    args: &[String],
    output: OcmOutput,
    approved: bool,
) -> OcmCommandOutcome {
    let command = ocm_command_preview(args);
    let message = if output.success {
        "Comando OCM executado (saída redigida).".to_string()
    } else {
        format!("Comando OCM retornou código {:?}.", output.exit_code)
    };
    OcmCommandOutcome {
        status: "executed".to_string(),
        access: output.access,
        approved,
        command,
        message,
        success: output.success,
        exit_code: output.exit_code,
        stdout: truncate_chars(&output.stdout, OCM_MAX_OUTPUT_CHARS),
        stderr: truncate_chars(&output.stderr, OCM_MAX_OUTPUT_CHARS),
        approval_token: None,
        expires_in_ms: None,
    }
}

/// Classify and run an OCM command. Mutating commands return
/// `approval_required` with a single-use nonce bound to the exact args and a
/// short TTL; a second call with that token executes only then. Denied
/// commands (`secrets reveal`, literal value flags, unknown commands) never
/// run even with a token. The runner closure is injectable for tests.
fn execute_ocm_command_at<C, F>(
    args: Vec<String>,
    approval_token: Option<String>,
    ocm: &OcmState,
    clock: C,
    runner: F,
) -> Result<OcmCommandOutcome, String>
where
    C: FnOnce() -> u64,
    F: FnOnce(&[String], bool) -> Result<OcmOutput, OcmError>,
{
    let args = validate_ocm_args(&args)?;
    let _guard = ocm
        .lock
        .lock()
        .map_err(|_| "Estado de execução OCM indisponível.".to_string())?;
    // Sample the TTL clock only after the single-flight lock is held so a
    // queued request cannot issue or validate a token against a stale time.
    let now = clock();
    execute_ocm_command_locked(args, approval_token, ocm, now, runner)
}

#[cfg(test)]
fn execute_ocm_command<F>(
    args: Vec<String>,
    approval_token: Option<String>,
    ocm: &OcmState,
    now: u64,
    runner: F,
) -> Result<OcmCommandOutcome, String>
where
    F: FnOnce(&[String], bool) -> Result<OcmOutput, OcmError>,
{
    execute_ocm_command_at(args, approval_token, ocm, || now, runner)
}

fn execute_ocm_command_locked<F>(
    args: Vec<String>,
    approval_token: Option<String>,
    ocm: &OcmState,
    now: u64,
    runner: F,
) -> Result<OcmCommandOutcome, String>
where
    F: FnOnce(&[String], bool) -> Result<OcmOutput, OcmError>,
{
    let access = classify_args(&args);
    match access {
        OcmAccess::Denied(reason) => {
            let mut pending = ocm
                .pending
                .lock()
                .map_err(|_| "Estado de confirmação OCM indisponível.".to_string())?;
            *pending = None;
            Err(format!("Comando OCM negado pela política: {reason}"))
        }
        OcmAccess::Allow => {
            {
                let mut pending = ocm
                    .pending
                    .lock()
                    .map_err(|_| "Estado de confirmação OCM indisponível.".to_string())?;
                *pending = None;
            }
            let output =
                runner(&args, false).map_err(|err| format!("Falha ao executar OCM: {err}"))?;
            Ok(ocm_outcome_from_output(&args, output, false))
        }
        OcmAccess::RequiresApproval => {
            let provided = approval_token
                .as_deref()
                .map(str::trim)
                .filter(|token| !token.is_empty());
            if let Some(token) = provided {
                let valid = {
                    let mut pending = ocm
                        .pending
                        .lock()
                        .map_err(|_| "Estado de confirmação OCM indisponível.".to_string())?;
                    match pending.take() {
                        Some(entry) => {
                            !entry.nonce.is_empty()
                                && entry.nonce == token
                                && entry.args == args
                                && now <= entry.expires_at_ms
                        }
                        None => false,
                    }
                };
                if !valid {
                    return Err(
                        "Confirmação OCM inválida ou expirada. Clique em Executar novamente para gerar uma nova confirmação."
                            .to_string(),
                    );
                }
                let output =
                    runner(&args, true).map_err(|err| format!("Falha ao executar OCM: {err}"))?;
                return Ok(ocm_outcome_from_output(&args, output, true));
            }
            let mut random = [0u8; 16];
            getrandom::fill(&mut random)
                .map_err(|err| format!("Falha ao gerar confirmação OCM: {err}"))?;
            let nonce: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
            {
                let mut pending = ocm
                    .pending
                    .lock()
                    .map_err(|_| "Estado de confirmação OCM indisponível.".to_string())?;
                *pending = Some(PendingOcmApproval {
                    args: args.clone(),
                    nonce: nonce.clone(),
                    expires_at_ms: now.saturating_add(OCM_APPROVAL_TTL_MS),
                });
            }
            let command = ocm_command_preview(&args);
            Ok(OcmCommandOutcome {
                status: "approval_required".to_string(),
                access,
                approved: false,
                command: command.clone(),
                message: format!(
                    "`{command}` altera configuração do OCM e exige aprovação explícita. Clique novamente em até {}s para confirmar.",
                    OCM_APPROVAL_TTL_MS / 1000
                ),
                success: false,
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                approval_token: Some(nonce),
                expires_in_ms: Some(OCM_APPROVAL_TTL_MS),
            })
        }
    }
}

#[tauri::command]
async fn run_ocm_command(
    args: Vec<String>,
    approval_token: Option<String>,
    webview: tauri::Webview,
    state: State<'_, AppState>,
) -> Result<OcmCommandOutcome, String> {
    if webview.label() != "main" {
        return Err(
            "Comandos OCM só podem ser iniciados pela janela principal do MultiDive.".to_string(),
        );
    }
    let ocm = state.ocm.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let bridge = OcmBridge::from_env();
        execute_ocm_command_at(
            args,
            approval_token,
            &ocm,
            monotonic_ms,
            |args, approved| bridge.run_with_approval(args, approved),
        )
    })
    .await
    .map_err(|err| format!("Tarefa OCM falhou: {err}"))?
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
    state: State<'_, AppState>,
) -> Result<CapturePreview, String> {
    if is_private_mode(&state) {
        return Err("Modo privado ativo: captura de tela bloqueada.".to_string());
    }
    capture_screen_preview_impl(monitor_id, max_edge, quality).await
}

async fn capture_screen_preview_impl(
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
    if is_private_mode(&state) {
        return Err("Modo privado ativo: percepção contínua bloqueada.".to_string());
    }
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
            // Frames stay in memory only: release the cached frame as soon as
            // a capture session ends so a stopped session cannot feed a later
            // cloud plan request.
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

fn include_plan_screenshot(include: Option<bool>) -> bool {
    include.unwrap_or(false)
}

const MAX_CYCLE_HISTORY_STEPS: usize = 24;

fn action_history_summary(action: &Action) -> String {
    let point = action
        .point
        .map(|p| format!(" at ({},{})", p.x, p.y))
        .unwrap_or_default();
    let detail = match action.kind {
        ActionKind::Click
        | ActionKind::DoubleClick
        | ActionKind::RightClick
        | ActionKind::Move
        | ActionKind::Scroll => action.kind.as_str().to_string(),
        ActionKind::Type => format!(
            "type \"{}\"",
            truncate_chars(action.text.as_deref().unwrap_or(""), 80)
        ),
        ActionKind::Key => format!(
            "key \"{}\"",
            truncate_chars(action.key.as_deref().unwrap_or(""), 40)
        ),
        ActionKind::Hotkey => format!(
            "hotkey \"{}\"",
            truncate_chars(action.key.as_deref().unwrap_or(""), 40)
        ),
        ActionKind::Wait => format!("wait {} ms", action.amount.unwrap_or(100).clamp(0, 5000)),
        ActionKind::Done => "done".to_string(),
        ActionKind::Ask => "ask".to_string(),
    };
    truncate_chars(&format!("{detail}{point}"), 160)
}

/// Build the bounded conversation history for a replanning cycle: only
/// already-executed steps are listed so the model continues instead of
/// repeating approved actions.
fn plan_cycle_history(plan: &StoredPlan) -> Vec<ChatMessage> {
    let executed: Vec<String> = plan
        .steps
        .iter()
        .filter(|step| step.executed)
        .take(MAX_CYCLE_HISTORY_STEPS)
        .map(|step| {
            format!(
                "#{} {}",
                step.sequence,
                action_history_summary(&step.action)
            )
        })
        .collect();
    if executed.is_empty() {
        return Vec::new();
    }
    vec![
        ChatMessage::user_text(format!(
            "Previous cycle for this same goal already executed these approved steps:\n{}\nDo not repeat them. The next screenshot is fresh; plan the next 1-4 steps needed to continue the goal, or emit done/ask.",
            executed.join("\n")
        )),
        ChatMessage::assistant_text(
            "Understood. I will inspect the fresh screen and continue from the executed steps without repeating them.",
        ),
    ]
}

/// Validate a `continue_cycle` request before clearing the previous plan.
fn continue_cycle_history(
    plan: Option<&StoredPlan>,
    goal: &str,
    include_screenshot: bool,
) -> Result<Vec<ChatMessage>, String> {
    let Some(plan) = plan else {
        return Err(
            "Nenhum plano concluído disponível para continuar o ciclo. Gere um plano primeiro."
                .to_string(),
        );
    };
    if plan.goal.trim() != goal.trim() {
        return Err(
            "O objetivo mudou desde o último plano. Gere um novo plano para o novo objetivo."
                .to_string(),
        );
    }
    if !include_screenshot {
        return Err(
            "Para continuar o ciclo é necessário anexar um frame novo da tela: ative 'Anexar frame da tela (opt-in)' e tente novamente."
                .to_string(),
        );
    }
    let history = plan_cycle_history(plan);
    if history.is_empty() {
        return Err(
            "Nenhum passo foi executado no último plano ainda. Execute ao menos um passo aprovado antes de continuar o ciclo."
                .to_string(),
        );
    }
    Ok(history)
}

/// Capture a fresh frame only when the caller explicitly opts in. Frames from
/// perception are never reused across requests or kept for later uploads.
fn acquire_plan_screenshot(include: bool, monitor_id: Option<&str>) -> Option<Vec<u8>> {
    if !include {
        return None;
    }
    let mut capture = WindowsCapture::new();
    let config = CaptureConfig {
        max_edge: 1280,
        jpeg_quality: 78,
        monitor_id: monitor_id.map(str::to_string),
        ..CaptureConfig::default()
    };
    capture
        .capture_encoded(monitor_id, &config)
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
        target_title: None,
    }
}

struct WindowRevealGuard(Option<tauri::WebviewWindow>);

impl WindowRevealGuard {
    fn hide(window: Option<tauri::WebviewWindow>) -> Self {
        if let Some(window) = &window {
            let _ = window.hide();
        }
        Self(window)
    }

    fn reveal(&mut self) {
        if let Some(window) = self.0.take() {
            let _ = window.show();
            let _ = window.set_focus();
        }
    }
}

impl Drop for WindowRevealGuard {
    fn drop(&mut self) {
        self.reveal();
    }
}

fn prepare_step_for_execution(
    plan_id: u64,
    plan: &mut StoredPlan,
    client_token: Option<&str>,
    sequence: u64,
    confirm_risk: bool,
    confirmation_token: Option<&str>,
    gate: &SafetyGate,
) -> Result<StepDecision, String> {
    if plan.plan_id != plan_id {
        return Err(
            "Este plano não é mais o plano atual. Gere um novo plano antes de executar."
                .to_string(),
        );
    }
    if let Some(token) = client_token
        .map(str::trim)
        .filter(|token| !token.is_empty())
    {
        if token != plan.client_token {
            return Err("Token do plano não corresponde ao plano atual.".to_string());
        }
    }
    if gate.config().preview_only {
        return Err(
            "Modo Preview ativo: ative o modo Drive antes de executar ações no desktop."
                .to_string(),
        );
    }
    if let Some(pending) = &plan.pending_confirmation {
        if pending.sequence != sequence || pending.expires_at_ms <= now_ms() {
            plan.pending_confirmation = None;
        }
    }
    let action = {
        let Some(step) = plan.steps.iter().find(|step| step.sequence == sequence) else {
            return Err(format!("Passo {sequence} não encontrado no plano atual."));
        };
        if step.executed {
            return Err(
                "Este passo já foi executado. Gere um novo plano para repetir.".to_string(),
            );
        }
        if matches!(step.action.kind, ActionKind::Done | ActionKind::Ask) {
            return Err("Este passo finaliza o plano e não injeta input no desktop.".to_string());
        }
        if step.risk == RiskLevel::Blocked {
            return Err("Ação bloqueada pela política nunca é executada.".to_string());
        }
        step.action.clone()
    };
    let evaluation = gate.evaluate(&action);
    if evaluation.risk == RiskLevel::Blocked {
        return Err("Ação bloqueada pela política nunca é executada.".to_string());
    }
    match evaluation.verdict {
        Verdict::Block { reason } => Err(format!("Ação bloqueada pela política: {reason}")),
        Verdict::Confirm { reason } => {
            if confirm_risk {
                let provided = confirmation_token
                    .map(str::trim)
                    .filter(|token| !token.is_empty());
                let valid = plan.pending_confirmation.as_ref().is_some_and(|pending| {
                    pending.sequence == sequence && Some(pending.nonce.as_str()) == provided
                });
                if !valid {
                    // Any failed confirmation attempt invalidates the pending
                    // nonce, forcing a fresh two-click confirmation.
                    plan.pending_confirmation = None;
                    return Err(
                        "Confirmação em duas etapas inválida ou expirada. Clique em Executar novamente para gerar uma nova confirmação."
                            .to_string(),
                    );
                }
                plan.pending_confirmation = None;
                Ok(StepDecision::Ready { action })
            } else {
                let issued = now_ms();
                let mut random = [0u8; 16];
                getrandom::fill(&mut random).map_err(|err| {
                    format!("Falha ao gerar confirmação segura para este passo: {err}")
                })?;
                let nonce: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
                plan.pending_confirmation = Some(PendingConfirmation {
                    sequence,
                    nonce: nonce.clone(),
                    expires_at_ms: issued.saturating_add(5_000),
                });
                Ok(StepDecision::NeedsConfirmation {
                    reason,
                    confirmation_token: nonce,
                })
            }
        }
        Verdict::Allow => {
            plan.pending_confirmation = None;
            Ok(StepDecision::Ready { action })
        }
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
    continue_cycle: Option<bool>,
    client_token: Option<String>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<PlanOutcome, String> {
    let started = Instant::now();
    if is_private_mode(&state) {
        return Err(
            "Modo privado ativo: planejamento bloqueado. Desative o modo privado para gerar planos."
                .to_string(),
        );
    }
    let goal = validate_plan_goal(&goal)?;
    let execution = state.execution.clone();
    let (config, _) = resolve_deepseek_config();
    config.validate().map_err(map_provider_config_error)?;
    let history = if continue_cycle.unwrap_or(false) {
        let last_plan = execution
            .last_plan
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        continue_cycle_history(
            last_plan.as_ref(),
            &goal,
            include_plan_screenshot(include_screenshot),
        )?
    } else {
        Vec::new()
    };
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
    let phase_guard = ExecutionPhaseGuard::begin_plan(&execution)?;
    let plan_id = registration.plan_id;
    let cancel = registration.cancel.clone();
    let client_token = normalize_client_token(client_token, plan_id);
    // A new plan invalidates any previously completed plan's execution slot.
    {
        let mut last_plan = execution
            .last_plan
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *last_plan = None;
    }
    clear_overlay_state(&state, &app);

    if cancel.load(Ordering::Relaxed) {
        drop(registration);
        return Ok(cancelled_plan_outcome(plan_id, &config.model, started));
    }

    let target_at_plan_start = execution
        .last_target
        .lock()
        .ok()
        .and_then(|guard| guard.clone());
    let include = include_plan_screenshot(include_screenshot);
    let mut reveal_guard = if include {
        Some(WindowRevealGuard::hide(app.get_webview_window("main")))
    } else {
        None
    };
    let cancel_capture = cancel.clone();
    let execution_capture = execution.clone();
    let fallback_target = target_at_plan_start.clone();
    let (screenshot, observed_target, plan_monitor) =
        tauri::async_runtime::spawn_blocking(move || {
            if cancel_capture.load(Ordering::Relaxed) {
                return (None, None, None);
            }
            let mut observed_target: Option<ExternalTarget> = None;
            if include {
                // Hide our window while capturing so the attached screenshot shows
                // the previous external target instead of the MultiDive UI. Also
                // capture the revealed target as the approved execution target.
                for _ in 0..12 {
                    if cancel_capture.load(Ordering::Relaxed) {
                        return (None, None, None);
                    }
                    std::thread::sleep(Duration::from_millis(20));
                    if let Some(target) = mda_win::input::external_foreground_target() {
                        if let Ok(mut slot) = execution_capture.last_target.lock() {
                            *slot = Some(target.clone());
                        }
                        observed_target = Some(target);
                        std::thread::sleep(Duration::from_millis(40));
                        break;
                    }
                }
            }
            let monitor_target = observed_target.clone().or(fallback_target);
            let target_bounds = monitor_target.as_ref().map(|target| target.bounds());
            let monitors = WindowsCapture::new().list_monitors().unwrap_or_default();
            let plan_monitor =
                select_monitor_for_target(&monitors, target_bounds).map(PlanMonitor::from_info);
            let shot =
                acquire_plan_screenshot(include, plan_monitor.as_ref().map(|m| m.id.as_str()));
            if cancel_capture.load(Ordering::Relaxed) {
                (None, None, None)
            } else {
                (shot, observed_target, plan_monitor)
            }
        })
        .await
        .map_err(|err| format!("plan capture task failed: {err}"))?;
    if let Some(guard) = reveal_guard.as_mut() {
        guard.reveal();
    }
    let plan_target = observed_target.or(target_at_plan_start);

    if cancel.load(Ordering::Relaxed) {
        drop(registration);
        return Ok(cancelled_plan_outcome(plan_id, &config.model, started));
    }
    let plan_monitor =
        plan_monitor.ok_or_else(|| "Nenhum monitor disponível para gerar o plano.".to_string())?;

    let messages = build_dry_run_messages(&goal, screenshot.as_deref(), &history)
        .map_err(map_session_error)?;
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
        let result = run_dry_run_messages(
            &mut transport,
            &config_session,
            &messages_session,
            classification_policy,
            &DryRunOptions::default(),
            &mut on_step,
        );
        // Return the guards so the command keeps the single-flight slot and
        // planning phase reserved through plan storage/outcome construction.
        (result, registration, phase_guard)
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

    let (session_result, _registration_guard, _phase_guard) = session_task
        .await
        .map_err(|err| format!("dry-run session task failed: {err}"))?;
    let duration_ms = started.elapsed().as_millis() as u64;
    let cancelled = cancel.load(Ordering::Relaxed);
    match session_result {
        Ok(report) => {
            let cancelled_before_response = cancelled && report.chunks == 0;
            let target_snapshot = plan_target;
            let target_title = target_snapshot
                .as_ref()
                .map(|target| target.title().to_string());
            if !cancelled && !report.steps.is_empty() {
                let stored = StoredPlan {
                    plan_id,
                    client_token: client_token.clone(),
                    goal: goal.clone(),
                    steps: report
                        .steps
                        .iter()
                        .map(|step| StoredStep {
                            sequence: step.sequence,
                            action: step.action.clone(),
                            risk: step.risk,
                            verdict: step.verdict.clone(),
                            executed: false,
                        })
                        .collect(),
                    target: target_snapshot,
                    monitor: plan_monitor,
                    pending_confirmation: None,
                };
                if let Ok(mut slot) = execution.last_plan.lock() {
                    *slot = Some(stored);
                }
                if let Ok(mut cache) = execution.last_uia_snapshot.lock() {
                    *cache = None;
                }
            }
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
                target_title,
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

#[tauri::command]
async fn get_uia_snapshot(
    refresh: Option<bool>,
    state: State<'_, AppState>,
) -> Result<AccessibilitySnapshot, String> {
    if is_private_mode(&state) {
        return Err("Modo privado ativo: leitura de acessibilidade bloqueada.".to_string());
    }
    let execution = state.execution.clone();
    let current_target = execution
        .last_target
        .lock()
        .ok()
        .and_then(|guard| guard.clone());
    if !refresh.unwrap_or(false) {
        if let Some(current) = &current_target {
            if current.handle_is_valid() {
                if let Ok(cache) = execution.last_uia_snapshot.lock() {
                    if let Some((cached_target, cached)) = cache.clone() {
                        if current.same_window(&cached_target) {
                            return Ok(cached);
                        }
                    }
                }
            }
        }
        if let Ok(mut cache) = execution.last_uia_snapshot.lock() {
            *cache = None;
        }
    }
    let target = current_target.ok_or_else(|| {
        "Nenhuma janela externa em foco registrada como alvo. Alt-tabe para a janela alvo, volte ao app e tente novamente."
            .to_string()
    })?;
    let target_for_snapshot = target.clone();
    let snapshot_result =
        tauri::async_runtime::spawn_blocking(move || snapshot_target(&target_for_snapshot, 4, 80))
            .await
            .map_err(|err| format!("Tarefa de acessibilidade falhou: {err}"))?;
    match snapshot_result {
        Ok(snapshot) => {
            let still_current = execution
                .last_target
                .lock()
                .ok()
                .and_then(|guard| guard.clone())
                .is_some_and(|current| current.same_window(&target));
            if still_current {
                if let Ok(mut cache) = execution.last_uia_snapshot.lock() {
                    *cache = Some((target, snapshot.clone()));
                }
            }
            Ok(snapshot)
        }
        Err(err) => {
            if let Ok(mut cache) = execution.last_uia_snapshot.lock() {
                *cache = None;
            }
            Err(match err {
                InputError::UiAutomation(reason) => format!("UI Automation: {reason}"),
                other => other.to_string(),
            })
        }
    }
}

fn guide_step_action(
    plan: &StoredPlan,
    plan_id: u64,
    token: &str,
    sequence: u64,
) -> Result<Action, String> {
    if plan.plan_id != plan_id || plan.client_token != token {
        return Err(
            "Plano ou token de correlação não corresponde ao último plano concluído. Gere um novo plano."
                .to_string(),
        );
    }
    let Some(step) = plan.steps.iter().find(|step| step.sequence == sequence) else {
        return Err(format!("Passo {sequence} não existe no plano atual."));
    };
    if step.executed {
        return Err(format!(
            "Passo {sequence} já foi executado e não é destacado no Guide."
        ));
    }
    if step.risk == RiskLevel::Blocked || matches!(step.verdict, Verdict::Block { .. }) {
        return Err(format!(
            "Passo {sequence} está bloqueado e não pode ser destacado no Guide."
        ));
    }
    if matches!(step.action.kind, ActionKind::Done | ActionKind::Ask) {
        return Err("Passos `done`/`ask` não têm alvo para destacar no overlay.".to_string());
    }
    Ok(step.action.clone())
}

/// Guide is bound to the target approved when the plan completed; the current
/// foreground target must still be the exact same window (handle + PID + bounds).
fn guide_target_matches(
    approved: Option<&ExternalTarget>,
    current: Option<&ExternalTarget>,
) -> bool {
    matches!(
        (approved, current),
        (Some(approved), Some(current)) if current.same_window(approved)
    )
}

fn show_step_overlay(
    app: &AppHandle,
    state: &AppState,
    plan_id: u64,
    sequence: u64,
    client_token: Option<String>,
    require_guide: bool,
) -> Result<GuideOutcome, String> {
    if is_private_mode(state) {
        return Err("Modo privado ativo: overlay bloqueado.".to_string());
    }
    let execution = state.execution.clone();
    let _mode_lock = execution
        .mode_lock
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mode = *state
        .execution_mode
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if require_guide && mode != ExecutionMode::Guide {
        return Err(
            "Modo Guide não está ativo: ative Guide para destacar passos no overlay.".to_string(),
        );
    }
    let _phase_guard = ExecutionPhaseGuard::begin_execution(&execution)?;
    let Some(token) = client_token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty())
    else {
        return Err("Token de correlação do plano ausente. Gere um novo plano.".to_string());
    };
    let (action, approved_target, plan_monitor) = {
        let last_plan = execution
            .last_plan
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(plan) = last_plan.as_ref() else {
            return Err(
                "Nenhum plano concluído disponível para o Guide. Gere um plano primeiro."
                    .to_string(),
            );
        };
        let action = guide_step_action(plan, plan_id, token, sequence)?;
        let Some(target) = plan.target.clone() else {
            return Err(
                "O plano não tem janela alvo aprovada para o Guide. Gere um novo plano com a janela alvo em foco."
                    .to_string(),
            );
        };
        (action, target, plan.monitor.clone())
    };
    let target = execution
        .last_target
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
        .filter(|target| {
            target.handle_is_valid()
                && guide_target_matches(Some(&approved_target), Some(target))
        })
        .ok_or_else(|| {
            "A janela alvo mudou desde o plano aprovado. Gere um novo plano com a janela correta em foco."
                .to_string()
        })?;
    let target_bounds = Some(target.bounds());
    let target_title = Some(target.title().to_string());
    let monitors = WindowsCapture::new()
        .list_monitors()
        .map_err(|err| format!("Falha ao listar monitores para o overlay: {err}"))?;
    // Planner coordinates are normalized against the monitor stored with the
    // plan (the target's monitor when the plan was generated).
    let monitor = resolve_plan_monitor(&monitors, &plan_monitor)?;
    let annotation = guide_annotation(sequence, &action, target_bounds, &monitor);
    let label = annotation
        .label
        .clone()
        .or_else(|| annotation.text.clone())
        .unwrap_or_default();
    let payload = OverlayPayload {
        title: target_title
            .clone()
            .unwrap_or_else(|| "MultiDive Guide".to_string()),
        sequence,
        annotations: vec![annotation],
    };
    let overlay = match app.get_webview_window("overlay") {
        Some(overlay) => overlay,
        None => {
            clear_overlay_state(state, app);
            return Err("Janela de overlay indisponível no app.".to_string());
        }
    };
    let apply_result = (|| -> Result<(), String> {
        overlay
            .set_ignore_cursor_events(true)
            .map_err(|err| format!("Overlay não pôde ficar click-through: {err}"))?;
        overlay
            .set_position(tauri::Position::Physical(tauri::PhysicalPosition::new(
                monitor.x, monitor.y,
            )))
            .map_err(|err| format!("Falha ao posicionar o overlay: {err}"))?;
        overlay
            .set_size(tauri::Size::Physical(tauri::PhysicalSize::new(
                monitor.width.max(1),
                monitor.height.max(1),
            )))
            .map_err(|err| format!("Falha ao redimensionar o overlay: {err}"))?;
        overlay
            .set_always_on_top(true)
            .map_err(|err| format!("Falha ao fixar o overlay no topo: {err}"))?;
        let _ = overlay.set_focusable(false);
        overlay
            .show()
            .map_err(|err| format!("Falha ao mostrar o overlay: {err}"))?;
        Ok(())
    })();
    if let Err(err) = apply_result {
        clear_overlay_state(state, app);
        return Err(err);
    }
    if let Err(err) = overlay.emit("overlay://annotations", payload.clone()) {
        clear_overlay_state(state, app);
        return Err(format!("Falha ao enviar anotação ao overlay: {err}"));
    }
    let still_current = execution
        .last_target
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
        .is_some_and(|current| {
            current.handle_is_valid()
                && guide_target_matches(Some(&approved_target), Some(&current))
        });
    if !still_current {
        clear_overlay_state(state, app);
        return Err(
            "A janela alvo mudou durante o destaque do Guide. Gere um novo plano com a janela correta em foco."
                .to_string(),
        );
    }
    if let Ok(mut cached) = execution.last_overlay_payload.lock() {
        *cached = Some(payload);
    }
    let monitor_id = monitor.id.clone();
    let monitor_x = monitor.x;
    let monitor_y = monitor.y;
    let monitor_width = monitor.width;
    let monitor_height = monitor.height;
    let (status, verb) = if require_guide {
        ("shown", "destacado no overlay")
    } else {
        ("previewed", "pré-visualizado no overlay")
    };
    Ok(GuideOutcome {
        plan_id,
        sequence,
        status,
        message: format!(
            "Passo {sequence} {verb} ({monitor_id}, {monitor_width}×{monitor_height}). Nada foi executado."
        ),
        target_title,
        monitor_id,
        monitor_x,
        monitor_y,
        monitor_width,
        monitor_height,
        label,
    })
}

/// Highlight one step of the last completed plan on the native click-through
/// overlay in Guide mode. Never injects input or executes the step.
#[tauri::command]
fn show_guide_step(
    plan_id: u64,
    sequence: u64,
    client_token: Option<String>,
    app: AppHandle,
    state: State<AppState>,
) -> Result<GuideOutcome, String> {
    show_step_overlay(&app, &state, plan_id, sequence, client_token, true)
}

/// Preview one step on the overlay from any mode (including Preview) without
/// executing or injecting anything. Used by the "Pré-visualizar" button.
#[tauri::command]
fn preview_plan_step(
    plan_id: u64,
    sequence: u64,
    client_token: Option<String>,
    app: AppHandle,
    state: State<AppState>,
) -> Result<GuideOutcome, String> {
    show_step_overlay(&app, &state, plan_id, sequence, client_token, false)
}

/// Execute one explicitly approved step from the last completed dry-run plan
/// in Drive mode. Blocked steps never run; sensitive/destructive/sensitive
/// steps require `confirm_risk=true` (second confirmation). The target is the
/// last external foreground window, re-activated and validated by the input
/// executor; Esc twice or a foreground takeover interrupts.
#[tauri::command]
async fn execute_plan_step(
    plan_id: u64,
    sequence: u64,
    client_token: Option<String>,
    confirm_risk: Option<bool>,
    confirmation_token: Option<String>,
    state: State<'_, AppState>,
) -> Result<ExecuteOutcome, String> {
    let started = Instant::now();
    if is_private_mode(&state) {
        return Err(
            "Modo privado ativo: execução bloqueada. Desative o modo privado primeiro.".to_string(),
        );
    }
    let execution = state.execution.clone();
    // Reserve the execution phase and snapshot the mode/gate under the same
    // lock used by `set_preview_mode`, so a Preview switch cannot interleave.
    let (phase_guard, gate, mode) = {
        let _mode = execution
            .mode_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let phase_guard = ExecutionPhaseGuard::begin_execution(&execution)?;
        let mode = *state
            .execution_mode
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !mode.can_execute() {
            return Err(match mode {
                ExecutionMode::Guide => "Modo Guide apenas destaca o passo no overlay: nada é executado. Ative Background ou Drive para executar.".to_string(),
                _ => "Modo Preview ativo: ative Background ou Drive antes de executar ações.".to_string(),
            });
        }
        let policy = state
            .safety
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .config()
            .clone();
        (phase_guard, SafetyGate::new(policy), mode)
    };
    let Some(token) = client_token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty())
    else {
        return Err("Token de correlação do plano ausente. Gere um novo plano.".to_string());
    };

    let (decision, approved_target, plan_monitor) = {
        let mut last_plan = execution
            .last_plan
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(plan) = last_plan.as_mut() else {
            return Err(
                "Nenhum plano concluído disponível para execução. Gere um plano primeiro."
                    .to_string(),
            );
        };
        let approved_target = plan.target.clone();
        let plan_monitor = plan.monitor.clone();
        let decision = prepare_step_for_execution(
            plan_id,
            plan,
            Some(token),
            sequence,
            confirm_risk.unwrap_or(false),
            confirmation_token.as_deref(),
            &gate,
        )?;
        (decision, approved_target, plan_monitor)
    };

    let approved_target = approved_target.ok_or_else(|| {
        "O plano não tem uma janela alvo aprovada. Gere um novo plano com a janela alvo em foco."
            .to_string()
    })?;
    let target = execution
        .last_target
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
        .ok_or_else(|| {
            "Nenhuma janela externa em foco registrada como alvo. Alt-tabe para a janela alvo, volte ao app e tente novamente."
                .to_string()
        })?;
    if !approved_target.same_window(&target) {
        return Err(
            "A janela alvo mudou desde o plano aprovado. Gere um novo plano com a janela correta em foco."
                .to_string(),
        );
    }
    let target_title = Some(target.title().to_string());

    let action = match decision {
        StepDecision::Ready { action } => action,
        StepDecision::NeedsConfirmation {
            reason,
            confirmation_token,
        } => {
            return Ok(ExecuteOutcome {
                plan_id,
                sequence,
                status: "needs_confirmation".to_string(),
                message: reason,
                duration_ms: started.elapsed().as_millis() as u64,
                target_title,
                input_events: 0,
                confirmation_token: Some(confirmation_token),
            });
        }
    };

    let capture = WindowsCapture::new();
    let monitors = capture
        .list_monitors()
        .map_err(|err| format!("Falha ao listar monitores: {err}"))?;
    // Same monitor coordinate space that was stored with the dry-run plan.
    let monitor = resolve_plan_monitor(&monitors, &plan_monitor)?;

    let action_worker = action.clone();
    let target_worker = target.clone();
    let (result, _phase_guard) = tauri::async_runtime::spawn_blocking(move || {
        // The phase guard travels with the worker so dropping the command
        // future cannot free the execution slot while input is still injected.
        let result = match mode {
            ExecutionMode::Background => {
                execute_action_background(&action_worker, &target_worker, &monitor)
            }
            ExecutionMode::Drive => execute_action(&action_worker, &target_worker, &monitor),
            ExecutionMode::Guide | ExecutionMode::Preview => Err(InputError::InvalidAction(
                "Este modo não executa ações.".to_string(),
            )),
        };
        (result, phase_guard)
    })
    .await
    .map_err(|err| format!("Tarefa de execução falhou: {err}"))?;
    let duration_ms = started.elapsed().as_millis() as u64;

    match result {
        Ok(report) => {
            let mut marked = false;
            if let Ok(mut last_plan) = execution.last_plan.lock() {
                if let Some(plan) = last_plan.as_mut() {
                    if plan.plan_id == plan_id {
                        if let Some(step) =
                            plan.steps.iter_mut().find(|step| step.sequence == sequence)
                        {
                            if step.action == action {
                                step.executed = true;
                                marked = true;
                            }
                        }
                    }
                }
            }
            if !marked {
                return Err(
                    "Execução concluída, mas o plano foi alterado antes do registro; gere um novo plano."
                        .to_string(),
                );
            }
            let mode_label = match mode {
                ExecutionMode::Background => "em Background (UI Automation)",
                ExecutionMode::Drive => "em Drive (SendInput)",
                ExecutionMode::Guide => "em Guide",
                ExecutionMode::Preview => "em Preview",
            };
            Ok(ExecuteOutcome {
                plan_id,
                sequence,
                status: "executed".to_string(),
                message: format!(
                    "Passo {sequence} executado {mode_label} no alvo \"{}\".",
                    target.title()
                ),
                duration_ms,
                target_title,
                input_events: report.input_events,
                confirmation_token: None,
            })
        }
        Err(err) => Err(match err {
            InputError::Unsupported => "Execução real só está disponível no Windows.".to_string(),
            InputError::InvalidAction(reason) => {
                format!("Ação inválida para execução: {reason}")
            }
            InputError::TargetUnavailable(reason) => {
                format!("Não foi possível ativar a janela alvo: {reason}")
            }
            InputError::UserInterrupt(reason) => {
                format!("Execução interrompida pelo usuário: {reason}")
            }
            InputError::TargetChanged(reason) => {
                format!("Execução interrompida: a janela alvo mudou (foco, posição ou tamanho) ({reason})")
            }
            InputError::Injection(reason) => format!("Falha ao injetar input: {reason}"),
            InputError::UnsupportedKey(reason) => {
                format!("Tecla ou atalho não suportado: {reason}")
            }
            InputError::UiAutomation(reason) => {
                format!("UI Automation falhou: {reason}")
            }
        }),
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
    let state = AppState::default();
    tauri::Builder::default()
        .manage(state)
        .setup(|app| {
            let tracker_state = app.state::<AppState>().execution.clone();
            let tracker_privacy = app.state::<AppState>().privacy.clone();
            let app_handle = app.handle().clone();
            // Track the last external foreground window (not this app) for the
            // approved-action target hint, executor and Guide overlay. Target
            // changes/closure also invalidate caches and hide stale overlays.
            // Private mode and excluded apps suppress the target entirely.
            let _ = std::thread::Builder::new()
                .name("mda-foreground".to_string())
                .spawn(move || loop {
                    std::thread::sleep(Duration::from_millis(120));
                    let raw_observed = external_foreground_target();
                    let private = *tracker_privacy
                        .private_mode
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let excluded = tracker_privacy
                        .excluded_processes
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .clone();
                    let blocked = private
                        || raw_observed
                            .as_ref()
                            .is_some_and(|target| target_is_excluded(target, &excluded));
                    let observed = if blocked { None } else { raw_observed };
                    let mut invalidate = false;
                    // Serialize target updates and payload/cache invalidation with
                    // show_guide_step (which holds mode_lock across show/emit).
                    // Window APIs are only called after mode_lock is released so
                    // a main-thread command can never deadlock against the tracker.
                    {
                        let _mode_guard = tracker_state
                            .mode_lock
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if let Ok(mut guard) = tracker_state.last_target.lock() {
                            if blocked {
                                if guard.is_some() {
                                    *guard = None;
                                    invalidate = true;
                                }
                            } else if let Some(target) = observed {
                                let changed = guard
                                    .as_ref()
                                    .is_none_or(|previous| !previous.same_window(&target));
                                *guard = Some(target);
                                invalidate = changed;
                            } else if guard
                                .as_ref()
                                .is_some_and(|previous| !previous.handle_is_valid())
                            {
                                *guard = None;
                                invalidate = true;
                            }
                        }
                        if invalidate {
                            if let Ok(mut cache) = tracker_state.last_uia_snapshot.lock() {
                                *cache = None;
                            }
                            if let Ok(mut cached) = tracker_state.last_overlay_payload.lock() {
                                *cached = None;
                            }
                        }
                    }
                    if invalidate {
                        hide_overlay_window(&app_handle);
                    }
                });
            let hotkey_app = app.handle().clone();
            match register_global_stop_hotkey(move || {
                trigger_global_stop(&hotkey_app, STOP_HOTKEY_LABEL);
            }) {
                Ok(guard) => {
                    let state = app.state::<AppState>();
                    if let Ok(mut slot) = state.global_hotkey.lock() {
                        *slot = Some(guard);
                    };
                    if let Ok(mut ready) = state.hotkey_ready.lock() {
                        *ready = true;
                    };
                }
                Err(err) => {
                    let state = app.state::<AppState>();
                    if let Ok(mut slot) = state.hotkey_error.lock() {
                        *slot = Some(err);
                    };
                }
            }
            setup_tray(app)?;
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == "main" {
                    // Keep the agent available in the tray; Quit lives in the tray menu.
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_app_info,
            get_secret_status,
            save_deepseek_api_key,
            clear_deepseek_api_key,
            dry_run_intent,
            set_preview_mode,
            set_execution_mode,
            get_privacy_status,
            set_private_mode,
            set_excluded_apps,
            get_app_settings,
            set_auto_replan,
            hide_overlay,
            get_overlay_payload,
            get_uia_snapshot,
            show_guide_step,
            preview_plan_step,
            check_ocm,
            run_ocm_command,
            describe_action_kind,
            list_displays,
            capture_screen_preview,
            start_perception,
            stop_perception,
            get_perception_status,
            get_latest_frame,
            run_dry_run_plan,
            cancel_dry_run,
            execute_plan_step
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
        assert_eq!(
            *state.execution_mode.lock().unwrap(),
            ExecutionMode::Preview
        );
        assert!(state.safety.lock().unwrap().config().preview_only);
    }

    #[test]
    fn execution_mode_parses_and_applies_under_phase_lock() {
        assert_eq!(
            ExecutionMode::parse(" Background ").unwrap(),
            ExecutionMode::Background
        );
        assert_eq!(ExecutionMode::parse("DRIVE").unwrap(), ExecutionMode::Drive);
        assert_eq!(
            ExecutionMode::parse(" Guide ").unwrap(),
            ExecutionMode::Guide
        );
        assert!(ExecutionMode::parse("bogus").is_err());
        let state = AppState::default();
        let running = ExecutionPhaseGuard::begin_execution(&state.execution).unwrap();
        assert!(apply_execution_mode(ExecutionMode::Drive, &state).is_err());
        drop(running);
        assert_eq!(
            apply_execution_mode(ExecutionMode::Background, &state).unwrap(),
            ExecutionMode::Background
        );
        assert!(!state.safety.lock().unwrap().config().preview_only);
        assert_eq!(
            *state.execution_mode.lock().unwrap(),
            ExecutionMode::Background
        );
        assert_eq!(
            apply_execution_mode(ExecutionMode::Guide, &state).unwrap(),
            ExecutionMode::Guide
        );
        assert!(
            state.safety.lock().unwrap().config().preview_only,
            "Guide must hold actions like Preview"
        );
        assert!(!ExecutionMode::Guide.can_execute());
        assert!(!ExecutionMode::Preview.can_execute());
        assert!(ExecutionMode::Background.can_execute());
        assert!(ExecutionMode::Drive.can_execute());
        apply_execution_mode(ExecutionMode::Preview, &state).unwrap();
        assert!(state.safety.lock().unwrap().config().preview_only);
        assert_eq!(
            *state.execution_mode.lock().unwrap(),
            ExecutionMode::Preview
        );
    }

    fn test_monitor(
        id: &str,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        primary: bool,
    ) -> MonitorInfo {
        MonitorInfo {
            id: id.to_string(),
            name: None,
            x,
            y,
            width,
            height,
            scale_factor: 1.0,
            primary,
        }
    }

    #[test]
    fn privacy_exclusions_normalize_and_match_process_names() {
        let normalized = normalize_excluded_apps(&[
            "  Notepad.exe ".to_string(),
            "notepad".to_string(),
            "BankingApp.EXE".to_string(),
            String::new(),
        ])
        .unwrap();
        assert_eq!(normalized, vec!["notepad.exe", "bankingapp.exe"]);
        assert!(app_name_matches("notepad", "notepad.exe"));
        assert!(app_name_matches("notepad.exe", "notepad"));
        assert!(app_name_matches("notepad.exe", "NOTEPAD.EXE"));
        assert!(!app_name_matches("notepad.exe", "notepad2.exe"));

        let target = ExternalTarget::for_test_with_process(1, 42, "Doc", "notepad.exe");
        assert!(target_is_excluded(&target, &normalized));
        let other = ExternalTarget::for_test_with_process(1, 42, "Doc", "code.exe");
        assert!(!target_is_excluded(&other, &normalized));

        for bad in [
            vec!["C:\\Windows\\notepad.exe".to_string()],
            vec!["/usr/bin/app".to_string()],
            vec!["bad\nname".to_string()],
        ] {
            assert!(
                normalize_excluded_apps(&bad).is_err(),
                "expected error for {bad:?}"
            );
        }
        let too_long = vec!["a".repeat(MAX_EXCLUDED_APP_CHARS + 1)];
        assert!(normalize_excluded_apps(&too_long).is_err());
        let too_many: Vec<String> = (0..=MAX_EXCLUDED_APPS)
            .map(|i| format!("app{i}.exe"))
            .collect();
        assert!(normalize_excluded_apps(&too_many).is_err());
    }

    #[test]
    fn continue_cycle_requires_goal_match_screenshot_and_executed_steps() {
        let mut plan = stored_plan(vec![
            stored_step(1, click_action(), RiskLevel::Safe),
            stored_step(2, Action::type_text("ola"), RiskLevel::Safe),
        ]);
        assert!(continue_cycle_history(None, "test goal", true)
            .unwrap_err()
            .contains("Nenhum plano"));
        assert!(continue_cycle_history(Some(&plan), "other goal", true)
            .unwrap_err()
            .contains("objetivo mudou"));
        assert!(continue_cycle_history(Some(&plan), "test goal", false)
            .unwrap_err()
            .contains("frame"));
        assert!(continue_cycle_history(Some(&plan), "test goal", true)
            .unwrap_err()
            .contains("Nenhum passo"));

        plan.steps[0].executed = true;
        let history = continue_cycle_history(Some(&plan), "test goal", true).unwrap();
        assert_eq!(history.len(), 2);
        let serialized = format!("{history:?}");
        assert!(serialized.contains("#1 click at (500,500)"));
        assert!(!serialized.contains("#2 type"));
        assert!(serialized.contains("Do not repeat"));

        for index in 0..(MAX_CYCLE_HISTORY_STEPS + 5) {
            plan.steps.push(stored_step(
                100 + index as u64,
                click_action(),
                RiskLevel::Safe,
            ));
            let last = plan.steps.last_mut().unwrap();
            last.executed = true;
        }
        let capped = plan_cycle_history(&plan);
        let first_text = match &capped[0].content {
            mda_provider::MessageContent::Text(text) => text,
            _ => panic!("expected text history message"),
        };
        assert!(first_text.matches("\n#").count() <= MAX_CYCLE_HISTORY_STEPS);
    }

    #[test]
    fn guide_step_requires_matching_plan_token_and_eligible_step() {
        let mut plan = stored_plan(vec![
            stored_step(1, click_action(), RiskLevel::Safe),
            stored_step(2, Action::done("ok"), RiskLevel::Safe),
            stored_step(3, Action::type_text("rm -rf /"), RiskLevel::Blocked),
            stored_step(4, click_action(), RiskLevel::Safe),
        ]);
        plan.steps[1].verdict = Verdict::Allow;
        plan.steps[2].verdict = Verdict::Block {
            reason: "blocked".to_string(),
        };
        plan.steps[3].executed = true;

        assert_eq!(
            guide_step_action(&plan, 7, "token-abc", 1).unwrap(),
            click_action()
        );
        assert!(guide_step_action(&plan, 8, "token-abc", 1)
            .unwrap_err()
            .contains("token"));
        assert!(guide_step_action(&plan, 7, "wrong", 1)
            .unwrap_err()
            .contains("token"));
        assert!(guide_step_action(&plan, 7, "token-abc", 99)
            .unwrap_err()
            .contains("não existe"));
        assert!(guide_step_action(&plan, 7, "token-abc", 2)
            .unwrap_err()
            .contains("done"));
        assert!(guide_step_action(&plan, 7, "token-abc", 3)
            .unwrap_err()
            .contains("bloqueado"));
        assert!(guide_step_action(&plan, 7, "token-abc", 4)
            .unwrap_err()
            .contains("já foi executado"));
    }

    #[test]
    fn persisted_settings_roundtrip_and_drop_invalid_exclusions() {
        let dir = std::env::temp_dir().join(format!(
            "mda-settings-test-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let path = dir.join("settings.json");
        let settings = PersistedSettings {
            excluded_processes: vec!["Notepad.exe".to_string()],
            auto_replan: true,
        };
        save_settings_to_path(&path, &settings).unwrap();
        let loaded = load_settings_from_path(&path);
        assert_eq!(loaded.excluded_processes, vec!["notepad.exe"]);
        assert!(loaded.auto_replan);

        std::fs::write(
            &path,
            r#"{"excludedProcesses":["C:\\evil.exe","ok.exe","ok"],"autoReplan":false}"#,
        )
        .unwrap();
        let loaded = load_settings_from_path(&path);
        assert_eq!(loaded.excluded_processes, vec!["ok.exe"]);
        assert!(!loaded.auto_replan);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            load_settings_from_path(&dir.join("missing.json")).excluded_processes,
            Vec::<String>::new()
        );
    }

    #[test]
    fn plan_monitor_requires_exact_id_and_geometry() {
        let monitors = vec![
            test_monitor("left", -1920, 0, 1920, 1080, false),
            test_monitor("primary", 0, 0, 1920, 1080, true),
        ];
        let stored = PlanMonitor::from_info(&monitors[0]);
        assert_eq!(resolve_plan_monitor(&monitors, &stored).unwrap().id, "left");
        let moved = PlanMonitor {
            x: -1919,
            ..stored.clone()
        };
        assert!(resolve_plan_monitor(&monitors, &moved)
            .unwrap_err()
            .contains("monitor"));
        let missing = PlanMonitor {
            id: "gone".to_string(),
            ..stored
        };
        assert!(resolve_plan_monitor(&monitors, &missing).is_err());
        assert!(resolve_plan_monitor(&[], &PlanMonitor::from_info(&monitors[0])).is_err());
    }

    #[test]
    fn guide_selects_monitor_by_target_center_then_overlap_then_primary() {
        let monitors = vec![
            test_monitor("left", -1920, 0, 1920, 1080, false),
            test_monitor("primary", 0, 0, 1920, 1080, true),
        ];
        assert_eq!(
            select_monitor_for_target(&monitors, Some((-1500, 100, -300, 700)))
                .map(|m| m.id.as_str()),
            Some("left")
        );
        assert_eq!(
            select_monitor_for_target(&monitors, Some((100, 100, 900, 700))).map(|m| m.id.as_str()),
            Some("primary")
        );
        // Center outside every monitor vertically: fall back to the largest
        // intersection (the left monitor covers 200x80 px vs 100x80 px).
        assert_eq!(
            select_monitor_for_target(&monitors, Some((-200, 1000, 100, 1200)))
                .map(|m| m.id.as_str()),
            Some("left")
        );
        assert_eq!(
            select_monitor_for_target(&monitors, Some((5000, 5000, 5100, 5100)))
                .map(|m| m.id.as_str()),
            Some("primary")
        );
        assert_eq!(
            select_monitor_for_target(&monitors, None).map(|m| m.id.as_str()),
            Some("primary")
        );
        assert!(select_monitor_for_target(&[], None).is_none());
    }

    #[test]
    fn guide_normalizes_window_center_into_monitor_coordinates() {
        let monitors = vec![
            test_monitor("left", -1920, 0, 1920, 1080, false),
            test_monitor("primary", 0, 0, 1920, 1080, true),
        ];
        let monitor = select_monitor_for_target(&monitors, Some((100, 100, 900, 700))).unwrap();
        let center = guide_annotation(
            3,
            &Action::type_text("ola"),
            Some((100, 100, 900, 700)),
            monitor,
        );
        assert_eq!(center.kind, "text");
        assert_eq!(center.point, NormalizedPoint { x: 260, y: 370 });
        assert!(center.label.is_none());
        assert_eq!(center.text.as_deref(), Some("#3 Digite: ola"));

        let left_monitor =
            select_monitor_for_target(&monitors, Some((-1000, 100, -200, 700))).unwrap();
        let ring = guide_annotation(
            4,
            &Action::click(NormalizedPoint::new(500, 500).unwrap()),
            Some((-1000, 100, -200, 700)),
            left_monitor,
        );
        assert_eq!(ring.kind, "ring");
        assert_eq!(ring.point, NormalizedPoint { x: 500, y: 500 });
        assert_eq!(ring.label.as_deref(), Some("#4 Clique"));

        let long_label = guide_label(5, &Action::type_text("x".repeat(200)));
        assert!(long_label.chars().count() <= OVERLAY_MAX_LABEL_CHARS);
        assert!(long_label.starts_with("#5 Digite: "));
        assert!(long_label.chars().count() > 48);
        // Off-monitor pixels clamp into 0..=1000.
        assert_eq!(
            normalized_point_in_monitor(-5000, 9000, monitor),
            NormalizedPoint { x: 0, y: 1000 }
        );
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
    fn screenshot_attach_is_opt_in_and_disabled_by_default() {
        assert!(!include_plan_screenshot(None));
        assert!(!include_plan_screenshot(Some(false)));
        assert!(include_plan_screenshot(Some(true)));
        assert_eq!(acquire_plan_screenshot(false, None), None);
    }

    fn live_gate() -> SafetyGate {
        SafetyGate::new(PolicyConfig {
            preview_only: false,
            sensitive_terms: Vec::new(),
        })
    }

    fn stored_step(sequence: u64, action: Action, risk: RiskLevel) -> StoredStep {
        StoredStep {
            sequence,
            action,
            risk,
            verdict: Verdict::Allow,
            executed: false,
        }
    }

    fn stored_plan(steps: Vec<StoredStep>) -> StoredPlan {
        StoredPlan {
            plan_id: 7,
            client_token: "token-abc".to_string(),
            goal: "test goal".to_string(),
            steps,
            target: None,
            monitor: PlanMonitor {
                id: "primary".to_string(),
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            pending_confirmation: None,
        }
    }

    fn click_action() -> Action {
        Action::click(NormalizedPoint::new(500, 500).unwrap())
    }

    #[test]
    fn execution_phase_serializes_planning_and_execution() {
        let execution = ExecutionState::default();
        let planning = ExecutionPhaseGuard::begin_plan(&execution).unwrap();
        assert!(ExecutionPhaseGuard::begin_plan(&execution).is_err());
        assert!(ExecutionPhaseGuard::begin_execution(&execution).is_err());
        drop(planning);
        let executing = ExecutionPhaseGuard::begin_execution(&execution).unwrap();
        assert!(ExecutionPhaseGuard::begin_plan(&execution).is_err());
        assert!(ExecutionPhaseGuard::begin_execution(&execution).is_err());
        drop(executing);
        assert!(ExecutionPhaseGuard::begin_plan(&execution).is_ok());
    }

    #[test]
    fn execution_requires_drive_mode_and_matching_plan_token() {
        let mut plan = stored_plan(vec![stored_step(1, click_action(), RiskLevel::Safe)]);
        let preview_gate = SafetyGate::new(PolicyConfig::default());
        let err = prepare_step_for_execution(
            7,
            &mut plan,
            Some("token-abc"),
            1,
            false,
            None,
            &preview_gate,
        )
        .unwrap_err();
        assert!(err.contains("Preview"));

        let err = prepare_step_for_execution(
            8,
            &mut plan,
            Some("token-abc"),
            1,
            false,
            None,
            &live_gate(),
        )
        .unwrap_err();
        assert!(err.contains("plano atual"));
        let err =
            prepare_step_for_execution(7, &mut plan, Some("other"), 1, false, None, &live_gate())
                .unwrap_err();
        assert!(err.contains("Token"));
        assert!(matches!(
            prepare_step_for_execution(7, &mut plan, None, 1, false, None, &live_gate()).unwrap(),
            StepDecision::Ready { .. }
        ));
    }

    #[test]
    fn execution_blocks_blocked_done_ask_and_already_executed_steps() {
        let blocked = Action::type_text("rm -rf /");
        let mut executed = stored_step(5, click_action(), RiskLevel::Safe);
        executed.executed = true;
        let mut plan = stored_plan(vec![
            stored_step(1, blocked.clone(), RiskLevel::Blocked),
            stored_step(2, Action::done("ok"), RiskLevel::Safe),
            stored_step(3, Action::type_text("ask"), RiskLevel::Safe),
            executed,
        ]);
        let gate = live_gate();
        assert!(
            prepare_step_for_execution(7, &mut plan, None, 1, true, None, &gate)
                .unwrap_err()
                .contains("bloqueada")
        );
        assert!(
            prepare_step_for_execution(7, &mut plan, None, 2, true, None, &gate)
                .unwrap_err()
                .contains("finaliza")
        );
        assert!(
            prepare_step_for_execution(7, &mut plan, None, 5, true, None, &gate)
                .unwrap_err()
                .contains("já foi executado")
        );
        assert!(
            prepare_step_for_execution(7, &mut plan, None, 99, true, None, &gate)
                .unwrap_err()
                .contains("não encontrado")
        );
    }

    #[test]
    fn sensitive_and_destructive_steps_need_second_confirmation() {
        let gate = live_gate();
        let sensitive = stored_step(
            1,
            Action::type_text("meu token é abc"),
            RiskLevel::Sensitive,
        );
        let mut plan = stored_plan(vec![sensitive]);
        let first = prepare_step_for_execution(7, &mut plan, None, 1, false, None, &gate).unwrap();
        let token1 = match first {
            StepDecision::NeedsConfirmation {
                confirmation_token, ..
            } => confirmation_token,
            other => panic!("expected confirmation, got {other:?}"),
        };
        assert_eq!(token1.len(), 32);
        assert!(prepare_step_for_execution(7, &mut plan, None, 1, true, None, &gate).is_err());
        // A failed confirmation attempt invalidates the pending nonce.
        assert!(
            prepare_step_for_execution(7, &mut plan, None, 1, true, Some(&token1), &gate).is_err()
        );
        let second = prepare_step_for_execution(7, &mut plan, None, 1, false, None, &gate).unwrap();
        let token2 = match second {
            StepDecision::NeedsConfirmation {
                confirmation_token, ..
            } => confirmation_token,
            other => panic!("expected confirmation, got {other:?}"),
        };
        assert_ne!(token1, token2);
        // Wrong/old token clears this pending nonce as well.
        assert!(
            prepare_step_for_execution(7, &mut plan, None, 1, true, Some(&token1), &gate).is_err()
        );
        let third = prepare_step_for_execution(7, &mut plan, None, 1, false, None, &gate).unwrap();
        let token3 = match third {
            StepDecision::NeedsConfirmation {
                confirmation_token, ..
            } => confirmation_token,
            other => panic!("expected confirmation, got {other:?}"),
        };
        assert!(matches!(
            prepare_step_for_execution(7, &mut plan, None, 1, true, Some(&token3), &gate).unwrap(),
            StepDecision::Ready { .. }
        ));
        assert!(
            prepare_step_for_execution(7, &mut plan, None, 1, true, Some(&token3), &gate).is_err()
        );

        let destructive = stored_step(
            2,
            Action::type_text("del arquivo.txt"),
            RiskLevel::Destructive,
        );
        let mut plan = stored_plan(vec![destructive]);
        assert!(prepare_step_for_execution(7, &mut plan, None, 2, true, None, &gate).is_err());
        let decision =
            prepare_step_for_execution(7, &mut plan, None, 2, false, None, &gate).unwrap();
        let token = match decision {
            StepDecision::NeedsConfirmation {
                confirmation_token, ..
            } => confirmation_token,
            other => panic!("expected confirmation, got {other:?}"),
        };
        assert!(matches!(
            prepare_step_for_execution(7, &mut plan, None, 2, true, Some(&token), &gate).unwrap(),
            StepDecision::Ready { .. }
        ));
    }

    #[test]
    fn expired_or_failed_confirmation_nonces_are_rejected() {
        let gate = live_gate();
        let mut plan = stored_plan(vec![stored_step(
            1,
            Action::type_text("meu token é abc"),
            RiskLevel::Sensitive,
        )]);
        let token =
            match prepare_step_for_execution(7, &mut plan, None, 1, false, None, &gate).unwrap() {
                StepDecision::NeedsConfirmation {
                    confirmation_token, ..
                } => confirmation_token,
                other => panic!("expected confirmation, got {other:?}"),
            };
        plan.pending_confirmation
            .as_mut()
            .expect("pending confirmation")
            .expires_at_ms = now_ms().saturating_sub(1);
        assert!(
            prepare_step_for_execution(7, &mut plan, None, 1, true, Some(&token), &gate).is_err()
        );
        assert!(plan.pending_confirmation.is_none());

        let token2 =
            match prepare_step_for_execution(7, &mut plan, None, 1, false, None, &gate).unwrap() {
                StepDecision::NeedsConfirmation {
                    confirmation_token, ..
                } => confirmation_token,
                other => panic!("expected confirmation, got {other:?}"),
            };
        assert!(
            prepare_step_for_execution(7, &mut plan, None, 1, true, Some("wrong"), &gate).is_err()
        );
        assert!(plan.pending_confirmation.is_none());
        assert!(
            prepare_step_for_execution(7, &mut plan, None, 1, true, Some(&token2), &gate).is_err()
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

    fn ocm_args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    fn fake_ocm_output(stdout: &str) -> OcmOutput {
        OcmOutput {
            access: OcmAccess::Allow,
            success: true,
            exit_code: Some(0),
            stdout: stdout.to_string(),
            stderr: String::new(),
        }
    }

    #[test]
    fn ocm_read_only_command_runs_without_approval_and_denied_never_runs() {
        let state = OcmState::default();
        let mut seen_approved = None;
        let outcome = execute_ocm_command(
            ocm_args(&["list", "--json"]),
            None,
            &state,
            1_000,
            |args, approved| {
                assert_eq!(args, ocm_args(&["list", "--json"]).as_slice());
                seen_approved = Some(approved);
                Ok(fake_ocm_output("itens"))
            },
        )
        .unwrap();
        assert_eq!(outcome.status, "executed");
        assert_eq!(outcome.access, OcmAccess::Allow);
        assert!(!outcome.approved);
        assert_eq!(seen_approved, Some(false));
        assert_eq!(outcome.stdout, "itens");

        let denied = execute_ocm_command(
            ocm_args(&["secrets", "reveal", "deepseek"]),
            Some("qualquer-token".to_string()),
            &state,
            1_000,
            |_, _| Err(OcmError::Spawn("runner não deveria rodar".to_string())),
        )
        .unwrap_err();
        assert!(denied.contains("negado"));
    }

    #[test]
    fn ocm_mutating_command_requires_single_use_bound_token() {
        let state = OcmState::default();
        let args = ocm_args(&["rules", "add", "common"]);
        let first = execute_ocm_command(args.clone(), None, &state, 1_000, |_, _| {
            Err(OcmError::Spawn("não deveria rodar".to_string()))
        })
        .unwrap();
        assert_eq!(first.status, "approval_required");
        assert!(!first.approved);
        assert_eq!(first.expires_in_ms, Some(OCM_APPROVAL_TTL_MS));
        let token = first.approval_token.expect("token emitido");

        // Wrong token clears the pending approval.
        let wrong = execute_ocm_command(
            args.clone(),
            Some("deadbeef".to_string()),
            &state,
            1_200,
            |_, _| Err(OcmError::Spawn("não deveria rodar".to_string())),
        )
        .unwrap_err();
        assert!(wrong.contains("inválida"));
        let reused = execute_ocm_command(args.clone(), Some(token), &state, 1_300, |_, _| {
            Err(OcmError::Spawn("não deveria rodar".to_string()))
        })
        .unwrap_err();
        assert!(reused.contains("inválida"));

        let first = execute_ocm_command(args.clone(), None, &state, 2_000, |_, _| {
            Err(OcmError::Spawn("não deveria rodar".to_string()))
        })
        .unwrap();
        let token = first.approval_token.expect("novo token");
        // Token is bound to the exact args.
        let changed = execute_ocm_command(
            ocm_args(&["rules", "add", "typescript"]),
            Some(token.clone()),
            &state,
            2_100,
            |_, _| Err(OcmError::Spawn("não deveria rodar".to_string())),
        )
        .unwrap_err();
        assert!(changed.contains("inválida"));

        let first = execute_ocm_command(args.clone(), None, &state, 3_000, |_, _| {
            Err(OcmError::Spawn("não deveria rodar".to_string()))
        })
        .unwrap();
        let token = first.approval_token.expect("token final");
        let executed = execute_ocm_command(
            args.clone(),
            Some(token.clone()),
            &state,
            3_500,
            |args, approved| {
                assert_eq!(args, ocm_args(&["rules", "add", "common"]).as_slice());
                assert!(approved);
                Ok(fake_ocm_output("ok"))
            },
        )
        .unwrap();
        assert_eq!(executed.status, "executed");
        assert!(executed.approved);
        assert!(executed.approval_token.is_none());
        // Single-use: replaying the same token fails.
        let replay = execute_ocm_command(args, Some(token), &state, 3_600, |_, _| {
            Err(OcmError::Spawn("não deveria rodar".to_string()))
        })
        .unwrap_err();
        assert!(replay.contains("inválida"));
    }

    #[test]
    fn mode_change_invalidates_pending_ocm_approval() {
        let state = AppState::default();
        let args = ocm_args(&["rules", "add", "common"]);
        let now = monotonic_ms();
        let issued = execute_ocm_command(args.clone(), None, &state.ocm, now, |_, _| {
            Err(OcmError::Spawn("não deveria rodar".to_string()))
        })
        .unwrap();
        let token = issued.approval_token.expect("token emitido");
        assert!(state.ocm.pending.lock().unwrap().is_some());

        apply_execution_mode(ExecutionMode::Drive, &state).unwrap();
        assert!(state.ocm.pending.lock().unwrap().is_none());

        let rejected = execute_ocm_command(args, Some(token), &state.ocm, now, |_, _| {
            Err(OcmError::Spawn("não deveria rodar".to_string()))
        })
        .unwrap_err();
        assert!(rejected.contains("inválida"));
    }

    #[test]
    fn ocm_approval_expires_and_args_are_bounded() {
        let state = OcmState::default();
        let first = execute_ocm_command(
            ocm_args(&["skills", "enable", "tdd-workflow"]),
            None,
            &state,
            10_000,
            |_, _| Err(OcmError::Spawn("não deveria rodar".to_string())),
        )
        .unwrap();
        let token = first.approval_token.expect("token");
        let expired = execute_ocm_command(
            ocm_args(&["skills", "enable", "tdd-workflow"]),
            Some(token),
            &state,
            10_000 + OCM_APPROVAL_TTL_MS + 1,
            |_, _| Err(OcmError::Spawn("não deveria rodar".to_string())),
        )
        .unwrap_err();
        assert!(expired.contains("expirada"));

        assert!(validate_ocm_args(&[]).is_err());
        assert!(validate_ocm_args(&ocm_args(&["list", "a\nb"])).is_err());
        assert!(validate_ocm_args(&ocm_args(&["list", "   "])).is_err());
        assert!(validate_ocm_args(&vec!["list".to_string(); OCM_MAX_ARGS + 1]).is_err());
        let long = "x".repeat(OCM_MAX_ARG_CHARS + 1);
        assert!(validate_ocm_args(&ocm_args(&["list", &long])).is_err());
        assert_eq!(
            validate_ocm_args(&ocm_args(&[" list ", "--json"])).unwrap(),
            ocm_args(&["list", "--json"])
        );
    }

    #[test]
    #[ignore = "requires an interactive Windows desktop session"]
    fn capture_command_works_on_a_real_desktop() {
        let preview =
            tauri::async_runtime::block_on(capture_screen_preview_impl(None, Some(1280), Some(78)))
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
