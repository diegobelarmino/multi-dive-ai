use base64::Engine as _;
use mda_core::{Action, ActionKind, NormalizedPoint};
use mda_ocm::{
    build_ocm_mcp_preset, build_ocm_slash_command, classify_args, redact_sensitive,
    resolve_project_dir, validate_mcp_token, OcmAccess, OcmAutomationProfile, OcmBridge, OcmError,
    OcmOutput,
};
use mda_platform::{AudioCapture, CaptureConfig, MonitorInfo, SecretKind, SecretStore};
use mda_provider::stt::{transcribe as transcribe_audio, SttConfig};
use mda_provider::{
    ChatMessage, DeepSeekAsyncClient, DeepSeekConfig, ProviderError, StreamAction, StreamChunk,
    DEFAULT_DEEPSEEK_BASE_URL, DEFAULT_DEEPSEEK_MODEL,
};
use mda_safety::{PolicyConfig, RiskLevel, SafetyGate, Verdict};
use mda_session::{
    build_dry_run_messages, run_dry_run_messages, DryRunOptions, DryRunStep, PlannerTransport,
    SessionError, StreamFlow, MAX_GOAL_CHARS,
};
use mda_win::hooks::{register_input_hook, InputHookGuard};
use mda_win::hotkey::{register_global_stop_hotkey, GlobalStopHotkey, STOP_HOTKEY_LABEL};
use mda_win::input::{
    execute_action, execute_action_sequence, external_foreground_target, ExternalTarget, InputError,
};
use mda_win::pipeline::EmitReason;
use mda_win::secret::{validate_api_key, validate_stt_api_key, WindowsSecretStore};
use mda_win::uia::{execute_action_background, snapshot_target, AccessibilitySnapshot};
use mda_win::{
    encode_wav_pcm16, rms_level, run_capture_stream, CaptureBackend, StreamControl, StreamOptions,
    StreamStats, StreamSummary, WasapiCapture, WindowsCapture,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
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
    onboarding_completed: bool,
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
    onboarding_completed: Mutex<bool>,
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
            onboarding_completed: Mutex::new(persisted.onboarding_completed),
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
        let onboarding_completed = *self
            .onboarding_completed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        save_settings_to_path(
            &self.settings_path,
            &PersistedSettings {
                excluded_processes,
                auto_replan,
                onboarding_completed,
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

/// Check the resolved OCM automation target against the current excluded apps
/// list before evaluating confirmation (so excluded targets never receive a
/// pending nonce) and again right before typing input.
fn ensure_ocm_target_not_excluded(
    target: &ExternalTarget,
    excluded: &[String],
) -> Result<(), String> {
    if target_is_excluded(target, excluded) {
        return Err(
            "Automação OCM bloqueada: a janela alvo está na lista de exclusões de apps."
                .to_string(),
        );
    }
    Ok(())
}

fn is_private_mode(state: &AppState) -> bool {
    *state
        .privacy
        .private_mode
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Private mode blocks every capture/observation path (snapshot re-checked at
/// the moment of capture).
fn capture_blocked_by_private(state: &AppState) -> bool {
    is_private_mode(state)
}

/// Whether the current external foreground app matches the excluded list.
/// Unobservable process names are never treated as excluded.
fn foreground_excluded(state: &AppState) -> bool {
    let Some(target) = external_foreground_target() else {
        return false;
    };
    let excluded = state
        .privacy
        .excluded_processes
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    target_is_excluded(&target, &excluded)
}

fn should_suppress_target(private: bool, excluded: bool) -> bool {
    private || excluded
}

fn observation_should_redact(private_mode: bool, excluded_foreground: bool) -> bool {
    should_suppress_target(private_mode, excluded_foreground)
}

fn privacy_blocks_capture(private_mode: bool, excluded: bool) -> bool {
    should_suppress_target(private_mode, excluded)
}

/// Pure gate for capture/perception against a `PrivacyState` snapshot and an
/// optional raw foreground target (no OS queries here).
fn capture_privacy_gate(
    privacy: &PrivacyState,
    raw_foreground: Option<&ExternalTarget>,
) -> Result<(), &'static str> {
    let private_mode = *privacy
        .private_mode
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if private_mode {
        return Err("Modo privado ativo: captura de tela bloqueada.");
    }
    let excluded = {
        let excluded_processes = privacy
            .excluded_processes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        raw_foreground.is_some_and(|target| target_is_excluded(target, &excluded_processes))
    };
    if excluded {
        return Err(EXCLUDED_PREVIEW_ERROR);
    }
    Ok(())
}

const EXCLUDED_CAPTURE_ERROR: &str =
    "Captura bloqueada: o app em foco está na lista de exclusões. Traga outra janela ou remova o app das exclusões.";
const EXCLUDED_PREVIEW_ERROR: &str =
    "Captura de tela bloqueada: o app em foco está na lista de exclusões.";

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
    input_hook: Mutex<Option<InputHookGuard>>,
    hooks_ready: Mutex<bool>,
    hooks_error: Mutex<Option<String>>,
    mcp: Arc<McpState>,
    voice: Arc<VoiceState>,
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
            input_hook: Mutex::new(None),
            hooks_ready: Mutex::new(false),
            hooks_error: Mutex::new(None),
            mcp: Arc::new(McpState::default()),
            voice: Arc::new(VoiceState::default()),
        }
    }
}

#[tauri::command]
fn get_privacy_status(state: State<AppState>) -> PrivacyStatus {
    privacy_status_of(&state)
}

/// Apply the private-mode flag and drop any stored HUD override on both
/// transitions so a terminal or transition override can never resurface after
/// private mode is disabled.
fn apply_private_mode_flag(state: &AppState, enabled: bool) {
    if let Ok(mut mode) = state.privacy.private_mode.lock() {
        *mode = enabled;
    }
    clear_hud_override(&state.execution);
}

#[tauri::command]
fn set_private_mode(enabled: bool, app: AppHandle, state: State<AppState>) -> PrivacyStatus {
    apply_private_mode_flag(&state, enabled);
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
        cancel_voice_capture_hard(&app, &state, VOICE_CANCELLED_DETAIL);
        clear_voice_transcript(&state);
        clear_target_and_caches(&state);
        clear_overlay_state(&state, &app);
        if let Ok(mut plan) = state.execution.last_plan.lock() {
            *plan = None;
        };
        clear_pending_profile(&state.ocm);
    }
    let status = privacy_status_of(&state);
    emit_hud_state(&app, &state);
    status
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
        clear_hud_override(&state.execution);
        clear_target_and_caches(&state);
        clear_overlay_state(&state, &app);
        emit_hud_state(&app, &state);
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
    let hud_status_before = current_hud_state(&state).status;
    let phase_before = state.execution.phase.load(Ordering::Acquire);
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
    cancel_voice_capture_hard(app, &state, VOICE_CANCELLED_DETAIL);
    clear_overlay_state(&state, app);
    clear_pending_profile(&state.ocm);
    clear_pending_plan_confirmation(&state.execution);
    let _ = app.emit(
        "app://global-stop",
        GlobalStopPayload {
            reason: reason.to_string(),
            cancelled_plan,
            stopped_perception: had_capture,
        },
    );
    clear_hud_override(&state.execution);
    if hud_global_stop_is_terminal(
        cancelled_plan,
        had_capture,
        phase_before,
        &hud_status_before,
    ) {
        let stopped_detail = format!("Parada global acionada ({reason})");
        set_hud_override_for(
            &state,
            hud_terminal_override("stopped", "Parado", &stopped_detail, None, None),
        );
    }
    emit_hud_state(app, &state);
}

fn show_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

const HUD_MAX_DETAIL_CHARS: usize = 140;
const HUD_MAX_GOAL_CHARS: usize = 120;
const HUD_MARGIN_PX: i32 = 24;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct HudState {
    status: String,
    title: String,
    detail: String,
    goal: Option<String>,
    plan_id: Option<u64>,
    total_steps: u32,
    completed_steps: u32,
    current_step: Option<u64>,
    progress_percent: Option<u32>,
    pause_supported: bool,
    mode: String,
    private_mode: bool,
    updated_at_ms: u64,
}

/// Transient transition overlay for the HUD. Terminal overrides stay
/// authoritative until a new plan starts, private mode activates or another
/// transition replaces them; non-terminal overrides only apply while the
/// matching execution phase is active.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HudOverride {
    status: &'static str,
    title: &'static str,
    detail: String,
    goal: Option<String>,
    current_step: Option<u64>,
    terminal: bool,
    /// True for the terminal "Passo N aguarda confirmação" override, which must
    /// be dropped when pending confirmations are cleared (mode change, stop).
    confirmation: bool,
}

/// Owned snapshot of the stored plan used by the pure HUD state derivation.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HudPlanSnapshot {
    plan_id: u64,
    goal: String,
    total_steps: u32,
    completed_steps: u32,
    total_executable: u32,
    completed_executable: u32,
    executable_remaining: u32,
}

fn truncate_hud_text(input: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    truncate_chars(input, max_chars - 1)
}

fn hud_safe_text(input: &str, max_chars: usize) -> String {
    truncate_hud_text(&redact_sensitive(input), max_chars)
}

fn hud_step_is_executable_work(step: &StoredStep) -> bool {
    step.risk != RiskLevel::Blocked
        && !matches!(step.action.kind, ActionKind::Done | ActionKind::Ask)
}

fn hud_step_is_executable(step: &StoredStep) -> bool {
    !step.executed && hud_step_is_executable_work(step)
}

fn hud_plan_snapshot(plan: &StoredPlan) -> HudPlanSnapshot {
    let total_steps = u32::try_from(plan.steps.len()).unwrap_or(u32::MAX);
    let completed_steps =
        u32::try_from(plan.steps.iter().filter(|step| step.executed).count()).unwrap_or(u32::MAX);
    let total_executable = u32::try_from(
        plan.steps
            .iter()
            .filter(|step| hud_step_is_executable_work(step))
            .count(),
    )
    .unwrap_or(u32::MAX);
    let completed_executable = u32::try_from(
        plan.steps
            .iter()
            .filter(|step| step.executed && hud_step_is_executable_work(step))
            .count(),
    )
    .unwrap_or(u32::MAX);
    HudPlanSnapshot {
        plan_id: plan.plan_id,
        goal: plan.goal.clone(),
        total_steps,
        completed_steps,
        total_executable,
        completed_executable,
        executable_remaining: u32::try_from(
            plan.steps
                .iter()
                .filter(|step| hud_step_is_executable(step))
                .count(),
        )
        .unwrap_or(u32::MAX),
    }
}

fn hud_progress_percent(completed: u32, total: u32) -> Option<u32> {
    if total == 0 {
        return None;
    }
    let completed = completed.min(total);
    let percent = (u64::from(completed) * 100 + u64::from(total) / 2) / u64::from(total);
    Some(percent.min(100) as u32)
}

/// Progress is based on executable work only so Blocked/Done/Ask steps never
/// leave a completed plan stuck at a partial percentage.
fn hud_plan_progress_percent(plan: Option<&HudPlanSnapshot>) -> Option<u32> {
    plan.and_then(|snapshot| {
        hud_progress_percent(snapshot.completed_executable, snapshot.total_executable)
    })
}

fn hud_plan_fields(plan: Option<&HudPlanSnapshot>) -> (Option<u64>, u32, u32, Option<&str>) {
    match plan {
        Some(snapshot) => (
            Some(snapshot.plan_id),
            snapshot.total_steps,
            snapshot.completed_steps,
            Some(snapshot.goal.as_str()),
        ),
        None => (None, 0, 0, None),
    }
}

#[allow(clippy::too_many_arguments)]
fn build_hud_state(
    status: &str,
    title: &str,
    detail: &str,
    goal: Option<&str>,
    plan_id: Option<u64>,
    total_steps: u32,
    completed_steps: u32,
    progress_percent: Option<u32>,
    current_step: Option<u64>,
    mode: ExecutionMode,
    private_mode: bool,
) -> HudState {
    let goal = goal.and_then(|raw| {
        let safe = hud_safe_text(raw.trim(), HUD_MAX_GOAL_CHARS);
        if safe.is_empty() {
            None
        } else {
            Some(safe)
        }
    });
    HudState {
        status: status.to_string(),
        title: title.to_string(),
        detail: hud_safe_text(detail, HUD_MAX_DETAIL_CHARS),
        goal,
        plan_id,
        total_steps,
        completed_steps,
        current_step,
        progress_percent,
        pause_supported: false,
        mode: mode.as_str().to_string(),
        private_mode,
        updated_at_ms: now_ms(),
    }
}

/// Pure derivation of the HUD state from real backend state snapshots.
fn derive_hud_state(
    private_mode: bool,
    mode: ExecutionMode,
    phase: u8,
    plan: Option<&HudPlanSnapshot>,
    override_state: Option<&HudOverride>,
) -> HudState {
    if private_mode {
        return build_hud_state(
            "idle",
            "Ocioso",
            "Modo privado ativo",
            None,
            None,
            0,
            0,
            None,
            None,
            mode,
            true,
        );
    }
    let active_override = override_state.filter(|over| over.terminal || phase != PHASE_IDLE);
    if let Some(over) = active_override {
        let (plan_id, total_steps, completed_steps, goal_from_plan) = if over.status == "planning" {
            (None, 0, 0, None)
        } else {
            hud_plan_fields(plan)
        };
        let progress_percent = if over.status == "planning" {
            None
        } else {
            hud_plan_progress_percent(plan)
        };
        let goal = over.goal.as_deref().or(goal_from_plan);
        return build_hud_state(
            over.status,
            over.title,
            &over.detail,
            goal,
            plan_id,
            total_steps,
            completed_steps,
            progress_percent,
            over.current_step,
            mode,
            false,
        );
    }
    match phase {
        PHASE_PLANNING => build_hud_state(
            "planning",
            "Planejando",
            "Gerando plano com deepseek-flash...",
            None,
            None,
            0,
            0,
            None,
            None,
            mode,
            false,
        ),
        PHASE_EXECUTING => {
            let (plan_id, total_steps, completed_steps, goal_from_plan) = hud_plan_fields(plan);
            build_hud_state(
                "executing",
                "Executando",
                "Executando ação aprovada...",
                goal_from_plan,
                plan_id,
                total_steps,
                completed_steps,
                hud_plan_progress_percent(plan),
                None,
                mode,
                false,
            )
        }
        _ => {
            let Some(snapshot) = plan else {
                return build_hud_state(
                    "idle",
                    "Ocioso",
                    "Sem atividade no momento",
                    None,
                    None,
                    0,
                    0,
                    None,
                    None,
                    mode,
                    false,
                );
            };
            if snapshot.executable_remaining == 0 {
                let detail = if snapshot.completed_steps == 0 {
                    "Nenhuma etapa executável no plano"
                } else {
                    "Todas as etapas executáveis foram concluídas"
                };
                build_hud_state(
                    "completed",
                    "Concluído",
                    detail,
                    Some(snapshot.goal.as_str()),
                    Some(snapshot.plan_id),
                    snapshot.total_steps,
                    snapshot.completed_steps,
                    hud_plan_progress_percent(plan),
                    None,
                    mode,
                    false,
                )
            } else {
                let detail = if snapshot.completed_steps == 0 {
                    format!(
                        "Plano pronto · {} etapa(s) para revisar",
                        snapshot.total_steps
                    )
                } else {
                    format!(
                        "{} de {} etapas concluídas",
                        snapshot.completed_steps, snapshot.total_steps
                    )
                };
                build_hud_state(
                    "awaiting_approval",
                    "Aguardando aprovação",
                    &detail,
                    Some(snapshot.goal.as_str()),
                    Some(snapshot.plan_id),
                    snapshot.total_steps,
                    snapshot.completed_steps,
                    hud_plan_progress_percent(plan),
                    None,
                    mode,
                    false,
                )
            }
        }
    }
}

fn set_hud_override(execution: &ExecutionState, value: HudOverride) {
    *execution
        .hud_override
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(value);
}

/// Store an override unless private mode is active. While private mode is on,
/// any override is discarded so leaving private mode cannot surface stale HUD
/// state.
fn set_hud_override_for(state: &AppState, value: HudOverride) {
    if is_private_mode(state) {
        clear_hud_override(&state.execution);
        return;
    }
    set_hud_override(&state.execution, value);
}

fn clear_hud_override(execution: &ExecutionState) {
    *execution
        .hud_override
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
}

fn hud_planning_override(goal: &str) -> HudOverride {
    HudOverride {
        status: "planning",
        title: "Planejando",
        detail: "Gerando plano com deepseek-flash...".to_string(),
        goal: Some(hud_safe_text(goal.trim(), HUD_MAX_GOAL_CHARS)),
        current_step: None,
        terminal: false,
        confirmation: false,
    }
}

fn hud_confirmation_override(detail: &str) -> HudOverride {
    HudOverride {
        status: "awaiting_approval",
        title: "Aguardando aprovação",
        detail: hud_safe_text(detail, HUD_MAX_DETAIL_CHARS),
        goal: None,
        current_step: None,
        terminal: true,
        confirmation: true,
    }
}

fn hud_terminal_override(
    status: &'static str,
    title: &'static str,
    detail: &str,
    goal: Option<String>,
    current_step: Option<u64>,
) -> HudOverride {
    HudOverride {
        status,
        title,
        detail: hud_safe_text(detail, HUD_MAX_DETAIL_CHARS),
        goal: goal.and_then(|value| {
            let safe = hud_safe_text(value.trim(), HUD_MAX_GOAL_CHARS);
            if safe.is_empty() {
                None
            } else {
                Some(safe)
            }
        }),
        current_step,
        terminal: true,
        confirmation: false,
    }
}

fn hud_executing_detail(sequence: u64, total: u32, action: &Action) -> String {
    let kind = action.kind.as_str();
    let base = if total > 0 {
        format!("Executando passo {sequence} de {total}: {kind}")
    } else {
        format!("Executando passo {sequence}: {kind}")
    };
    let reason = action
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .map(|reason| hud_safe_text(reason, 60))
        .filter(|reason| !reason.is_empty());
    let detail = match reason {
        Some(reason) => format!("{base} — {reason}"),
        None => base,
    };
    hud_safe_text(&detail, HUD_MAX_DETAIL_CHARS)
}

fn hud_executing_override(sequence: u64, total: u32, action: &Action) -> HudOverride {
    HudOverride {
        status: "executing",
        title: "Executando",
        detail: hud_executing_detail(sequence, total, action),
        goal: None,
        current_step: Some(sequence),
        terminal: false,
        confirmation: false,
    }
}

/// Whether a global stop should leave a terminal "Parado" HUD state. Stopping
/// while idle (no active plan/perception/execution and no active HUD status)
/// must not pop a permanent stopped overlay.
fn hud_global_stop_is_terminal(
    cancelled_plan: bool,
    stopped_perception: bool,
    phase: u8,
    status_before: &str,
) -> bool {
    if cancelled_plan || stopped_perception || phase != PHASE_IDLE {
        return true;
    }
    matches!(
        status_before,
        "planning" | "executing" | "awaiting_approval"
    )
}

fn hud_should_show(status: &str, private_mode: bool, capture_active: bool) -> bool {
    !private_mode && status != "idle" && !capture_active
}

/// During approved execution the HUD is click-through so Drive clicks pass to
/// the target window; the stop control stays available via Ctrl+Alt+Q, tray
/// and main window, and the HUD becomes interactive again between steps.
fn hud_click_through(status: &str) -> bool {
    status == "executing"
}

fn current_hud_state(state: &AppState) -> HudState {
    let private_mode = is_private_mode(state);
    let mode = *state
        .execution_mode
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let phase = state.execution.phase.load(Ordering::Acquire);
    let plan = state
        .execution
        .last_plan
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .map(hud_plan_snapshot);
    let override_state = state
        .execution
        .hud_override
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    derive_hud_state(
        private_mode,
        mode,
        phase,
        plan.as_ref(),
        override_state.as_ref(),
    )
}

fn emit_hud_state(app: &AppHandle, state: &AppState) {
    let hud = current_hud_state(state);
    // Only the HUD window listens for `hud://state`; keep the main window out
    // of the broadcast and fall back to a global emit if targeting fails.
    if app.emit_to("hud", "hud://state", &hud).is_err() {
        let _ = app.emit("hud://state", &hud);
    }
    // Precompute the target position before taking `hud_window_sync`: the
    // monitor/size getters block on the main thread, and the main thread may
    // itself be waiting for this lock while emitting a HUD state.
    let position = hud_sync_position(app, &hud);
    let _sync_guard = state
        .execution
        .hud_window_sync
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let capture_active = state
        .execution
        .hud_capture_suppressed
        .load(Ordering::Acquire);
    // Visibility decision + show/hide stay under the same lock as the reveal
    // guard's suppression flip, so an emission that read `false` cannot show
    // the HUD after the guard has hidden it for the screenshot capture.
    sync_hud_window(app, &hud, capture_active, position);
}

fn hud_top_right_position(
    monitor_x: i32,
    monitor_y: i32,
    monitor_width: u32,
    window_width: u32,
) -> (i32, i32) {
    let margin = i64::from(HUD_MARGIN_PX);
    let raw_x = i64::from(monitor_x) + i64::from(monitor_width) - i64::from(window_width) - margin;
    let raw_y = i64::from(monitor_y) + margin;
    let x = raw_x.max(i64::from(monitor_x));
    let clamp = |value: i64| value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    (clamp(x), clamp(raw_y))
}

/// Computes the top-right position for the HUD window on its current monitor.
/// The monitor/size queries can block on the main thread, so callers must run
/// this outside `ExecutionState::hud_window_sync`.
fn hud_target_position(app: &AppHandle) -> Option<(i32, i32)> {
    let window = app.get_webview_window("hud")?;
    let monitor = window.primary_monitor().ok().flatten().or_else(|| {
        window
            .available_monitors()
            .ok()
            .and_then(|monitors| monitors.into_iter().next())
    })?;
    let size = window
        .outer_size()
        .unwrap_or(tauri::PhysicalSize::new(480, 88));
    Some(hud_top_right_position(
        monitor.position().x,
        monitor.position().y,
        monitor.size().width,
        size.width,
    ))
}

/// Position to apply when syncing the HUD window, skipped when the state could
/// never be shown anyway (so idle emissions do not query monitors).
fn hud_sync_position(app: &AppHandle, hud: &HudState) -> Option<(i32, i32)> {
    if hud_should_show(&hud.status, hud.private_mode, false) {
        hud_target_position(app)
    } else {
        None
    }
}

fn sync_hud_window(
    app: &AppHandle,
    hud: &HudState,
    capture_active: bool,
    position: Option<(i32, i32)>,
) {
    let Some(window) = app.get_webview_window("hud") else {
        return;
    };
    if !hud_should_show(&hud.status, hud.private_mode, capture_active) {
        let _ = window.set_ignore_cursor_events(false);
        let _ = window.hide();
        return;
    }
    let _ = window.set_always_on_top(true);
    let _ = window.set_focusable(false);
    // Click-through while executing so Drive clicks in the top-right region
    // reach the target window instead of the HUD pill; other visible states
    // keep the HUD interactive.
    let _ = window.set_ignore_cursor_events(hud_click_through(&hud.status));
    if let Some((x, y)) = position {
        let _ = window.set_position(tauri::Position::Physical(tauri::PhysicalPosition::new(
            x, y,
        )));
    }
    let _ = window.show();
}

fn ensure_hud_or_main_webview(webview: &tauri::Webview) -> Result<(), String> {
    match webview.label() {
        "hud" | "main" => Ok(()),
        _ => Err(
            "Este comando só pode ser iniciado pela janela principal ou pelo HUD do MultiDive."
                .to_string(),
        ),
    }
}

#[tauri::command]
fn get_hud_state(state: State<AppState>) -> HudState {
    current_hud_state(&state)
}

#[tauri::command]
fn hud_stop(app: AppHandle, webview: tauri::Webview) -> Result<bool, String> {
    ensure_hud_or_main_webview(&webview)?;
    // trigger_global_stop already emits the updated HUD state.
    trigger_global_stop(&app, "hud");
    Ok(true)
}

#[tauri::command]
fn hud_show_main(app: AppHandle, webview: tauri::Webview) -> Result<bool, String> {
    ensure_hud_or_main_webview(&webview)?;
    show_main_window(&app);
    Ok(true)
}

fn emit_hud_error(app: &AppHandle, state: &AppState, detail: &str, goal: Option<String>) {
    set_hud_override_for(
        state,
        hud_terminal_override("error", "Erro", detail, goal, None),
    );
    emit_hud_state(app, state);
}

fn emit_hud_plan_stopped(app: &AppHandle, state: &AppState, goal: &str) {
    set_hud_override_for(
        state,
        hud_terminal_override(
            "stopped",
            "Parado",
            "Plano cancelado",
            Some(goal.to_string()),
            None,
        ),
    );
    emit_hud_state(app, state);
}

fn emit_hud_plan_result(
    app: &AppHandle,
    state: &AppState,
    snapshot: Option<&HudPlanSnapshot>,
    goal: &str,
    cancelled: bool,
) {
    let goal_override = Some(goal.to_string());
    let outcome = if cancelled {
        hud_terminal_override("stopped", "Parado", "Plano cancelado", goal_override, None)
    } else {
        match snapshot {
            Some(snapshot) if snapshot.executable_remaining > 0 => {
                let detail = format!(
                    "Plano pronto · {} etapa(s) para revisar",
                    snapshot.total_steps
                );
                hud_terminal_override(
                    "awaiting_approval",
                    "Aguardando aprovação",
                    &detail,
                    goal_override,
                    None,
                )
            }
            _ => hud_terminal_override(
                "completed",
                "Concluído",
                "Nenhuma etapa executável no plano",
                goal_override,
                None,
            ),
        }
    };
    set_hud_override_for(state, outcome);
    emit_hud_state(app, state);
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
    pending_profile: Mutex<Option<PendingProfileApproval>>,
}

#[derive(Clone)]
struct PendingOcmApproval {
    args: Vec<String>,
    nonce: String,
    expires_at_ms: u64,
}

/// Pending two-step confirmation for typing an OCM automation profile into the
/// target window. Bound to the exact command, profile and target snapshot.
#[derive(Clone)]
struct PendingProfileApproval {
    command: String,
    profile: String,
    nonce: String,
    expires_at_ms: u64,
    target: ExternalTarget,
}

const OCM_APPROVAL_TTL_MS: u64 = 10_000;
const PROFILE_APPROVAL_TTL_MS: u64 = 5_000;

fn clear_pending_profile(ocm: &OcmState) {
    if let Ok(mut pending) = ocm.pending_profile.lock() {
        *pending = None;
    }
}

/// Clear any armed two-step confirmation on the current plan (emergency stop,
/// mode change). Keeps the plan and its steps intact.
fn clear_pending_plan_confirmation(execution: &ExecutionState) {
    if let Ok(mut plan) = execution.last_plan.lock() {
        if let Some(plan) = plan.as_mut() {
            plan.pending_confirmation = None;
        }
    }
    let mut guard = execution
        .hud_override
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.as_ref().is_some_and(|over| over.confirmation) {
        *guard = None;
    }
}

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
    /// Transient HUD transition override layered over the derived plan state.
    hud_override: Mutex<Option<HudOverride>>,
    /// True while an opt-in plan screenshot is being captured; keeps the HUD
    /// hidden even if a state emission races with the capture.
    hud_capture_suppressed: AtomicBool,
    /// Serializes the HUD capture suppression flip with the HUD show/hide
    /// decision. Leaf lock: never acquire another state mutex while holding it.
    hud_window_sync: Mutex<()>,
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

/// Provenance of a completed dry-run plan. Plans generated through the local
/// MCP server are dry-run only: the MCP `act` tool cannot execute their steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlanOrigin {
    Ui,
    Mcp,
}

#[derive(Clone)]
struct StoredPlan {
    plan_id: u64,
    client_token: String,
    origin: PlanOrigin,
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

#[derive(Clone, Serialize)]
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

impl std::fmt::Debug for PlanStepEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlanStepEvent")
            .field("plan_id", &self.plan_id)
            .field("client_token", &"<redacted>")
            .field("sequence", &self.sequence)
            .field("action_kind", &self.action_kind)
            .field("risk", &self.risk)
            .field("verdict", &self.verdict)
            .field("verdict_reason", &self.verdict_reason)
            .field("point", &self.point)
            .field("text", &self.text)
            .field("key", &self.key)
            .field("amount", &self.amount)
            .field("reason", &self.reason)
            .finish()
    }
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

#[derive(Clone, Serialize)]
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

impl std::fmt::Debug for ExecuteOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let confirmation_token = self.confirmation_token.as_ref().map(|_| "<redacted>");
        f.debug_struct("ExecuteOutcome")
            .field("plan_id", &self.plan_id)
            .field("sequence", &self.sequence)
            .field("status", &self.status)
            .field("message", &self.message)
            .field("duration_ms", &self.duration_ms)
            .field("target_title", &self.target_title)
            .field("input_events", &self.input_events)
            .field("confirmation_token", &confirmation_token)
            .finish()
    }
}

enum StepDecision {
    Ready {
        action: Action,
    },
    NeedsConfirmation {
        reason: String,
        confirmation_token: String,
    },
}

impl std::fmt::Debug for StepDecision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ready { action } => f.debug_struct("Ready").field("action", action).finish(),
            Self::NeedsConfirmation { reason, .. } => f
                .debug_struct("NeedsConfirmation")
                .field("reason", reason)
                .field("confirmation_token", &"<redacted>")
                .finish(),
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
    detail: String,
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

fn hotkey_label_of(state: &AppState) -> String {
    let hotkey_ready = *state
        .hotkey_ready
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if hotkey_ready {
        return STOP_HOTKEY_LABEL.to_string();
    }
    state
        .hotkey_error
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
        .unwrap_or_else(|| "indisponível".to_string())
}

/// Returns `(ready, detail)`: "ativos" when the low-level hooks are installed,
/// otherwise the registration error (never a secret value).
fn hooks_status_of(state: &AppState) -> (bool, String) {
    let ready = *state
        .hooks_ready
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if ready {
        return (true, "ativos".to_string());
    }
    let error = state
        .hooks_error
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    (false, error.unwrap_or_else(|| "indisponíveis".to_string()))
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
    let global_hotkey = hotkey_label_of(&state);
    let (hooks_ready, hooks_detail) = hooks_status_of(&state);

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
                detail: "Regras de risco, bloqueio de comandos destrutivos e confirmação humana."
                    .to_string(),
            },
            FeatureView {
                id: "provider",
                label: "DeepSeek vision payload + SSE",
                status: "ready",
                detail:
                    "Payload multimodal, thinking desligado e decoder SSE incremental testados."
                        .to_string(),
            },
            FeatureView {
                id: "ocm",
                label: "Ponte opencode-master",
                status: "ready",
                detail: "Allowlist, execução sem shell e redação de segredos no CLI ocm."
                    .to_string(),
            },
            FeatureView {
                id: "capture",
                label: "Captura WGC/D3D11 + loop change-gated",
                status: "ready",
                detail: "Sessão WGC persistente (~4 fps, change gate + heartbeat) e captura sob demanda com fallback GDI; frames JPEG 1280 px apenas em memória.".to_string(),
            },
            FeatureView {
                id: "input",
                label: "Execução aprovada: Drive SendInput + Background UIA",
                status: "ready",
                detail: "Drive injeta input no alvo em primeiro plano (HWND exato, WindowFromPoint, Esc 2×/troca de foco). Background usa UI Automation (Invoke/Toggle/Selection/Expand/Scroll) sem mover o mouse. Guide destaca o passo num overlay click-through sem executar nada.".to_string(),
            },
            FeatureView {
                id: "hooks",
                label: "Hooks de entrada de baixo nível (observação)",
                status: if hooks_ready { "ready" } else { "partial" },
                detail: if hooks_ready {
                    "Hooks WH_KEYBOARD_LL/WH_MOUSE_LL observam input físico sem suprimir eventos; input do usuário e Esc 2× assumem o controle da execução; o polling Ctrl+Alt+Q continua ativo.".to_string()
                } else {
                    format!(
                        "Hooks de baixo nível indisponíveis: {hooks_detail}. O polling Ctrl+Alt+Q continua ativo."
                    )
                },
            },
            FeatureView {
                id: "mcp",
                label: "Servidor MCP local",
                status: "ready",
                detail: "Ferramentas observe/screenshot/act/run_goal/status/stop em HTTP loopback com bearer token (núcleo stdio disponível); mesmo safety gate do app; confirmação de passos sensíveis/destrutivos só na UI do MultiDive.".to_string(),
            },
            FeatureView {
                id: "ocm-automation",
                label: "Automação OCM: perfis, preset MCP e launcher",
                status: "ready",
                detail: "Perfis tipados `/orchestrate` e `/plan` via Drive com confirmação em duas etapas para texto sensível; preset MCP do OpenCode e launcher de projeto sem shell.".to_string(),
            },
            FeatureView {
                id: "voice",
                label: "Voz WASAPI + STT",
                status: if WasapiCapture::is_supported() {
                    "ready"
                } else {
                    "partial"
                },
                detail: if WasapiCapture::is_supported() {
                    "Captura WASAPI 16 kHz mono + STT configurável (env/cofre Windows), sem gravação persistente.".to_string()
                } else {
                    "Captura WASAPI indisponível nesta plataforma; STT configurável via ambiente.".to_string()
                },
            },
        ],
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct OnboardingStatus {
    completed: bool,
    api_key_present: bool,
    api_key_source: &'static str,
    execution_mode: &'static str,
    preview_only: bool,
    global_hotkey: String,
    hooks_ready: bool,
    hooks_detail: String,
}

fn onboarding_status_of(state: &AppState) -> OnboardingStatus {
    let completed = *state
        .privacy
        .onboarding_completed
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (config, api_key_source) = resolve_deepseek_config();
    let api_key_present = config
        .api_key
        .as_deref()
        .is_some_and(|key| !key.trim().is_empty());
    let execution_mode = *state
        .execution_mode
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (hooks_ready, hooks_detail) = hooks_status_of(state);
    OnboardingStatus {
        completed,
        api_key_present,
        api_key_source,
        execution_mode: execution_mode.as_str(),
        preview_only: !execution_mode.can_execute(),
        global_hotkey: hotkey_label_of(state),
        hooks_ready,
        hooks_detail,
    }
}

#[tauri::command]
fn get_onboarding_status(
    webview: tauri::Webview,
    state: State<AppState>,
) -> Result<OnboardingStatus, String> {
    ensure_main_webview(&webview)?;
    Ok(onboarding_status_of(&state))
}

/// Set a persisted boolean, restoring the previous in-memory value when the
/// persist step fails so memory never diverges from disk.
fn set_flag_with_rollback<F>(flag: &Mutex<bool>, value: bool, persist: F) -> Result<(), String>
where
    F: FnOnce() -> Result<(), String>,
{
    let previous = {
        let mut current = flag.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = *current;
        *current = value;
        previous
    };
    if let Err(err) = persist() {
        let mut current = flag.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        *current = previous;
        return Err(err);
    }
    Ok(())
}

#[tauri::command]
fn set_onboarding_completed(
    completed: bool,
    webview: tauri::Webview,
    state: State<AppState>,
) -> Result<OnboardingStatus, String> {
    ensure_main_webview(&webview)?;
    set_flag_with_rollback(&state.privacy.onboarding_completed, completed, || {
        state.privacy.persist()
    })?;
    Ok(onboarding_status_of(&state))
}

fn ensure_main_webview(webview: &tauri::Webview) -> Result<(), String> {
    if webview.label() != "main" {
        return Err(
            "Este comando só pode ser iniciado pela janela principal do MultiDive.".to_string(),
        );
    }
    Ok(())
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
    clear_pending_profile(&state.ocm);
    // Any pending two-step confirmation belongs to the previous mode/gate
    // snapshot and must not survive a mode transition (Drive -> Guide ->
    // Drive within the nonce TTL).
    clear_pending_plan_confirmation(&execution);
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
    emit_hud_state(&app, &state);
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
    emit_hud_state(&app, &state);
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

#[derive(Serialize)]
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

impl std::fmt::Debug for OcmCommandOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let approval_token = self.approval_token.as_ref().map(|_| "<redacted>");
        f.debug_struct("OcmCommandOutcome")
            .field("status", &self.status)
            .field("access", &self.access)
            .field("approved", &self.approved)
            .field("command", &self.command)
            .field("message", &self.message)
            .field("success", &self.success)
            .field("exit_code", &self.exit_code)
            .field("stdout", &self.stdout)
            .field("stderr", &self.stderr)
            .field("approval_token", &approval_token)
            .field("expires_in_ms", &self.expires_in_ms)
            .finish()
    }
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
    if foreground_excluded(&state) {
        return Err(EXCLUDED_PREVIEW_ERROR.to_string());
    }
    capture_screen_preview_impl(Some(state.privacy.clone()), monitor_id, max_edge, quality).await
}

async fn capture_screen_preview_impl(
    privacy: Option<Arc<PrivacyState>>,
    monitor_id: Option<String>,
    max_edge: Option<u32>,
    quality: Option<u8>,
) -> Result<CapturePreview, String> {
    let max_edge = max_edge.unwrap_or(1280).clamp(320, 2560);
    let quality = quality.unwrap_or(78).clamp(40, 90);
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(privacy) = privacy.as_deref() {
            // Re-check private mode and excluded foreground right before the
            // capture to narrow the TOCTOU window.
            let raw_target = external_foreground_target();
            capture_privacy_gate(privacy, raw_target.as_ref()).map_err(str::to_string)?;
        }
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
    let privacy_thread = state.privacy.clone();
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
            let privacy_cb = privacy_thread.clone();
            let app_cb = app_worker.clone();
            let outcome = run_capture_stream(options, move |update| {
                if stop_cb.load(Ordering::Relaxed) {
                    return StreamControl::Stop;
                }
                // Suppress frames while private mode is active or the excluded
                // foreground app is on screen: never store or emit them.
                let raw_target = external_foreground_target();
                if privacy_blocks_capture(
                    privacy_cb
                        .private_mode
                        .lock()
                        .map(|flag| *flag)
                        .unwrap_or(true),
                    raw_target.as_ref().is_some_and(|target| {
                        let excluded = privacy_cb
                            .excluded_processes
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        target_is_excluded(target, &excluded)
                    }),
                ) {
                    return StreamControl::Continue;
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
    if is_private_mode(&state) {
        return None;
    }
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

fn normalize_client_token(token: Option<String>) -> Result<String, String> {
    let sanitized: String = token
        .unwrap_or_default()
        .trim()
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        .take(64)
        .collect();
    if sanitized.is_empty() {
        random_client_token()
    } else {
        Ok(sanitized)
    }
}

/// Random non-secret client token for plans without a caller-supplied token.
/// Fails closed if the OS RNG is unavailable instead of using a predictable
/// `plan-{plan_id}` fallback.
fn random_client_token() -> Result<String, String> {
    let mut random = [0u8; 8];
    getrandom::fill(&mut random)
        .map_err(|_| "Falha ao gerar token de correlação do plano.".to_string())?;
    let hex: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!("plan-{hex}"))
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

/// Hides the main window and the HUD for the duration of an opt-in plan
/// screenshot capture. `reveal` (and `Drop`) restores the main window with
/// focus and clears the HUD capture suppression so the HUD can be synced
/// without stealing focus.
struct WindowRevealGuard {
    main: Option<tauri::WebviewWindow>,
    app: AppHandle,
    execution: Arc<ExecutionState>,
    hud_suppressed: bool,
}

impl WindowRevealGuard {
    fn hide(
        main: Option<tauri::WebviewWindow>,
        app: &AppHandle,
        execution: Arc<ExecutionState>,
    ) -> Self {
        {
            let _sync_guard = execution
                .hud_window_sync
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            execution
                .hud_capture_suppressed
                .store(true, Ordering::Release);
            if let Some(hud) = app.get_webview_window("hud") {
                let _ = hud.set_ignore_cursor_events(false);
                let _ = hud.hide();
            }
            if let Some(main) = &main {
                let _ = main.hide();
            }
        }
        Self {
            main,
            app: app.clone(),
            execution,
            hud_suppressed: true,
        }
    }

    fn reveal(&mut self) {
        if let Some(main) = self.main.take() {
            let _ = main.show();
            let _ = main.set_focus();
        }
        if self.hud_suppressed {
            self.hud_suppressed = false;
            // Snapshot the HUD state and target position before taking the
            // window-sync lock: both can touch other state mutexes or block on
            // the main thread, and `hud_window_sync` is always a leaf lock.
            let hud = {
                let state = self.app.state::<AppState>();
                current_hud_state(&state)
            };
            let position = hud_sync_position(&self.app, &hud);
            let _sync_guard = self
                .execution
                .hud_window_sync
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            self.execution
                .hud_capture_suppressed
                .store(false, Ordering::Release);
            sync_hud_window(&self.app, &hud, false, position);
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
    run_dry_run_plan_inner(
        &app,
        &state,
        goal,
        include_screenshot,
        continue_cycle,
        client_token,
        PlanOrigin::Ui,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_dry_run_plan_inner(
    app: &AppHandle,
    state: &AppState,
    goal: String,
    include_screenshot: Option<bool>,
    continue_cycle: Option<bool>,
    client_token: Option<String>,
    origin: PlanOrigin,
) -> Result<PlanOutcome, String> {
    let started = Instant::now();
    if is_private_mode(state) {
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
    let client_token = normalize_client_token(client_token)?;
    // A new plan invalidates any previously completed plan's execution slot.
    {
        let mut last_plan = execution
            .last_plan
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *last_plan = None;
    }
    clear_overlay_state(state, app);
    set_hud_override_for(state, hud_planning_override(&goal));
    emit_hud_state(app, state);

    if cancel.load(Ordering::Relaxed) {
        drop(registration);
        emit_hud_plan_stopped(app, state, &goal);
        return Ok(cancelled_plan_outcome(plan_id, &config.model, started));
    }

    let target_at_plan_start = if capture_blocked_by_private(state) {
        None
    } else {
        let excluded = state
            .privacy
            .excluded_processes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        execution
            .last_target
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
            .filter(|target| !target_is_excluded(target, &excluded))
    };
    let include = include_plan_screenshot(include_screenshot);
    let mut reveal_guard = if include {
        Some(WindowRevealGuard::hide(
            app.get_webview_window("main"),
            app,
            execution.clone(),
        ))
    } else {
        None
    };
    let cancel_capture = cancel.clone();
    let execution_capture = execution.clone();
    let privacy_capture = state.privacy.clone();
    let fallback_target = target_at_plan_start.clone();
    let capture_result = tauri::async_runtime::spawn_blocking(move || {
        let is_private = || {
            *privacy_capture
                .private_mode
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        };
        let excluded_snapshot = || {
            privacy_capture
                .excluded_processes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        };
        if cancel_capture.load(Ordering::Relaxed) || is_private() {
            return Ok((None, None, None));
        }
        let mut observed_target: Option<ExternalTarget> = None;
        if include {
            // Hide our window while capturing so the attached screenshot shows
            // the previous external target instead of the MultiDive UI. Also
            // capture the revealed target as the approved execution target.
            for _ in 0..12 {
                if cancel_capture.load(Ordering::Relaxed) || is_private() {
                    return Ok((None, None, None));
                }
                std::thread::sleep(Duration::from_millis(20));
                if let Some(target) = mda_win::input::external_foreground_target() {
                    // Re-check private mode/cancel/exclusions right before
                    // storing or capturing anything about this target.
                    if cancel_capture.load(Ordering::Relaxed) || is_private() {
                        return Ok((None, None, None));
                    }
                    if target_is_excluded(&target, &excluded_snapshot()) {
                        return Err(EXCLUDED_CAPTURE_ERROR.to_string());
                    }
                    if let Ok(mut slot) = execution_capture.last_target.lock() {
                        *slot = Some(target.clone());
                    }
                    observed_target = Some(target);
                    std::thread::sleep(Duration::from_millis(40));
                    break;
                }
            }
        }
        let fallback_target = fallback_target.filter(|target| {
            !should_suppress_target(
                is_private(),
                target_is_excluded(target, &excluded_snapshot()),
            )
        });
        let monitor_target = observed_target.clone().or(fallback_target);
        let target_bounds = monitor_target.as_ref().map(|target| target.bounds());
        let monitors = WindowsCapture::new().list_monitors().unwrap_or_default();
        let plan_monitor =
            select_monitor_for_target(&monitors, target_bounds).map(PlanMonitor::from_info);
        if cancel_capture.load(Ordering::Relaxed) || is_private() {
            return Ok((None, None, None));
        }
        if let Some(target) = monitor_target.as_ref() {
            if target_is_excluded(target, &excluded_snapshot()) {
                return Err(EXCLUDED_CAPTURE_ERROR.to_string());
            }
        }
        let shot = acquire_plan_screenshot(include, plan_monitor.as_ref().map(|m| m.id.as_str()));
        if cancel_capture.load(Ordering::Relaxed) || is_private() {
            Ok((None, None, None))
        } else {
            Ok((shot, observed_target, plan_monitor))
        }
    })
    .await
    .map_err(|err| format!("plan capture task failed: {err}"))
    .and_then(|result| result);
    if let Some(guard) = reveal_guard.as_mut() {
        guard.reveal();
    }
    let (screenshot, observed_target, plan_monitor) = match capture_result {
        Ok(value) => value,
        Err(err) => {
            emit_hud_error(app, state, &err, Some(goal.clone()));
            return Err(err);
        }
    };
    if cancel.load(Ordering::Relaxed) || capture_blocked_by_private(state) {
        drop(registration);
        emit_hud_plan_stopped(app, state, &goal);
        return Ok(cancelled_plan_outcome(plan_id, &config.model, started));
    }
    let excluded_now = state
        .privacy
        .excluded_processes
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let plan_target = observed_target
        .or(target_at_plan_start)
        .filter(|target| !target_is_excluded(target, &excluded_now));

    if cancel.load(Ordering::Relaxed) {
        drop(registration);
        emit_hud_plan_stopped(app, state, &goal);
        return Ok(cancelled_plan_outcome(plan_id, &config.model, started));
    }
    let plan_monitor = match plan_monitor {
        Some(monitor) => monitor,
        None => {
            let err = "Nenhum monitor disponível para gerar o plano.".to_string();
            emit_hud_error(app, state, &err, Some(goal.clone()));
            return Err(err);
        }
    };

    let messages = match build_dry_run_messages(&goal, screenshot.as_deref(), &history) {
        Ok(messages) => messages,
        Err(err) => {
            let message = map_session_error(err);
            emit_hud_error(app, state, &message, Some(goal.clone()));
            return Err(message);
        }
    };
    if cancel.load(Ordering::Relaxed) {
        drop(registration);
        emit_hud_plan_stopped(app, state, &goal);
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

    let (session_result, _registration_guard, _phase_guard) = match session_task.await {
        Ok(value) => value,
        Err(err) => {
            let message = format!("dry-run session task failed: {err}");
            emit_hud_error(app, state, &message, Some(goal.clone()));
            return Err(message);
        }
    };
    let duration_ms = started.elapsed().as_millis() as u64;
    let cancelled = cancel.load(Ordering::Relaxed);
    match session_result {
        Ok(report) => {
            let cancelled_before_response = cancelled && report.chunks == 0;
            let target_snapshot = plan_target;
            let target_title = target_snapshot
                .as_ref()
                .map(|target| target.title().to_string());
            let mut stored_snapshot = None;
            if !cancelled && !report.steps.is_empty() {
                let stored = StoredPlan {
                    plan_id,
                    client_token: client_token.clone(),
                    origin,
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
                stored_snapshot = Some(hud_plan_snapshot(&stored));
                if let Ok(mut slot) = execution.last_plan.lock() {
                    *slot = Some(stored);
                }
                if let Ok(mut cache) = execution.last_uia_snapshot.lock() {
                    *cache = None;
                }
            }
            emit_hud_plan_result(app, state, stored_snapshot.as_ref(), &goal, cancelled);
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
        Err(err) => {
            let message = map_session_error(err);
            emit_hud_error(app, state, &message, Some(goal.clone()));
            Err(message)
        }
    }
}

#[tauri::command]
fn cancel_dry_run(app: AppHandle, state: State<AppState>) -> bool {
    let cancelled = {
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
    };
    emit_hud_state(&app, &state);
    cancelled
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
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<ExecuteOutcome, String> {
    execute_plan_step_inner(
        &app,
        &state,
        plan_id,
        sequence,
        client_token,
        confirm_risk,
        confirmation_token,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn execute_plan_step_inner(
    app: &AppHandle,
    state: &AppState,
    plan_id: u64,
    sequence: u64,
    client_token: Option<String>,
    confirm_risk: Option<bool>,
    confirmation_token: Option<String>,
) -> Result<ExecuteOutcome, String> {
    let started = Instant::now();
    if is_private_mode(state) {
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

    let (decision, approved_target, plan_monitor, plan_snapshot) = {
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
        let plan_snapshot = hud_plan_snapshot(plan);
        (decision, approved_target, plan_monitor, plan_snapshot)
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
            let detail = format!("Passo {sequence} aguarda confirmação na janela principal");
            set_hud_override_for(state, hud_confirmation_override(&detail));
            emit_hud_state(app, state);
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
    set_hud_override_for(
        state,
        hud_executing_override(sequence, plan_snapshot.total_steps, &action),
    );
    emit_hud_state(app, state);

    let capture = WindowsCapture::new();
    let monitors = match capture.list_monitors() {
        Ok(monitors) => monitors,
        Err(err) => {
            let message = format!("Falha ao listar monitores: {err}");
            emit_hud_error(app, state, &message, None);
            return Err(message);
        }
    };
    // Same monitor coordinate space that was stored with the dry-run plan.
    let monitor = match resolve_plan_monitor(&monitors, &plan_monitor) {
        Ok(monitor) => monitor,
        Err(err) => {
            emit_hud_error(app, state, &err, None);
            return Err(err);
        }
    };

    let action_worker = action.clone();
    let target_worker = target.clone();
    let join_result = tauri::async_runtime::spawn_blocking(move || {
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
    .await;
    let duration_ms = started.elapsed().as_millis() as u64;
    let (result, _phase_guard) = match join_result {
        Ok(value) => value,
        Err(err) => {
            let message = format!("Tarefa de execução falhou: {err}");
            emit_hud_error(app, state, &message, None);
            return Err(message);
        }
    };

    match result {
        Ok(report) => {
            let mut marked = false;
            let mut snapshot_after = None;
            if let Ok(mut last_plan) = execution.last_plan.lock() {
                if let Some(plan) = last_plan.as_mut() {
                    if plan.plan_id == plan_id {
                        if let Some(step) =
                            plan.steps.iter_mut().find(|step| step.sequence == sequence)
                        {
                            if step.action == action {
                                step.executed = true;
                                marked = true;
                                snapshot_after = Some(hud_plan_snapshot(plan));
                            }
                        }
                    }
                }
            }
            if !marked {
                let message = "Execução concluída, mas o plano foi alterado antes do registro; gere um novo plano.".to_string();
                emit_hud_error(app, state, &message, None);
                return Err(message);
            }
            clear_hud_override(execution.as_ref());
            if let Some(snapshot) = snapshot_after {
                if snapshot.executable_remaining > 0 {
                    let detail = format!(
                        "Passo {sequence} concluído · {} de {} etapas",
                        snapshot.completed_steps, snapshot.total_steps
                    );
                    set_hud_override_for(
                        state,
                        hud_terminal_override(
                            "awaiting_approval",
                            "Aguardando aprovação",
                            &detail,
                            None,
                            None,
                        ),
                    );
                } else {
                    set_hud_override_for(
                        state,
                        hud_terminal_override(
                            "completed",
                            "Concluído",
                            "Todas as etapas executáveis foram concluídas",
                            None,
                            None,
                        ),
                    );
                }
            }
            emit_hud_state(app, state);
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
        Err(err) => {
            let message = map_input_error(err);
            emit_hud_error(app, state, &message, None);
            Err(message)
        }
    }
}

fn map_input_error(err: InputError) -> String {
    match err {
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
            format!(
                "Execução interrompida: a janela alvo mudou (foco, posição ou tamanho) ({reason})"
            )
        }
        InputError::Injection(reason) => format!("Falha ao injetar input: {reason}"),
        InputError::UnsupportedKey(reason) => {
            format!("Tecla ou atalho não suportado: {reason}")
        }
        InputError::UiAutomation(reason) => {
            format!("UI Automation falhou: {reason}")
        }
    }
}

struct RunningMcpServer {
    /// Kept alive for the running server; dropping it stops the loopback thread.
    _server: mda_mcp::LoopbackHttpServer,
    token: String,
    port: u16,
    url: String,
}

#[derive(Default)]
struct McpState {
    running: Mutex<Option<RunningMcpServer>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct McpServerStatus {
    running: bool,
    port: Option<u16>,
    url: Option<String>,
    token_configured: bool,
    detail: String,
}

fn mcp_status_parts(
    running: bool,
    port: Option<u16>,
    url: Option<String>,
    token_configured: bool,
) -> McpServerStatus {
    let detail = match (&url, running) {
        (Some(url), true) => format!(
            "Servidor MCP local ativo em {url} (ferramentas: observe, screenshot, act, run_goal, status, stop)."
        ),
        _ => "Desligado: inicie o servidor MCP local para expor as ferramentas ao OpenCode/OCM."
            .to_string(),
    };
    McpServerStatus {
        running,
        port,
        url,
        token_configured,
        detail,
    }
}

fn mcp_status_of(state: &AppState) -> McpServerStatus {
    let running = state
        .mcp
        .running
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match running.as_ref() {
        Some(server) => mcp_status_parts(
            true,
            Some(server.port),
            Some(server.url.clone()),
            !server.token.is_empty(),
        ),
        None => mcp_status_parts(false, None, None, false),
    }
}

/// Capture gate shared by MCP screenshot (pure so it is unit-testable).
fn mcp_screenshot_gate(private_mode: bool, excluded_foreground: bool) -> Result<(), &'static str> {
    if private_mode {
        return Err("Modo privado ativo: captura de tela bloqueada.");
    }
    if excluded_foreground {
        return Err(EXCLUDED_PREVIEW_ERROR);
    }
    Ok(())
}

/// Convert an MCP `act` outcome into the JSON returned to the client. The
/// confirmation nonce is never exposed; when a step needs confirmation the
/// hidden pending nonce is cleared only if the plan id, step sequence and
/// nonce match the outcome's pending confirmation, so only the MultiDive UI
/// can confirm it.
fn finalize_mcp_act_outcome(
    outcome: &ExecuteOutcome,
    plan: Option<&mut StoredPlan>,
) -> Result<Value, String> {
    let mut value = serde_json::to_value(outcome)
        .map_err(|err| format!("Falha ao serializar a execução: {err}"))?;
    let Some(object) = value.as_object_mut() else {
        return Err("A execução retornou um resultado inesperado.".to_string());
    };
    object.remove("confirmationToken");
    if outcome.status == "needs_confirmation" {
        if let Some(plan) = plan {
            if plan.plan_id == outcome.plan_id {
                let matches_pending = outcome.confirmation_token.as_deref().is_some_and(|token| {
                    plan.pending_confirmation.as_ref().is_some_and(|pending| {
                        pending.sequence == outcome.sequence && pending.nonce == token
                    })
                });
                if matches_pending {
                    plan.pending_confirmation = None;
                }
            }
        }
        object.insert(
            "message".to_string(),
            Value::String(format!(
                "Este passo exige confirmação sensível/destrutiva do usuário na interface do MultiDive AI. O MCP não pode confirmar nem burlar a confirmação em duas etapas. ({})",
                outcome.message
            )),
        );
    }
    Ok(value)
}

/// MCP `act` may execute UI-generated plans, but plans created through MCP
/// `run_goal` are dry-run only and cannot be executed via MCP.
fn ensure_mcp_act_allowed(plan: Option<&StoredPlan>, plan_id: u64) -> Result<(), String> {
    if let Some(plan) = plan {
        if plan.plan_id == plan_id && plan.origin == PlanOrigin::Mcp {
            return Err(
                "Planos gerados via MCP são apenas dry-run e não podem ser executados via MCP. Gere um plano pela interface do MultiDive AI para executar."
                    .to_string(),
            );
        }
    }
    Ok(())
}

/// Non-secret per-run correlation token for MCP-initiated plans (safe charset
/// accepted by `normalize_client_token`).
fn mcp_correlation_token() -> Result<String, String> {
    let mut random = [0u8; 8];
    getrandom::fill(&mut random)
        .map_err(|err| format!("Falha ao gerar token de correlação MCP: {err}"))?;
    let hex: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!("mcp-{hex}"))
}

struct TauriMcpBackend {
    app: AppHandle,
}

impl TauriMcpBackend {
    fn observe_impl(&self) -> Result<Value, String> {
        let state = self.app.state::<AppState>();
        let private_mode = is_private_mode(&state);
        let execution_mode = *state
            .execution_mode
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Private mode must never expose stale cached target, plan or
        // perception state, even if a race could leave values in memory.
        let excluded_foreground = foreground_excluded(&state);
        // Private mode or an excluded foreground app must never expose stale
        // cached target, plan or perception state.
        let (perception, target, plan) =
            if observation_should_redact(private_mode, excluded_foreground) {
                (
                    json!({
                        "running": false,
                        "monitorId": null,
                        "lastSeq": null,
                    }),
                    Value::Null,
                    Value::Null,
                )
            } else {
                let perception = {
                    let status = state
                        .perception
                        .status
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    json!({
                        "running": status.running,
                        "monitorId": status.monitor_id.clone(),
                        "lastSeq": status.last_seq,
                    })
                };
                let target = state
                    .execution
                    .last_target
                    .lock()
                    .ok()
                    .and_then(|guard| guard.clone())
                    .filter(|target| target.handle_is_valid())
                    .map(|target| {
                        json!({
                            "title": target.title(),
                            "processName": target.process_name(),
                        })
                    });
                let plan = state
                    .execution
                    .last_plan
                    .lock()
                    .ok()
                    .and_then(|guard| guard.clone())
                    .map(|plan| {
                        let steps: Vec<Value> = plan
                            .steps
                            .iter()
                            .take(48)
                            .map(|step| {
                                json!({
                                    "sequence": step.sequence,
                                    "kind": step.action.kind.as_str(),
                                    "risk": risk_label(step.risk),
                                    "executed": step.executed,
                                })
                            })
                            .collect();
                        json!({
                            "planId": plan.plan_id,
                            "goal": truncate_chars(&plan.goal, 200),
                            "steps": steps,
                        })
                    });
                (perception, json!(target), json!(plan))
            };
        Ok(json!({
            "privateMode": private_mode,
            "executionMode": execution_mode.as_str(),
            "previewOnly": !execution_mode.can_execute(),
            "perception": perception,
            "target": target,
            "plan": plan,
        }))
    }

    fn screenshot_impl(&self, request: mda_mcp::ScreenshotRequest) -> Result<Value, String> {
        let state = self.app.state::<AppState>();
        mcp_screenshot_gate(is_private_mode(&state), foreground_excluded(&state))
            .map_err(|err| err.to_string())?;
        let monitor_id = request.monitor_id;
        let mut capture = WindowsCapture::new();
        let config = CaptureConfig {
            monitor_id: monitor_id.clone(),
            ..CaptureConfig::default()
        };
        // Narrow the TOCTOU window right before the actual capture.
        mcp_screenshot_gate(is_private_mode(&state), foreground_excluded(&state))
            .map_err(|err| err.to_string())?;
        let frame = capture
            .capture_encoded(monitor_id.as_deref(), &config)
            .map_err(|err| format!("Falha ao capturar a tela: {err}"))?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(&frame.jpeg);
        Ok(json!({
            "monitorId": frame.monitor_id,
            "width": frame.width,
            "height": frame.height,
            "sourceWidth": frame.source_width,
            "sourceHeight": frame.source_height,
            "backend": backend_label(frame.backend),
            "durationMs": frame.duration_ms,
            "jpegBytes": frame.jpeg.len(),
            "capturedAtMs": now_ms(),
            "dataUrl": format!("data:image/jpeg;base64,{encoded}"),
        }))
    }

    fn run_goal_impl(&self, request: mda_mcp::RunGoalRequest) -> Result<Value, String> {
        let state = self.app.state::<AppState>();
        let token = mcp_correlation_token()?;
        let outcome = tauri::async_runtime::block_on(run_dry_run_plan_inner(
            &self.app,
            &state,
            request.goal,
            Some(request.include_screenshot),
            Some(request.continue_cycle),
            Some(token.clone()),
            PlanOrigin::Mcp,
        ))?;
        let mut value = serde_json::to_value(&outcome)
            .map_err(|err| format!("Falha ao serializar o plano: {err}"))?;
        let Some(object) = value.as_object_mut() else {
            return Err("O plano retornou um resultado inesperado.".to_string());
        };
        object.insert("clientToken".to_string(), Value::String(token));
        Ok(value)
    }

    fn act_impl(&self, request: mda_mcp::ActRequest) -> Result<Value, String> {
        let state = self.app.state::<AppState>();
        {
            let last_plan = state
                .execution
                .last_plan
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            ensure_mcp_act_allowed(last_plan.as_ref(), request.plan_id)?;
        }
        let outcome = tauri::async_runtime::block_on(execute_plan_step_inner(
            &self.app,
            &state,
            request.plan_id,
            request.sequence,
            Some(request.client_token),
            None,
            None,
        ))?;
        let mut plan_guard = state
            .execution
            .last_plan
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let plan = plan_guard.as_mut();
        finalize_mcp_act_outcome(&outcome, plan)
    }

    fn status_impl(&self) -> Result<Value, String> {
        let state = self.app.state::<AppState>();
        let execution_mode = *state
            .execution_mode
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let plan_available = state
            .execution
            .last_plan
            .lock()
            .map(|guard| guard.is_some())
            .unwrap_or(false);
        let mcp = mcp_status_of(&state);
        Ok(json!({
            "appVersion": env!("CARGO_PKG_VERSION"),
            "platform": std::env::consts::OS,
            "executionMode": execution_mode.as_str(),
            "privateMode": is_private_mode(&state),
            "previewOnly": !execution_mode.can_execute(),
            "planAvailable": plan_available,
            "mcp": mcp,
        }))
    }

    fn stop_impl(&self) -> Result<Value, String> {
        trigger_global_stop(&self.app, "mcp");
        Ok(json!({ "stopped": true, "reason": "mcp" }))
    }
}

impl mda_mcp::AgentBackend for TauriMcpBackend {
    fn observe(&self) -> Result<Value, String> {
        self.observe_impl()
    }

    fn screenshot(&self, request: mda_mcp::ScreenshotRequest) -> Result<Value, String> {
        self.screenshot_impl(request)
    }

    fn act(&self, request: mda_mcp::ActRequest) -> Result<Value, String> {
        self.act_impl(request)
    }

    fn run_goal(&self, request: mda_mcp::RunGoalRequest) -> Result<Value, String> {
        self.run_goal_impl(request)
    }

    fn status(&self) -> Result<Value, String> {
        self.status_impl()
    }

    fn stop(&self) -> Result<Value, String> {
        self.stop_impl()
    }
}

#[tauri::command]
fn start_mcp_server(
    webview: tauri::Webview,
    app: AppHandle,
    state: State<AppState>,
) -> Result<McpServerStatus, String> {
    ensure_main_webview(&webview)?;
    let mut running = state
        .mcp
        .running
        .lock()
        .map_err(|_| "Estado do servidor MCP indisponível.".to_string())?;
    if running.is_some() {
        drop(running);
        return Ok(mcp_status_of(&state));
    }
    let mut random = [0u8; 32];
    getrandom::fill(&mut random)
        .map_err(|err| format!("Falha ao gerar token do servidor MCP: {err}"))?;
    let raw_token: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let token =
        validate_mcp_token(&raw_token).map_err(|err| format!("Token MCP inválido: {err}"))?;
    let backend = Arc::new(TauriMcpBackend { app: app.clone() });
    let server = mda_mcp::LoopbackHttpServer::start(backend, token.clone(), 0)
        .map_err(|err| format!("Falha ao iniciar o servidor MCP local: {err}"))?;
    let port = server.port();
    let url = server.url();
    *running = Some(RunningMcpServer {
        _server: server,
        token,
        port,
        url,
    });
    drop(running);
    Ok(mcp_status_of(&state))
}

#[tauri::command]
async fn stop_mcp_server(
    webview: tauri::Webview,
    state: State<'_, AppState>,
) -> Result<McpServerStatus, String> {
    ensure_main_webview(&webview)?;
    let taken = {
        let mut running = state
            .mcp
            .running
            .lock()
            .map_err(|_| "Estado do servidor MCP indisponível.".to_string())?;
        running.take()
    };
    if taken.is_some() {
        // Dropping the server stops its loopback thread; do it off the main
        // thread so shutdown never blocks the UI. Never log the token.
        tauri::async_runtime::spawn_blocking(move || {
            let _ = taken;
        })
        .await
        .map_err(|err| format!("Falha ao encerrar o servidor MCP local: {err}"))?;
    }
    Ok(mcp_status_of(&state))
}

#[tauri::command]
fn get_mcp_server_status(
    webview: tauri::Webview,
    state: State<AppState>,
) -> Result<McpServerStatus, String> {
    ensure_main_webview(&webview)?;
    Ok(mcp_status_of(&state))
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct OcmMcpPresetView {
    server_name: String,
    url: String,
    config_json: String,
    redacted_config_json: String,
    detail: String,
}

impl std::fmt::Debug for OcmMcpPresetView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OcmMcpPresetView")
            .field("server_name", &self.server_name)
            .field("url", &self.url)
            .field("config_json", &"<redacted>")
            .field("redacted_config_json", &self.redacted_config_json)
            .field("detail", &self.detail)
            .finish()
    }
}

#[tauri::command]
fn get_ocm_mcp_preset(
    webview: tauri::Webview,
    state: State<AppState>,
) -> Result<OcmMcpPresetView, String> {
    ensure_main_webview(&webview)?;
    let (url, token) = {
        let running = state
            .mcp
            .running
            .lock()
            .map_err(|_| "Estado do servidor MCP indisponível.".to_string())?;
        match running.as_ref() {
            Some(server) => (server.url.clone(), server.token.clone()),
            None => return Err("Inicie o servidor MCP local antes de gerar o preset.".to_string()),
        }
    };
    let preset = build_ocm_mcp_preset(&url, &token)
        .map_err(|err| format!("Falha ao gerar o preset MCP do OCM: {err}"))?;
    Ok(OcmMcpPresetView {
        server_name: preset.server_name.to_string(),
        url: preset.url,
        config_json: preset.config_json,
        redacted_config_json: preset.redacted_config_json,
        detail: "O configJson contém o token da sessão MCP local: use apenas para copiar/colar. O redactedConfigJson oculta o token para exibição.".to_string(),
    })
}

enum ProfileConfirmationDecision {
    Ready,
    NeedsConfirmation {
        reason: String,
        nonce: String,
        expires_at_ms: u64,
    },
}

impl std::fmt::Debug for ProfileConfirmationDecision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ready => f.write_str("Ready"),
            Self::NeedsConfirmation {
                reason,
                expires_at_ms,
                ..
            } => f
                .debug_struct("NeedsConfirmation")
                .field("reason", reason)
                .field("nonce", &"<redacted>")
                .field("expires_at_ms", expires_at_ms)
                .finish(),
        }
    }
}

fn ocm_profile_actions(command: &str) -> (Action, Action) {
    let type_action = Action::type_text(command.to_string());
    let enter_action = Action {
        kind: ActionKind::Key,
        point: None,
        text: None,
        key: Some("enter".to_string()),
        amount: None,
        reason: None,
    };
    (type_action, enter_action)
}

#[allow(clippy::too_many_arguments)]
fn evaluate_profile_confirmation(
    ocm: &OcmState,
    actions: &[Action],
    command: &str,
    profile: &str,
    target: &ExternalTarget,
    confirm_risk: bool,
    confirmation_token: Option<&str>,
    gate: &SafetyGate,
    now_ms: u64,
) -> Result<ProfileConfirmationDecision, String> {
    let mut confirm_reason: Option<String> = None;
    for action in actions {
        let evaluation = gate.evaluate(action);
        if evaluation.risk == RiskLevel::Blocked {
            clear_pending_profile(ocm);
            return Err(
                "Ação bloqueada pela política nunca é executada no perfil OCM.".to_string(),
            );
        }
        match evaluation.verdict {
            Verdict::Block { reason } => {
                clear_pending_profile(ocm);
                return Err(format!("Ação bloqueada pela política: {reason}"));
            }
            Verdict::Confirm { reason } => {
                if confirm_reason.is_none() {
                    confirm_reason = Some(reason);
                }
            }
            Verdict::Allow => {
                if matches!(
                    evaluation.risk,
                    RiskLevel::Sensitive | RiskLevel::Destructive
                ) && confirm_reason.is_none()
                {
                    confirm_reason =
                        Some("ação sensível/destrutiva exige confirmação explícita".to_string());
                }
            }
        }
    }
    let Some(reason) = confirm_reason else {
        clear_pending_profile(ocm);
        return Ok(ProfileConfirmationDecision::Ready);
    };
    if confirm_risk {
        let provided = confirmation_token
            .map(str::trim)
            .filter(|token| !token.is_empty());
        let valid = {
            let mut pending = ocm
                .pending_profile
                .lock()
                .map_err(|_| "Estado de confirmação OCM indisponível.".to_string())?;
            match pending.take() {
                Some(entry) => {
                    !entry.nonce.is_empty()
                        && Some(entry.nonce.as_str()) == provided
                        && entry.command == command
                        && entry.profile == profile
                        && now_ms <= entry.expires_at_ms
                        && target.same_window(&entry.target)
                }
                None => false,
            }
        };
        if !valid {
            return Err(
                "Confirmação em duas etapas inválida ou expirada para o perfil OCM. Solicite novamente para gerar uma nova confirmação.".to_string(),
            );
        }
        return Ok(ProfileConfirmationDecision::Ready);
    }
    let mut random = [0u8; 16];
    getrandom::fill(&mut random)
        .map_err(|err| format!("Falha ao gerar confirmação segura para o perfil OCM: {err}"))?;
    let nonce: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let expires_at_ms = now_ms.saturating_add(PROFILE_APPROVAL_TTL_MS);
    {
        let mut pending = ocm
            .pending_profile
            .lock()
            .map_err(|_| "Estado de confirmação OCM indisponível.".to_string())?;
        *pending = Some(PendingProfileApproval {
            command: command.to_string(),
            profile: profile.to_string(),
            nonce: nonce.clone(),
            expires_at_ms,
            target: target.clone(),
        });
    }
    Ok(ProfileConfirmationDecision::NeedsConfirmation {
        reason,
        nonce,
        expires_at_ms,
    })
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct OcmAutomationOutcome {
    status: String,
    profile: String,
    command: String,
    message: String,
    success: bool,
    target_title: Option<String>,
    duration_ms: u64,
    input_events: usize,
    confirmation_token: Option<String>,
    expires_in_ms: Option<u64>,
}

impl std::fmt::Debug for OcmAutomationOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let confirmation_token = self.confirmation_token.as_ref().map(|_| "<redacted>");
        f.debug_struct("OcmAutomationOutcome")
            .field("status", &self.status)
            .field("profile", &self.profile)
            .field("command", &self.command)
            .field("message", &self.message)
            .field("success", &self.success)
            .field("target_title", &self.target_title)
            .field("duration_ms", &self.duration_ms)
            .field("input_events", &self.input_events)
            .field("confirmation_token", &confirmation_token)
            .field("expires_in_ms", &self.expires_in_ms)
            .finish()
    }
}

/// Type a typed OCM profile command (`/orchestrate` or `/plan`) plus Enter into
/// the current target window using Drive (SendInput). Only Drive can type;
/// sensitive/destructive text requires a backend two-step confirmation bound
/// to the exact command, profile and target snapshot.
#[tauri::command]
async fn run_ocm_window_profile(
    profile: String,
    task: Option<String>,
    confirm_risk: Option<bool>,
    confirmation_token: Option<String>,
    webview: tauri::Webview,
    state: State<'_, AppState>,
) -> Result<OcmAutomationOutcome, String> {
    ensure_main_webview(&webview)?;
    if is_private_mode(&state) {
        return Err(
            "Modo privado ativo: automação OCM bloqueada. Desative o modo privado primeiro."
                .to_string(),
        );
    }
    let parsed_profile = OcmAutomationProfile::parse(&profile)?;
    let profile_label = parsed_profile.as_str().to_string();
    let command_text = build_ocm_slash_command(profile_label.as_str(), task.as_deref())?;
    let command_preview = truncate_chars(&redact_sensitive(&command_text), 200);
    let started = Instant::now();
    let execution = state.execution.clone();
    let (phase_guard, gate) = {
        let _mode = execution
            .mode_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let phase_guard = ExecutionPhaseGuard::begin_execution(&execution)?;
        let mode = *state
            .execution_mode
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if mode != ExecutionMode::Drive {
            clear_pending_profile(&state.ocm);
            return Err(
                "A automação de perfil OCM digita texto e pressiona Enter na janela alvo: ative o modo Drive (Preview, Guide e Background não digitam)."
                    .to_string(),
            );
        }
        let policy = state
            .safety
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .config()
            .clone();
        (phase_guard, SafetyGate::new(policy))
    };
    let target = state
        .execution
        .last_target
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
        .filter(|target| target.handle_is_valid())
        .ok_or_else(|| {
            "Nenhuma janela externa em foco registrada como alvo. Alt-tabe para a janela do OpenCode/OCM, volte ao app e tente novamente."
                .to_string()
        })?;
    let target_title = Some(target.title().to_string());
    let (type_action, enter_action) = ocm_profile_actions(&command_text);
    let actions = [type_action.clone(), enter_action.clone()];
    let now = monotonic_ms();
    // Fail closed before confirmation: an excluded target must never receive a
    // pending confirmation nonce.
    let excluded_now = state
        .privacy
        .excluded_processes
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    ensure_ocm_target_not_excluded(&target, &excluded_now)?;
    let decision = evaluate_profile_confirmation(
        &state.ocm,
        &actions,
        &command_text,
        &profile_label,
        &target,
        confirm_risk.unwrap_or(false),
        confirmation_token.as_deref(),
        &gate,
        now,
    )?;
    match decision {
        ProfileConfirmationDecision::Ready => {}
        ProfileConfirmationDecision::NeedsConfirmation {
            reason,
            nonce,
            expires_at_ms,
        } => {
            return Ok(OcmAutomationOutcome {
                status: "needs_confirmation".to_string(),
                profile: profile_label.clone(),
                command: command_preview.clone(),
                message: format!(
                    "O perfil `{profile_label}` digitará `{command_preview}` e pressionará Enter na janela \"{}\": {reason}. Clique novamente em até {}s para confirmar.",
                    target.title(),
                    PROFILE_APPROVAL_TTL_MS / 1000
                ),
                success: false,
                target_title,
                duration_ms: started.elapsed().as_millis() as u64,
                input_events: 0,
                confirmation_token: Some(nonce),
                expires_in_ms: Some(expires_at_ms.saturating_sub(now)),
            });
        }
    }
    // Re-check close to execution in case the exclusions list changed.
    let excluded_now = state
        .privacy
        .excluded_processes
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    ensure_ocm_target_not_excluded(&target, &excluded_now)?;
    let monitors = WindowsCapture::new()
        .list_monitors()
        .map_err(|err| format!("Falha ao listar monitores: {err}"))?;
    let monitor = select_monitor_for_target(&monitors, Some(target.bounds()))
        .cloned()
        .ok_or_else(|| "Nenhum monitor disponível para executar o perfil OCM.".to_string())?;
    let target_worker = target.clone();
    let actions = [type_action, enter_action];
    let (result, _phase_guard) = tauri::async_runtime::spawn_blocking(move || {
        // The phase guard travels with the worker so dropping the command
        // future cannot free the execution slot while input is still injected.
        let result = execute_action_sequence(&actions, &target_worker, &monitor)
            .map(|report| report.input_events);
        (result, phase_guard)
    })
    .await
    .map_err(|err| format!("Tarefa de execução falhou: {err}"))?;
    let duration_ms = started.elapsed().as_millis() as u64;
    match result {
        Ok(input_events) => Ok(OcmAutomationOutcome {
            status: "executed".to_string(),
            profile: profile_label.clone(),
            command: command_preview.clone(),
            message: format!(
                "Perfil OCM `{profile_label}` executado em Drive no alvo \"{}\": `{command_preview}` digitado e Enter pressionado ({input_events} eventos de input).",
                target_title.as_deref().unwrap_or("")
            ),
            success: true,
            target_title,
            duration_ms,
            input_events,
            confirmation_token: None,
            expires_in_ms: None,
        }),
        Err(err) => Err(map_input_error(err)),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct OcmLaunchOutcome {
    status: String,
    project_dir: String,
    program: String,
    pid: u32,
    message: String,
}

/// Shell-free launcher for an OpenCode window in a project directory. The
/// runner is injectable so tests never spawn a real process.
fn launch_ocm_project_with<F>(
    dir: &Path,
    program: &Path,
    runner: F,
) -> Result<OcmLaunchOutcome, String>
where
    F: FnOnce(&Path, &Path) -> Result<u32, String>,
{
    let pid = runner(program, dir).map_err(|err| {
        format!(
            "Falha ao abrir o OpenCode no projeto \"{}\": {err}",
            dir.display()
        )
    })?;
    Ok(OcmLaunchOutcome {
        status: "launched".to_string(),
        project_dir: dir.display().to_string(),
        program: program.display().to_string(),
        pid,
        message: format!(
            "OpenCode aberto no projeto \"{}\" (programa `{}`, pid {pid}). Traga a janela do OpenCode para frente e use o perfil OCM (orchestrate/plan) no modo Drive.",
            dir.display(),
            program.display()
        ),
    })
}

#[tauri::command]
fn launch_ocm_project(
    project_dir: String,
    webview: tauri::Webview,
    state: State<AppState>,
) -> Result<OcmLaunchOutcome, String> {
    ensure_main_webview(&webview)?;
    if is_private_mode(&state) {
        return Err(
            "Modo privado ativo: abertura de projeto OCM bloqueada. Desative o modo privado primeiro."
                .to_string(),
        );
    }
    let dir = resolve_project_dir(&project_dir)
        .map_err(|err| format!("Diretório de projeto inválido: {err}"))?;
    let program = std::env::var("MDA_OPENCODE_BIN")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("opencode"));
    launch_ocm_project_with(&dir, &program, |program, dir| {
        std::process::Command::new(program)
            .current_dir(dir)
            .spawn()
            .map(|child| child.id())
            .map_err(|err| {
                format!("{err}. Instale o CLI `opencode` no PATH ou defina MDA_OPENCODE_BIN.")
            })
    })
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
            // Low-level observe-only hooks detect physical user input and
            // double-Esc takeover. Registration failure is non-fatal; the
            // Ctrl+Alt+Q polling path stays active.
            let hook_app = app.handle().clone();
            match register_input_hook(move || {
                trigger_global_stop(&hook_app, "Esc 2x (hooks)");
            }) {
                Ok(guard) => {
                    let state = app.state::<AppState>();
                    match state.input_hook.lock() {
                        Ok(mut slot) => {
                            *slot = Some(guard);
                            let mut ready = state
                                .hooks_ready
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            *ready = true;
                        }
                        Err(_) => {
                            drop(guard);
                            let mut slot = state
                                .hooks_error
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            *slot = Some(
                                "Falha ao registrar os hooks de entrada: estado indisponível."
                                    .to_string(),
                            );
                        }
                    };
                }
                Err(err) => {
                    let state = app.state::<AppState>();
                    if let Ok(mut slot) = state.hooks_error.lock() {
                        *slot = Some(err);
                    };
                }
            }
            if let Some(hud) = app.get_webview_window("hud") {
                let _ = hud.set_focusable(false);
                let _ = hud.hide();
            }
            {
                let initial_state = app.state::<AppState>();
                emit_hud_state(app.handle(), &initial_state);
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
            get_voice_status,
            save_stt_api_key,
            clear_stt_api_key,
            start_voice_capture,
            stop_voice_capture,
            dry_run_intent,
            set_preview_mode,
            set_execution_mode,
            get_privacy_status,
            set_private_mode,
            set_excluded_apps,
            get_app_settings,
            set_auto_replan,
            get_onboarding_status,
            set_onboarding_completed,
            start_mcp_server,
            stop_mcp_server,
            get_mcp_server_status,
            get_ocm_mcp_preset,
            run_ocm_window_profile,
            launch_ocm_project,
            hide_overlay,
            get_overlay_payload,
            get_hud_state,
            hud_stop,
            hud_show_main,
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
        .build(tauri::generate_context!())
        .expect("error while building MultiDive AI")
        .run(|app_handle: &tauri::AppHandle, event: tauri::RunEvent| {
            if let tauri::RunEvent::Exit = event {
                // Break the AppState -> InputHookGuard / GlobalStopHotkey
                // reference cycle on exit so hooks uninstall and worker threads
                // join. Take the guards out, release each mutex, then drop.
                let state = app_handle.state::<AppState>();
                shutdown_voice_capture(&state);
                let hook_guard = state
                    .input_hook
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                let hotkey_guard = state
                    .global_hotkey
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                *state
                    .hooks_ready
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = false;
                *state
                    .hotkey_ready
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = false;
                drop(hook_guard);
                drop(hotkey_guard);
            }
        });
}

const MAX_VOICE_DURATION_MS: u64 = 30_000;
const VOICE_CHUNK_TIMEOUT_MS: u64 = 100;
const VOICE_TARGET_RATE: u32 = 16_000;
const MIN_VOICE_SAMPLES: usize = 1_600;
const VOICE_LEVEL_THRESHOLD: u8 = 12;
const VOICE_SPEECH_MIN_MS: u64 = 250;
const VOICE_SILENCE_HANG_MS: u64 = 1_200;
const VOICE_NO_SPEECH_TIMEOUT_MS: u64 = 15_000;
const VOICE_LEVEL_EMIT_INTERVAL_MS: u64 = 60;
const VOICE_PRIVACY_RECHECK_INTERVAL_MS: u64 = 500;
const VOICE_ERROR_MAX_CHARS: usize = 300;

const VOICE_PRIVATE_ERROR: &str = "Modo privado ativo: captura de voz bloqueada.";
const VOICE_EXCLUDED_ERROR: &str =
    "Captura de voz bloqueada: o app em foco está na lista de exclusões.";
const VOICE_ALREADY_ERROR: &str = "Já existe uma captura de voz em andamento.";
const VOICE_STT_MISSING_ERROR: &str = "STT não configurado: defina STT_API_KEY ou salve a chave do provedor de voz no cofre do Windows.";
const VOICE_NO_SPEECH_ERROR: &str = "Nenhuma fala detectada.";
const VOICE_CANCELLED_DETAIL: &str = "Captura de voz interrompida.";
const VOICE_EXCLUDED_CANCELLED_DETAIL: &str =
    "Captura de voz interrompida: app excluído em primeiro plano.";
const VOICE_TRANSCRIPT_DONE_DETAIL: &str = "Transcrição concluída.";
const VOICE_IDLE_DETAIL: &str = "Pronto para capturar voz (máx. 30 s).";
const VOICE_LISTENING_DETAIL: &str = "Ouvindo...";
const VOICE_PROCESSING_DETAIL: &str = "Transcrevendo áudio...";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct VoiceStatus {
    status: String,
    detail: String,
    stt_configured: bool,
    stt_provider: String,
    stt_source: String,
    capturing: bool,
    last_transcript: Option<String>,
    max_duration_ms: u64,
    error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct VoiceStateEvent {
    status: String,
    detail: String,
    error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct VoiceLevelEvent {
    level: u8,
    captured_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct VoiceTranscriptEvent {
    text: String,
    is_final: bool,
    error: Option<String>,
}

struct ActiveVoiceCapture {
    id: u64,
    cancel: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

struct VoiceInner {
    status: String,
    detail: String,
    error: Option<String>,
    last_transcript: Option<String>,
    active: Option<ActiveVoiceCapture>,
    next_id: u64,
}

impl Default for VoiceInner {
    fn default() -> Self {
        Self {
            status: "idle".to_string(),
            detail: String::new(),
            error: None,
            last_transcript: None,
            active: None,
            next_id: 0,
        }
    }
}

struct VoiceState {
    inner: Mutex<VoiceInner>,
}

impl Default for VoiceState {
    fn default() -> Self {
        Self {
            inner: Mutex::new(VoiceInner::default()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VoiceVadDecision {
    Continue,
    StopSpeechEnded,
    StopNoSpeechTimeout,
    StopMaxDuration,
}

/// Pure speech/silence tracker: detects speech after at least ~250 ms above
/// the level threshold, stops after ~1200 ms of trailing silence, and bounds
/// no-speech (~15 s) and total (~30 s) capture duration.
#[derive(Debug, Clone, Default)]
struct VoiceVad {
    total_ms: u64,
    consecutive_speech_ms: u64,
    speech_detected: bool,
    trailing_silence_ms: u64,
}

impl VoiceVad {
    fn observe(&mut self, level: u8, chunk_ms: u64) -> VoiceVadDecision {
        self.total_ms = self.total_ms.saturating_add(chunk_ms);
        if level >= VOICE_LEVEL_THRESHOLD {
            self.consecutive_speech_ms = self.consecutive_speech_ms.saturating_add(chunk_ms);
            if !self.speech_detected && self.consecutive_speech_ms >= VOICE_SPEECH_MIN_MS {
                self.speech_detected = true;
            }
            if self.speech_detected {
                self.trailing_silence_ms = 0;
            }
        } else {
            self.consecutive_speech_ms = 0;
            if self.speech_detected {
                self.trailing_silence_ms = self.trailing_silence_ms.saturating_add(chunk_ms);
            }
        }
        if self.total_ms >= MAX_VOICE_DURATION_MS {
            VoiceVadDecision::StopMaxDuration
        } else if self.speech_detected && self.trailing_silence_ms >= VOICE_SILENCE_HANG_MS {
            VoiceVadDecision::StopSpeechEnded
        } else if !self.speech_detected && self.total_ms >= VOICE_NO_SPEECH_TIMEOUT_MS {
            VoiceVadDecision::StopNoSpeechTimeout
        } else {
            VoiceVadDecision::Continue
        }
    }

    fn speech_detected(&self) -> bool {
        self.speech_detected
    }
}

fn voice_level_emit_due(elapsed_ms: u64, last_emit_ms: Option<u64>) -> bool {
    match last_emit_ms {
        None => true,
        Some(last) => elapsed_ms.saturating_sub(last) >= VOICE_LEVEL_EMIT_INTERVAL_MS,
    }
}

fn voice_privacy_recheck_due(elapsed_ms: u64, last_recheck_ms: Option<u64>) -> bool {
    match last_recheck_ms {
        None => true,
        Some(last) => elapsed_ms.saturating_sub(last) >= VOICE_PRIVACY_RECHECK_INTERVAL_MS,
    }
}

fn truncate_voice_error(input: &str, max_chars: usize) -> String {
    match input.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => input[..byte_idx].to_string(),
        None => input.to_string(),
    }
}

fn redact_after_keyword(input: &str, keyword: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(rel) = lower[cursor..].find(keyword) {
        let start = cursor + rel;
        let value_start = start + keyword.len();
        out.push_str(&input[cursor..value_start]);
        let rest = &input[value_start..];
        let ws_len = rest.len().saturating_sub(rest.trim_start().len());
        let trimmed_rest = &rest[ws_len..];
        let token_len = trimmed_rest
            .find(|ch: char| ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | '}' | ']'))
            .unwrap_or(trimmed_rest.len());
        out.push_str(&rest[..ws_len]);
        if token_len == 0 {
            cursor = value_start;
            continue;
        }
        out.push_str("[redacted]");
        cursor = value_start + ws_len + token_len;
    }
    out.push_str(&input[cursor..]);
    out
}

fn redact_sk_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(rel) = input[cursor..].find("sk-") {
        let start = cursor + rel;
        out.push_str(&input[cursor..start]);
        let rest = &input[start + "sk-".len()..];
        let token_len = rest
            .find(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-')))
            .unwrap_or(rest.len());
        if token_len == 0 {
            out.push_str("sk-");
            cursor = start + "sk-".len();
            continue;
        }
        out.push_str("[redacted]");
        cursor = start + "sk-".len() + token_len;
    }
    out.push_str(&input[cursor..]);
    out
}

fn github_token_prefix_len(rest: &str) -> Option<usize> {
    if rest.starts_with("github_pat_") {
        return Some("github_pat_".len());
    }
    let bytes = rest.as_bytes();
    if bytes.len() >= 4
        && bytes[0] == b'g'
        && bytes[1] == b'h'
        && matches!(bytes[2], b'p' | b'o' | b'u' | b's' | b'r')
        && bytes[3] == b'_'
    {
        return Some(4);
    }
    None
}

/// Redact GitHub tokens (`ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_`, `github_pat_`
/// followed by at least 8 token characters) without echoing any token part.
fn redact_github_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    while cursor < input.len() {
        let rest = &input[cursor..];
        if let Some(prefix_len) = github_token_prefix_len(rest) {
            let boundary = cursor == 0 || {
                let previous = input[..cursor].chars().next_back().unwrap_or(' ');
                !(previous.is_ascii_alphanumeric() || previous == '_')
            };
            if boundary {
                let tail = &rest[prefix_len..];
                let tail_len = tail
                    .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                    .unwrap_or(tail.len());
                if tail_len >= 8 {
                    out.push_str("[redacted]");
                    cursor += prefix_len + tail_len;
                    continue;
                }
            }
        }
        if let Some(ch) = rest.chars().next() {
            out.push(ch);
            cursor += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

/// Sanitize an error string before it is stored or emitted: redacts the API
/// key, `Bearer`/`xi-api-key`/`Authorization` values, `sk-...` tokens and
/// GitHub tokens, collapses control characters/whitespace and truncates the
/// result.
fn sanitize_voice_error(input: &str, api_key: Option<&str>) -> String {
    let mut text = input.to_string();
    if let Some(key) = api_key.map(str::trim).filter(|key| !key.is_empty()) {
        text = text.replace(key, "[redacted]");
    }
    text = redact_after_keyword(&text, "bearer ");
    text = redact_after_keyword(&text, "xi-api-key:");
    text = redact_after_keyword(&text, "authorization:");
    text = redact_sk_tokens(&text);
    text = redact_github_tokens(&text);
    let cleaned: String = text
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim();
    if trimmed.is_empty() {
        return "Erro desconhecido na captura de voz.".to_string();
    }
    truncate_voice_error(trimmed, VOICE_ERROR_MAX_CHARS)
}

fn stored_stt_key() -> Option<String> {
    WindowsSecretStore.get(SecretKind::SttApiKey).ok().flatten()
}

fn resolve_voice_stt_config() -> SttConfig {
    let env_config = SttConfig::from_env_with_stored_key(None);
    if env_config.key().is_some() {
        return env_config;
    }
    SttConfig::from_env_with_stored_key(stored_stt_key())
}

fn voice_stt_config_error(config: &SttConfig) -> Option<String> {
    if config.key().is_none() {
        return Some(VOICE_STT_MISSING_ERROR.to_string());
    }
    match config.validate() {
        Ok(()) => None,
        Err(ProviderError::MissingSttApiKey) => Some(VOICE_STT_MISSING_ERROR.to_string()),
        Err(err) => Some(format!(
            "Configuração de STT inválida: {}",
            sanitize_voice_error(&err.to_string(), config.key())
        )),
    }
}

fn voice_stt_status(config: &SttConfig) -> (bool, String, String) {
    (
        voice_stt_config_error(config).is_none(),
        config.provider.as_str().to_string(),
        config.key_source.as_str().to_string(),
    )
}

fn voice_capture_preflight(
    private_mode: bool,
    excluded_foreground: bool,
    already_capturing: bool,
) -> Result<(), &'static str> {
    if private_mode {
        return Err(VOICE_PRIVATE_ERROR);
    }
    if excluded_foreground {
        return Err(VOICE_EXCLUDED_ERROR);
    }
    if already_capturing {
        return Err(VOICE_ALREADY_ERROR);
    }
    Ok(())
}

fn voice_status_detail(
    private_mode: bool,
    status: &str,
    runtime_detail: &str,
    config_error: Option<&str>,
) -> String {
    if matches!(status, "error" | "listening" | "processing") && !runtime_detail.is_empty() {
        return runtime_detail.to_string();
    }
    if private_mode {
        return VOICE_PRIVATE_ERROR.to_string();
    }
    if let Some(error) = config_error {
        return error.to_string();
    }
    if !runtime_detail.is_empty() {
        return runtime_detail.to_string();
    }
    VOICE_IDLE_DETAIL.to_string()
}

fn voice_status_snapshot(state: &AppState, config: &SttConfig) -> VoiceStatus {
    let private_mode = is_private_mode(state);
    let config_error = voice_stt_config_error(config);
    let (configured, provider, source) = voice_stt_status(config);
    let (status, runtime_detail, error, last_transcript, capturing) = {
        let inner = state
            .voice
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (
            inner.status.clone(),
            inner.detail.clone(),
            inner.error.clone(),
            inner.last_transcript.clone(),
            inner.active.is_some(),
        )
    };
    let detail = voice_status_detail(
        private_mode,
        &status,
        &runtime_detail,
        config_error.as_deref(),
    );
    let error = if private_mode && status == "idle" {
        None
    } else {
        error
    };
    // Fail closed: never hand a stale transcript to a concurrent
    // `get_voice_status` while private mode is active.
    let last_transcript = if private_mode { None } else { last_transcript };
    VoiceStatus {
        status,
        detail,
        stt_configured: configured,
        stt_provider: provider,
        stt_source: source,
        capturing,
        last_transcript,
        max_duration_ms: MAX_VOICE_DURATION_MS,
        error,
    }
}

fn emit_voice_event<T: Serialize>(app: &AppHandle, event: &str, payload: &T) {
    // Main-window-only delivery: never fall back to a global broadcast.
    let _ = app.emit_to("main", event, payload);
}

fn emit_voice_state(app: &AppHandle, status: &str, detail: &str, error: Option<&str>) {
    let payload = VoiceStateEvent {
        status: status.to_string(),
        detail: detail.to_string(),
        error: error.map(str::to_string),
    };
    emit_voice_event(app, "voice://state", &payload);
}

fn emit_voice_level(app: &AppHandle, level: u8, captured_ms: u64) {
    let payload = VoiceLevelEvent { level, captured_ms };
    emit_voice_event(app, "voice://level", &payload);
}

fn emit_voice_transcript(app: &AppHandle, text: &str, is_final: bool, error: Option<&str>) {
    let payload = VoiceTranscriptEvent {
        text: text.to_string(),
        is_final,
        error: error.map(str::to_string),
    };
    emit_voice_event(app, "voice://transcript", &payload);
}

fn voice_is_owner(inner: &VoiceInner, id: u64) -> bool {
    inner.active.as_ref().is_some_and(|active| active.id == id)
}

fn voice_private_mode_active(privacy: &PrivacyState) -> bool {
    *privacy
        .private_mode
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn finish_voice_success(
    app: &AppHandle,
    shared: &VoiceState,
    privacy: &PrivacyState,
    id: u64,
    text: String,
) -> bool {
    let (join, text, emit) = {
        let mut inner = shared
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !voice_is_owner(&inner, id) {
            return false;
        }
        let cancelled = inner
            .active
            .as_ref()
            .is_some_and(|active| active.cancel.load(Ordering::SeqCst));
        let join = inner.active.take().and_then(|active| active.join);
        if cancelled || voice_private_mode_active(privacy) {
            // Cancelled or private mode enabled while transcription was in
            // flight: discard the transcript and never emit a stale status.
            inner.status = "idle".to_string();
            inner.detail = VOICE_CANCELLED_DETAIL.to_string();
            inner.error = None;
            (join, text, false)
        } else {
            inner.status = "idle".to_string();
            inner.detail = VOICE_TRANSCRIPT_DONE_DETAIL.to_string();
            inner.error = None;
            inner.last_transcript = Some(text.clone());
            (join, text, true)
        }
    };
    // Dropping the worker's own JoinHandle just detaches it; never join self.
    drop(join);
    if !emit || voice_private_mode_active(privacy) {
        return false;
    }
    emit_voice_transcript(app, &text, true, None);
    emit_voice_state(app, "idle", VOICE_TRANSCRIPT_DONE_DETAIL, None);
    true
}

fn finish_voice_error(
    app: &AppHandle,
    shared: &VoiceState,
    privacy: &PrivacyState,
    id: u64,
    detail: &str,
    transcript_final_error: bool,
) -> bool {
    let (join, emit, emit_transcript) = {
        let mut inner = shared
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !voice_is_owner(&inner, id) {
            return false;
        }
        let cancelled = inner
            .active
            .as_ref()
            .is_some_and(|active| active.cancel.load(Ordering::SeqCst));
        let join = inner.active.take().and_then(|active| active.join);
        if cancelled || voice_private_mode_active(privacy) {
            inner.status = "idle".to_string();
            inner.detail = VOICE_CANCELLED_DETAIL.to_string();
            inner.error = None;
            (join, false, false)
        } else {
            inner.status = "error".to_string();
            inner.detail = detail.to_string();
            inner.error = Some(detail.to_string());
            (join, true, transcript_final_error)
        }
    };
    drop(join);
    if !emit || voice_private_mode_active(privacy) {
        return false;
    }
    emit_voice_state(app, "error", detail, Some(detail));
    if emit_transcript {
        emit_voice_transcript(app, "", true, Some(detail));
    }
    true
}

fn finish_voice_cancelled(
    app: &AppHandle,
    shared: &VoiceState,
    privacy: &PrivacyState,
    id: u64,
    detail: &str,
) -> bool {
    let (join, emit) = {
        let mut inner = shared
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !voice_is_owner(&inner, id) {
            return false;
        }
        let join = inner.active.take().and_then(|active| active.join);
        inner.status = "idle".to_string();
        inner.detail = detail.to_string();
        inner.error = None;
        let emit = !voice_private_mode_active(privacy);
        (join, emit)
    };
    drop(join);
    if emit && !voice_private_mode_active(privacy) {
        emit_voice_state(app, "idle", detail, None);
    }
    true
}

/// Hard-cancel the active voice capture (global stop/private mode): stop the
/// microphone, drop audio without transcribing, clear the active handle and
/// emit an idle state. A worker blocked in an STT request is detached instead
/// of joined so global stop never waits for a slow network call; its result is
/// discarded by the cancel flag/ownership check.
fn cancel_voice_capture_hard_inner(
    app: &AppHandle,
    voice: &VoiceState,
    privacy: &PrivacyState,
    detail: &str,
) {
    let (active, should_join, emit) = {
        let mut inner = voice
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(active) = inner.active.take() else {
            return;
        };
        // Store cancel while holding the voice lock so a worker racing into
        // finish_voice_success/error observes it together with the ownership
        // transition (closes the private-mode transcript race).
        active.cancel.store(true, Ordering::SeqCst);
        let should_join = inner.status != "processing";
        inner.status = "idle".to_string();
        inner.detail = detail.to_string();
        inner.error = None;
        // In private mode the frontend resets its own UI; suppress the idle
        // event just like finish_voice_cancelled does.
        let emit = !voice_private_mode_active(privacy);
        (active, should_join, emit)
    };
    if emit {
        emit_voice_state(app, "idle", detail, None);
    }
    if should_join {
        if let Some(join) = active.join {
            let _ = join.join();
        }
    } else {
        drop(active.join);
    }
}

fn cancel_voice_capture_hard(app: &AppHandle, state: &AppState, detail: &str) {
    cancel_voice_capture_hard_inner(app, &state.voice, &state.privacy, detail);
}

fn clear_voice_transcript(state: &AppState) {
    let mut inner = state
        .voice
        .inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    inner.last_transcript = None;
}

/// Pure shutdown decision: only a worker still in the cancellable capture loop
/// is safe to join. A worker in `processing` may be blocked in a slow STT
/// network call (up to ~40 s) and must be detached instead.
fn shutdown_should_join(status: &str) -> bool {
    status != "processing"
}

/// Take the active voice capture for shutdown, storing cancel and clearing
/// active/state under a single voice lock. Returns `(active, should_join)`.
fn take_voice_capture_for_shutdown(
    voice: &VoiceState,
    detail: &str,
) -> Option<(ActiveVoiceCapture, bool)> {
    let mut inner = voice
        .inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let active = inner.active.take()?;
    active.cancel.store(true, Ordering::SeqCst);
    let should_join = shutdown_should_join(&inner.status);
    inner.status = "idle".to_string();
    inner.detail = detail.to_string();
    inner.error = None;
    Some((active, should_join))
}

fn shutdown_voice_capture(state: &AppState) {
    if let Some((active, should_join)) =
        take_voice_capture_for_shutdown(&state.voice, VOICE_CANCELLED_DETAIL)
    {
        if should_join {
            if let Some(join) = active.join {
                let _ = join.join();
            }
        } else {
            // Detach an in-flight transcription worker instead of blocking exit.
            drop(active.join);
        }
    }
}

/// Drop guard that clears voice ownership if the worker unwinds before a
/// finish helper runs, so a panic never leaves a phantom active capture.
struct VoiceWorkerCleanup<'a> {
    shared: &'a VoiceState,
    id: u64,
}

impl Drop for VoiceWorkerCleanup<'_> {
    fn drop(&mut self) {
        let mut inner = self
            .shared
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if voice_is_owner(&inner, self.id) {
            inner.active = None;
            inner.status = "idle".to_string();
            inner.detail = VOICE_CANCELLED_DETAIL.to_string();
            inner.error = None;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_voice_capture_worker(
    app: AppHandle,
    shared: Arc<VoiceState>,
    privacy: Arc<PrivacyState>,
    config: SttConfig,
    id: u64,
    cancel: Arc<AtomicBool>,
    stop_requested: Arc<AtomicBool>,
) {
    let _cleanup = VoiceWorkerCleanup {
        shared: &shared,
        id,
    };
    let mut capture = WasapiCapture::new();
    if cancel.load(Ordering::SeqCst) || voice_private_mode_active(&privacy) {
        // Cancelled/private before start: never touch the microphone.
        finish_voice_cancelled(&app, &shared, &privacy, id, VOICE_CANCELLED_DETAIL);
        return;
    }
    if let Err(err) = capture.start() {
        let message = sanitize_voice_error(
            &format!("Falha ao iniciar a captura de voz: {err}"),
            config.key(),
        );
        finish_voice_error(&app, &shared, &privacy, id, &message, false);
        return;
    }
    if cancel.load(Ordering::SeqCst) || voice_private_mode_active(&privacy) {
        // Cancelled/private while starting: stop, drop capture and do not process.
        let _ = capture.stop();
        drop(capture);
        finish_voice_cancelled(&app, &shared, &privacy, id, VOICE_CANCELLED_DETAIL);
        return;
    }
    let max_samples = (MAX_VOICE_DURATION_MS as usize) * (VOICE_TARGET_RATE as usize) / 1000;
    let mut samples: Vec<i16> = Vec::new();
    let mut captured_ms: u64 = 0;
    let mut last_level_emit_ms: Option<u64> = None;
    let mut last_privacy_recheck_ms: Option<u64> = None;
    let mut vad = VoiceVad::default();
    let started_at = Instant::now();

    loop {
        if cancel.load(Ordering::SeqCst) {
            let _ = capture.stop();
            samples.fill(0);
            samples.clear();
            finish_voice_cancelled(&app, &shared, &privacy, id, VOICE_CANCELLED_DETAIL);
            return;
        }
        if voice_private_mode_active(&privacy) {
            let _ = capture.stop();
            samples.fill(0);
            samples.clear();
            finish_voice_cancelled(&app, &shared, &privacy, id, VOICE_CANCELLED_DETAIL);
            return;
        }
        if stop_requested.load(Ordering::SeqCst) {
            break;
        }
        let elapsed_wall_ms = started_at.elapsed().as_millis() as u64;
        if voice_privacy_recheck_due(elapsed_wall_ms, last_privacy_recheck_ms) {
            last_privacy_recheck_ms = Some(elapsed_wall_ms);
            let (private_now, excluded_now) = {
                let state = app.state::<AppState>();
                (is_private_mode(&state), foreground_excluded(&state))
            };
            if private_now {
                let _ = capture.stop();
                samples.fill(0);
                samples.clear();
                finish_voice_cancelled(&app, &shared, &privacy, id, VOICE_CANCELLED_DETAIL);
                return;
            }
            if excluded_now {
                let _ = capture.stop();
                samples.fill(0);
                samples.clear();
                finish_voice_cancelled(
                    &app,
                    &shared,
                    &privacy,
                    id,
                    VOICE_EXCLUDED_CANCELLED_DETAIL,
                );
                return;
            }
        }
        if elapsed_wall_ms >= MAX_VOICE_DURATION_MS || samples.len() >= max_samples {
            break;
        }
        if !vad.speech_detected() && elapsed_wall_ms >= VOICE_NO_SPEECH_TIMEOUT_MS {
            break;
        }
        match capture.read_chunk(Duration::from_millis(VOICE_CHUNK_TIMEOUT_MS)) {
            Ok(Some(chunk)) => {
                if chunk.samples.is_empty() {
                    continue;
                }
                let level = rms_level(&chunk.samples);
                let chunk_ms = ((chunk.samples.len() as u64) * 1000
                    / u64::from(chunk.sample_rate.max(1)))
                .max(1);
                captured_ms = captured_ms
                    .saturating_add(chunk_ms)
                    .min(MAX_VOICE_DURATION_MS);
                if voice_level_emit_due(captured_ms, last_level_emit_ms) {
                    last_level_emit_ms = Some(captured_ms);
                    emit_voice_level(&app, level, captured_ms);
                }
                let remaining = max_samples.saturating_sub(samples.len());
                let take = chunk.samples.len().min(remaining);
                samples.extend_from_slice(&chunk.samples[..take]);
                match vad.observe(level, chunk_ms) {
                    VoiceVadDecision::Continue => {}
                    VoiceVadDecision::StopSpeechEnded
                    | VoiceVadDecision::StopNoSpeechTimeout
                    | VoiceVadDecision::StopMaxDuration => break,
                }
                if take == 0 || samples.len() >= max_samples {
                    break;
                }
            }
            Ok(None) => {}
            Err(err) => {
                samples.fill(0);
                samples.clear();
                let message =
                    sanitize_voice_error(&format!("Falha na captura de voz: {err}"), config.key());
                finish_voice_error(&app, &shared, &privacy, id, &message, false);
                return;
            }
        }
    }

    let _ = capture.stop();
    drop(capture);
    if cancel.load(Ordering::SeqCst) {
        samples.fill(0);
        finish_voice_cancelled(&app, &shared, &privacy, id, VOICE_CANCELLED_DETAIL);
        return;
    }
    {
        let inner = shared
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !voice_is_owner(&inner, id) {
            samples.fill(0);
            return;
        }
    }
    if !vad.speech_detected() || samples.len() < MIN_VOICE_SAMPLES {
        samples.fill(0);
        finish_voice_error(&app, &shared, &privacy, id, VOICE_NO_SPEECH_ERROR, false);
        return;
    }
    // Re-check before encoding so a cancel/private transition never reaches
    // processing or the network. The lock is never held across encode/upload.
    if cancel.load(Ordering::SeqCst) || voice_private_mode_active(&privacy) {
        samples.fill(0);
        samples.clear();
        finish_voice_cancelled(&app, &shared, &privacy, id, VOICE_CANCELLED_DETAIL);
        return;
    }
    let mut wav = encode_wav_pcm16(&samples, VOICE_TARGET_RATE);
    samples.fill(0);
    samples.clear();
    if cancel.load(Ordering::SeqCst) || voice_private_mode_active(&privacy) {
        wav.fill(0);
        drop(wav);
        finish_voice_cancelled(&app, &shared, &privacy, id, VOICE_CANCELLED_DETAIL);
        return;
    }
    {
        let mut inner = shared
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !voice_is_owner(&inner, id) {
            drop(inner);
            wav.fill(0);
            drop(wav);
            return;
        }
        if cancel.load(Ordering::SeqCst) || voice_private_mode_active(&privacy) {
            drop(inner);
            wav.fill(0);
            drop(wav);
            finish_voice_cancelled(&app, &shared, &privacy, id, VOICE_CANCELLED_DETAIL);
            return;
        }
        inner.status = "processing".to_string();
        inner.detail = VOICE_PROCESSING_DETAIL.to_string();
        inner.error = None;
    }
    emit_voice_state(&app, "processing", VOICE_PROCESSING_DETAIL, None);
    let result = transcribe_audio(&config, &wav);
    wav.fill(0);
    drop(wav);
    if cancel.load(Ordering::SeqCst) || voice_private_mode_active(&privacy) {
        finish_voice_cancelled(&app, &shared, &privacy, id, VOICE_CANCELLED_DETAIL);
        return;
    }
    match result {
        Ok(text) => {
            finish_voice_success(&app, &shared, &privacy, id, text);
        }
        Err(err) => {
            let message =
                sanitize_voice_error(&format!("Falha na transcrição: {err}"), config.key());
            finish_voice_error(&app, &shared, &privacy, id, &message, true);
        }
    }
}

#[tauri::command]
fn get_voice_status(
    state: State<AppState>,
    webview: tauri::Webview,
) -> Result<VoiceStatus, String> {
    ensure_main_webview(&webview)?;
    let config = resolve_voice_stt_config();
    Ok(voice_status_snapshot(&state, &config))
}

#[tauri::command]
fn save_stt_api_key(
    key: String,
    state: State<AppState>,
    webview: tauri::Webview,
) -> Result<VoiceStatus, String> {
    ensure_main_webview(&webview)?;
    let normalized = validate_stt_api_key(&key)?;
    WindowsSecretStore
        .set(SecretKind::SttApiKey, &normalized)
        .map_err(|err| format!("Falha ao salvar a chave de voz no cofre do Windows: {err}"))?;
    let config = resolve_voice_stt_config();
    Ok(voice_status_snapshot(&state, &config))
}

#[tauri::command]
fn clear_stt_api_key(
    state: State<AppState>,
    webview: tauri::Webview,
) -> Result<VoiceStatus, String> {
    ensure_main_webview(&webview)?;
    WindowsSecretStore
        .delete(SecretKind::SttApiKey)
        .map_err(|err| format!("Falha ao remover a chave de voz do cofre do Windows: {err}"))?;
    let config = resolve_voice_stt_config();
    Ok(voice_status_snapshot(&state, &config))
}

#[tauri::command]
fn start_voice_capture(
    app: AppHandle,
    state: State<AppState>,
    webview: tauri::Webview,
) -> Result<VoiceStatus, String> {
    ensure_main_webview(&webview)?;
    let private_mode = is_private_mode(&state);
    let excluded_foreground = if private_mode {
        false
    } else {
        foreground_excluded(&state)
    };
    let already_capturing = {
        let inner = state
            .voice
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.active.is_some()
    };
    voice_capture_preflight(private_mode, excluded_foreground, already_capturing)
        .map_err(str::to_string)?;
    let config = resolve_voice_stt_config();
    if let Some(error) = voice_stt_config_error(&config) {
        return Err(error);
    }
    if !WasapiCapture::is_supported() {
        return Err("Captura de voz indisponível nesta plataforma.".to_string());
    }
    let config_for_status = config.clone();

    let (id, cancel, stop_flag) = {
        let mut inner = state
            .voice
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.active.is_some() {
            return Err(VOICE_ALREADY_ERROR.to_string());
        }
        let id = inner.next_id.wrapping_add(1).max(1);
        inner.next_id = id;
        let cancel = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::new(AtomicBool::new(false));
        inner.active = Some(ActiveVoiceCapture {
            id,
            cancel: cancel.clone(),
            stop: stop_flag.clone(),
            join: None,
        });
        inner.status = "listening".to_string();
        inner.detail = VOICE_LISTENING_DETAIL.to_string();
        inner.error = None;
        // A new capture invalidates the previous transcript.
        inner.last_transcript = None;
        (id, cancel, stop_flag)
    };
    if is_private_mode(&state) {
        // Narrow the TOCTOU window: private mode toggled after the preflight
        // but before the capture was registered as active.
        cancel_voice_capture_hard(&app, &state, VOICE_CANCELLED_DETAIL);
        return Err(VOICE_PRIVATE_ERROR.to_string());
    }
    emit_voice_state(&app, "listening", VOICE_LISTENING_DETAIL, None);

    let voice_for_thread = state.voice.clone();
    let privacy_for_thread = state.privacy.clone();
    let app_for_thread = app.clone();
    let cancel_for_thread = cancel.clone();
    let stop_for_thread = stop_flag.clone();
    let spawn = std::thread::Builder::new()
        .name("mda-voice-capture".to_string())
        .spawn(move || {
            run_voice_capture_worker(
                app_for_thread,
                voice_for_thread,
                privacy_for_thread,
                config,
                id,
                cancel_for_thread,
                stop_for_thread,
            );
        });
    match spawn {
        Ok(handle) => {
            let orphan = {
                let mut inner = state
                    .voice
                    .inner
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match inner.active.as_mut() {
                    Some(active) if active.id == id => {
                        active.join = Some(handle);
                        None
                    }
                    _ => Some(handle),
                }
            };
            if let Some(handle) = orphan {
                cancel.store(true, Ordering::SeqCst);
                let _ = handle.join();
            }
        }
        Err(err) => {
            let message = sanitize_voice_error(
                &format!("Falha ao iniciar a thread de captura de voz: {err}"),
                config_for_status.key(),
            );
            let updated = {
                let mut inner = state
                    .voice
                    .inner
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if inner.active.as_ref().is_some_and(|active| active.id == id) {
                    inner.active = None;
                    inner.status = "error".to_string();
                    inner.detail = message.clone();
                    inner.error = Some(message.clone());
                    true
                } else {
                    false
                }
            };
            if updated {
                emit_voice_state(&app, "error", &message, Some(&message));
            }
            return Err(message);
        }
    }
    Ok(voice_status_snapshot(&state, &config_for_status))
}

#[tauri::command]
fn stop_voice_capture(
    _app: AppHandle,
    state: State<AppState>,
    webview: tauri::Webview,
) -> Result<VoiceStatus, String> {
    ensure_main_webview(&webview)?;
    {
        let inner = state
            .voice
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(active) = inner.active.as_ref() {
            active.stop.store(true, Ordering::SeqCst);
        }
    }
    let config = resolve_voice_stt_config();
    Ok(voice_status_snapshot(&state, &config))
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
            onboarding_completed: true,
        };
        save_settings_to_path(&path, &settings).unwrap();
        let loaded = load_settings_from_path(&path);
        assert_eq!(loaded.excluded_processes, vec!["notepad.exe"]);
        assert!(loaded.auto_replan);
        assert!(loaded.onboarding_completed);

        std::fs::write(
            &path,
            r#"{"excludedProcesses":["C:\\evil.exe","ok.exe","ok"],"autoReplan":false}"#,
        )
        .unwrap();
        let loaded = load_settings_from_path(&path);
        assert_eq!(loaded.excluded_processes, vec!["ok.exe"]);
        assert!(!loaded.auto_replan);
        assert!(
            !loaded.onboarding_completed,
            "legacy JSON missing onboardingCompleted must default to false"
        );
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
    fn client_token_is_sanitized_or_random() {
        let fallback_a = normalize_client_token(None).unwrap();
        let fallback_b = normalize_client_token(Some("   ".into())).unwrap();
        assert!(fallback_a.starts_with("plan-"));
        assert!(fallback_b.starts_with("plan-"));
        assert_eq!(fallback_a.len(), "plan-".len() + 16);
        assert_ne!(fallback_a, fallback_b);
        assert_ne!(fallback_a, "plan-42");
        assert_ne!(fallback_b, "plan-9");
        assert!(fallback_a
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.')));
        assert_eq!(
            normalize_client_token(Some("abc-123_./X Y<script>".into())).unwrap(),
            "abc-123_.XYscript"
        );
        assert_eq!(
            normalize_client_token(Some("a".repeat(100))).unwrap().len(),
            64
        );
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
            origin: PlanOrigin::Ui,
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
        let preview = tauri::async_runtime::block_on(capture_screen_preview_impl(
            None,
            None,
            Some(1280),
            Some(78),
        ))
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

    #[test]
    fn onboarding_status_serializes_camel_case() {
        let status = OnboardingStatus {
            completed: true,
            api_key_present: false,
            api_key_source: "missing",
            execution_mode: "preview",
            preview_only: true,
            global_hotkey: "Ctrl+Alt+Q".to_string(),
            hooks_ready: true,
            hooks_detail: "ativos".to_string(),
        };
        let value = serde_json::to_value(&status).unwrap();
        for key in [
            "completed",
            "apiKeyPresent",
            "apiKeySource",
            "executionMode",
            "previewOnly",
            "globalHotkey",
            "hooksReady",
            "hooksDetail",
        ] {
            assert!(value.get(key).is_some(), "missing camelCase key {key}");
        }
        assert!(value.get("api_key_present").is_none());
        assert_eq!(value["hooksDetail"], "ativos");

        let state = AppState::default();
        let (ready, detail) = hooks_status_of(&state);
        assert!(!ready);
        assert_eq!(detail, "indisponíveis");
    }

    #[test]
    fn mcp_stopped_status_is_safe_and_omits_token() {
        let status = mcp_status_of(&AppState::default());
        assert!(!status.running);
        assert!(status.port.is_none());
        assert!(status.url.is_none());
        assert!(!status.token_configured);
        assert!(status.detail.contains("Desligado"));
        let value = serde_json::to_value(&status).unwrap();
        assert_eq!(value["running"], false);
        assert_eq!(value["tokenConfigured"], false);
        assert!(value.get("token").is_none());
        assert!(value.get("tokenPrefix").is_none());
        assert!(value.get("token_configured").is_none());
        assert!(value.get("url").is_some());
    }

    #[test]
    fn ocm_automation_outcome_serializes_camel_case() {
        let outcome = OcmAutomationOutcome {
            status: "executed".to_string(),
            profile: "plan".to_string(),
            command: "/plan".to_string(),
            message: "ok".to_string(),
            success: true,
            target_title: Some("OpenCode".to_string()),
            duration_ms: 12,
            input_events: 3,
            confirmation_token: None,
            expires_in_ms: None,
        };
        let value = serde_json::to_value(&outcome).unwrap();
        assert_eq!(value["status"], "executed");
        assert_eq!(value["profile"], "plan");
        assert_eq!(value["targetTitle"], "OpenCode");
        assert_eq!(value["durationMs"], 12);
        assert_eq!(value["inputEvents"], 3);
        assert_eq!(value["success"], true);
        assert!(value.get("confirmationToken").is_some());
        assert!(value.get("expiresInMs").is_some());
        assert!(value.get("confirmation_token").is_none());
        assert!(value.get("input_events").is_none());
    }

    fn profile_target() -> ExternalTarget {
        ExternalTarget::for_test_with_process(100, 4242, "OpenCode", "opencode.exe")
    }

    fn profile_actions_for(command: &str) -> Vec<Action> {
        let (type_action, enter_action) = ocm_profile_actions(command);
        vec![type_action, enter_action]
    }

    #[test]
    fn ocm_profile_actions_build_type_then_enter_and_respect_gate() {
        let (type_action, enter_action) = ocm_profile_actions("/plan ok");
        assert_eq!(type_action.kind, ActionKind::Type);
        assert_eq!(type_action.text.as_deref(), Some("/plan ok"));
        assert_eq!(enter_action.kind, ActionKind::Key);
        assert_eq!(enter_action.key.as_deref(), Some("enter"));
        let gate = live_gate();
        assert!(matches!(
            gate.evaluate(&type_action).verdict,
            Verdict::Allow
        ));
        assert!(matches!(
            gate.evaluate(&enter_action).verdict,
            Verdict::Allow
        ));
        let (blocked, _) = ocm_profile_actions("rm -rf /");
        let evaluation = gate.evaluate(&blocked);
        assert_eq!(evaluation.risk, RiskLevel::Blocked);
        assert!(matches!(evaluation.verdict, Verdict::Block { .. }));
    }

    #[test]
    fn ocm_profile_confirmation_requires_two_steps_and_consumes_nonce() {
        let ocm = OcmState::default();
        let gate = live_gate();
        let target = profile_target();
        let command = "/plan meu token é abc";
        let actions = profile_actions_for(command);
        let first = evaluate_profile_confirmation(
            &ocm, &actions, command, "plan", &target, false, None, &gate, 1000,
        )
        .unwrap();
        let nonce = match first {
            ProfileConfirmationDecision::NeedsConfirmation {
                reason,
                nonce,
                expires_at_ms,
            } => {
                assert!(!reason.is_empty());
                assert_eq!(nonce.len(), 32);
                assert_eq!(expires_at_ms, 1000 + PROFILE_APPROVAL_TTL_MS);
                nonce
            }
            ProfileConfirmationDecision::Ready => panic!("expected confirmation"),
        };
        assert!(ocm.pending_profile.lock().unwrap().is_some());

        // confirm_risk=true without a token is rejected and consumes pending.
        assert!(evaluate_profile_confirmation(
            &ocm, &actions, command, "plan", &target, true, None, &gate, 1001
        )
        .is_err());
        assert!(ocm.pending_profile.lock().unwrap().is_none());

        let second = evaluate_profile_confirmation(
            &ocm, &actions, command, "plan", &target, false, None, &gate, 2000,
        )
        .unwrap();
        let nonce2 = match second {
            ProfileConfirmationDecision::NeedsConfirmation { nonce, .. } => nonce,
            ProfileConfirmationDecision::Ready => panic!("expected confirmation"),
        };
        assert_ne!(nonce, nonce2);
        let ready = evaluate_profile_confirmation(
            &ocm,
            &actions,
            command,
            "plan",
            &target,
            true,
            Some(&nonce2),
            &gate,
            2001,
        )
        .unwrap();
        assert!(matches!(ready, ProfileConfirmationDecision::Ready));
        assert!(ocm.pending_profile.lock().unwrap().is_none());

        // Single-use: replaying the nonce fails and leaves pending cleared.
        assert!(evaluate_profile_confirmation(
            &ocm,
            &actions,
            command,
            "plan",
            &target,
            true,
            Some(&nonce2),
            &gate,
            2002
        )
        .is_err());
        assert!(ocm.pending_profile.lock().unwrap().is_none());
    }

    #[test]
    fn ocm_profile_confirmation_rejects_wrong_expired_changed_or_blocked() {
        let ocm = OcmState::default();
        let gate = live_gate();
        let target = profile_target();
        let command = "/plan meu token é abc";
        let actions = profile_actions_for(command);
        let issue = |ocm: &OcmState, now: u64| -> String {
            match evaluate_profile_confirmation(
                ocm, &actions, command, "plan", &target, false, None, &gate, now,
            )
            .unwrap()
            {
                ProfileConfirmationDecision::NeedsConfirmation { nonce, .. } => nonce,
                ProfileConfirmationDecision::Ready => panic!("expected confirmation"),
            }
        };

        let nonce = issue(&ocm, 1000);
        assert!(evaluate_profile_confirmation(
            &ocm,
            &actions,
            command,
            "plan",
            &target,
            true,
            Some("wrong"),
            &gate,
            1001
        )
        .is_err());
        assert!(ocm.pending_profile.lock().unwrap().is_none());

        let nonce_expired = issue(&ocm, 1000);
        assert!(evaluate_profile_confirmation(
            &ocm,
            &actions,
            command,
            "plan",
            &target,
            true,
            Some(&nonce_expired),
            &gate,
            1000 + PROFILE_APPROVAL_TTL_MS + 1
        )
        .is_err());
        assert!(ocm.pending_profile.lock().unwrap().is_none());

        let nonce_profile = issue(&ocm, 1000);
        assert!(evaluate_profile_confirmation(
            &ocm,
            &actions,
            command,
            "orchestrate",
            &target,
            true,
            Some(&nonce_profile),
            &gate,
            1001
        )
        .is_err());
        assert!(ocm.pending_profile.lock().unwrap().is_none());

        let nonce_command = issue(&ocm, 1000);
        assert!(evaluate_profile_confirmation(
            &ocm,
            &actions,
            "/plan outro",
            "plan",
            &target,
            true,
            Some(&nonce_command),
            &gate,
            1001
        )
        .is_err());
        assert!(ocm.pending_profile.lock().unwrap().is_none());

        let nonce_target = issue(&ocm, 1000);
        let other_target =
            ExternalTarget::for_test_with_process(200, 4242, "OpenCode", "opencode.exe");
        assert!(!target.same_window(&other_target));
        assert!(evaluate_profile_confirmation(
            &ocm,
            &actions,
            command,
            "plan",
            &other_target,
            true,
            Some(&nonce_target),
            &gate,
            1001
        )
        .is_err());
        assert!(ocm.pending_profile.lock().unwrap().is_none());

        // Safe flow clears any stale pending approval.
        let safe_command = "/orchestrate corrigir build";
        let safe_actions = profile_actions_for(safe_command);
        let _stale = issue(&ocm, 5000);
        assert!(ocm.pending_profile.lock().unwrap().is_some());
        let decision = evaluate_profile_confirmation(
            &ocm,
            &safe_actions,
            safe_command,
            "orchestrate",
            &target,
            false,
            None,
            &gate,
            5001,
        )
        .unwrap();
        assert!(matches!(decision, ProfileConfirmationDecision::Ready));
        assert!(ocm.pending_profile.lock().unwrap().is_none());

        // Blocked text never runs and clears pending.
        let blocked_command = "/plan rm -rf /";
        let blocked_actions = profile_actions_for(blocked_command);
        let _stale = issue(&ocm, 6000);
        let err = evaluate_profile_confirmation(
            &ocm,
            &blocked_actions,
            blocked_command,
            "plan",
            &target,
            true,
            None,
            &gate,
            6001,
        )
        .unwrap_err();
        assert!(err.contains("bloqueada"));
        assert!(ocm.pending_profile.lock().unwrap().is_none());
        let _ = nonce;
    }

    #[test]
    fn execution_mode_change_clears_pending_profile_approval() {
        let state = AppState::default();
        apply_execution_mode(ExecutionMode::Drive, &state).unwrap();
        {
            let mut slot = state.ocm.pending_profile.lock().unwrap();
            *slot = Some(PendingProfileApproval {
                command: "/plan meu token é abc".to_string(),
                profile: "plan".to_string(),
                nonce: "nonce-abc".to_string(),
                expires_at_ms: 10_000,
                target: profile_target(),
            });
        }
        apply_execution_mode(ExecutionMode::Guide, &state).unwrap();
        assert!(
            state.ocm.pending_profile.lock().unwrap().is_none(),
            "mode change must clear pending profile approval"
        );
    }

    #[test]
    fn ocm_project_launcher_uses_injectable_runner() {
        let dir = std::env::temp_dir().join(format!(
            "mda-launch-test-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let program = PathBuf::from("opencode");
        let mut seen_program = None;
        let mut seen_dir = None;
        let outcome = launch_ocm_project_with(&dir, &program, |program_arg, dir_arg| {
            seen_program = Some(program_arg.to_path_buf());
            seen_dir = Some(dir_arg.to_path_buf());
            Ok(4242)
        })
        .unwrap();
        assert_eq!(outcome.status, "launched");
        assert_eq!(outcome.pid, 4242);
        assert_eq!(outcome.project_dir, dir.display().to_string());
        assert_eq!(outcome.program, "opencode");
        assert!(outcome.message.contains("OpenCode"));
        assert_eq!(seen_program.as_deref(), Some(program.as_path()));
        assert_eq!(seen_dir.as_deref(), Some(dir.as_path()));

        let err =
            launch_ocm_project_with(&dir, &program, |_, _| Err("spawn failed: not found".into()))
                .unwrap_err();
        assert!(err.contains("spawn failed: not found"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn observation_redaction_covers_private_and_excluded_foreground() {
        assert!(observation_should_redact(true, false));
        assert!(observation_should_redact(false, true));
        assert!(observation_should_redact(true, true));
        assert!(!observation_should_redact(false, false));
        assert!(privacy_blocks_capture(true, false));
        assert!(privacy_blocks_capture(false, true));
        assert!(!privacy_blocks_capture(false, false));
    }

    #[test]
    fn capture_privacy_gate_checks_private_and_excluded_snapshot() {
        let make_privacy = |private: bool, excluded: Vec<String>| PrivacyState {
            private_mode: Mutex::new(private),
            excluded_processes: Mutex::new(excluded),
            auto_replan: Mutex::new(false),
            onboarding_completed: Mutex::new(false),
            settings_path: PathBuf::new(),
        };
        let banking = ExternalTarget::for_test_with_process(1, 42, "Bank", "bankingapp.exe");
        let notepad = ExternalTarget::for_test_with_process(1, 42, "Doc", "notepad.exe");

        let private = make_privacy(true, Vec::new());
        let err = capture_privacy_gate(&private, Some(&notepad)).unwrap_err();
        assert!(err.contains("Modo privado"));
        let err = capture_privacy_gate(&private, None).unwrap_err();
        assert!(err.contains("Modo privado"));

        let excluded = make_privacy(false, vec!["bankingapp.exe".to_string()]);
        let err = capture_privacy_gate(&excluded, Some(&banking)).unwrap_err();
        assert!(err.contains("lista de exclusões"));
        assert!(capture_privacy_gate(&excluded, Some(&notepad)).is_ok());
        assert!(capture_privacy_gate(&excluded, None).is_ok());

        let open = make_privacy(false, Vec::new());
        assert!(capture_privacy_gate(&open, Some(&banking)).is_ok());
    }

    #[test]
    fn profile_confirmation_decision_debug_redacts_nonce() {
        let decision = ProfileConfirmationDecision::NeedsConfirmation {
            reason: "sensitive".to_string(),
            nonce: "secret-nonce-value-1234".to_string(),
            expires_at_ms: 5000,
        };
        let printed = format!("{decision:?}");
        assert!(!printed.contains("secret-nonce-value-1234"));
        assert!(printed.contains("<redacted>"));
        assert!(printed.contains("sensitive"));
        assert_eq!(format!("{:?}", ProfileConfirmationDecision::Ready), "Ready");
    }

    #[test]
    fn global_stop_helper_clears_pending_plan_confirmation_only() {
        let execution = ExecutionState::default();
        let mut plan = stored_plan(vec![
            stored_step(1, click_action(), RiskLevel::Safe),
            stored_step(
                2,
                Action::type_text("meu token é abc"),
                RiskLevel::Sensitive,
            ),
        ]);
        plan.goal = "keep this goal".to_string();
        plan.pending_confirmation = Some(PendingConfirmation {
            sequence: 2,
            nonce: "armed-nonce".to_string(),
            expires_at_ms: u64::MAX,
        });
        *execution.last_plan.lock().unwrap() = Some(plan);

        clear_pending_plan_confirmation(&execution);

        let guard = execution.last_plan.lock().unwrap();
        let plan = guard.as_ref().expect("plan must be preserved");
        assert!(plan.pending_confirmation.is_none());
        assert_eq!(plan.plan_id, 7);
        assert_eq!(plan.client_token, "token-abc");
        assert_eq!(plan.goal, "keep this goal");
        assert_eq!(plan.steps.len(), 2);
        assert_eq!(plan.steps[0].sequence, 1);
        assert_eq!(plan.steps[1].sequence, 2);
        drop(guard);

        // Clearing with no plan is a no-op.
        clear_pending_plan_confirmation(&ExecutionState::default());
    }

    #[test]
    fn capture_suppression_combines_private_and_exclusions() {
        assert!(should_suppress_target(true, false));
        assert!(should_suppress_target(false, true));
        assert!(should_suppress_target(true, true));
        assert!(!should_suppress_target(false, false));
        let excluded = normalize_excluded_apps(&["BankingApp.exe".to_string()]).unwrap();
        let target = ExternalTarget::for_test_with_process(1, 42, "Bank", "bankingapp.exe");
        assert!(target_is_excluded(&target, &excluded));
        let other = ExternalTarget::for_test_with_process(1, 42, "Doc", "notepad.exe");
        assert!(!target_is_excluded(&other, &excluded));
        // Unobservable process names are never assumed excluded.
        let unknown = ExternalTarget::for_test_with_process(1, 42, "Unknown", "");
        assert!(!target_is_excluded(&unknown, &excluded));
        assert!(EXCLUDED_CAPTURE_ERROR.contains("lista de exclusões"));
        assert!(EXCLUDED_PREVIEW_ERROR.contains("lista de exclusões"));
    }

    #[test]
    fn onboarding_flag_rolls_back_when_persist_fails() {
        let flag = Mutex::new(false);
        set_flag_with_rollback(&flag, true, || Ok(())).unwrap();
        assert!(*flag.lock().unwrap());
        let err =
            set_flag_with_rollback(&flag, false, || Err("disk full".to_string())).unwrap_err();
        assert_eq!(err, "disk full");
        assert!(
            *flag.lock().unwrap(),
            "previous value must be restored when persist fails"
        );
        let err =
            set_flag_with_rollback(&Mutex::new(false), true, || Err("write denied".to_string()))
                .unwrap_err();
        assert_eq!(err, "write denied");
    }

    #[test]
    fn token_bearing_views_redact_debug_output() {
        let preset = OcmMcpPresetView {
            server_name: "multidive".to_string(),
            url: "http://127.0.0.1:8765/mcp".to_string(),
            config_json: "{\"Authorization\":\"Bearer super-secret-token-value\"}".to_string(),
            redacted_config_json: "{\"Authorization\":\"Bearer ***\"}".to_string(),
            detail: "d".to_string(),
        };
        let printed = format!("{preset:?}");
        assert!(!printed.contains("super-secret-token-value"));
        assert!(printed.contains("<redacted>"));

        let outcome = OcmAutomationOutcome {
            status: "needs_confirmation".to_string(),
            profile: "plan".to_string(),
            command: "/plan".to_string(),
            message: "ok".to_string(),
            success: false,
            target_title: Some("OpenCode".to_string()),
            duration_ms: 1,
            input_events: 0,
            confirmation_token: Some("abcdef0123456789abcdef0123456789".to_string()),
            expires_in_ms: Some(5000),
        };
        let printed = format!("{outcome:?}");
        assert!(!printed.contains("abcdef0123456789abcdef0123456789"));
        assert!(printed.contains("<redacted>"));
    }

    #[test]
    fn nonce_bearing_outcomes_redact_debug_output() {
        let nonce = "super-secret-confirmation-nonce-1234";
        let outcome = act_outcome(7, "needs_confirmation", Some(nonce));
        let printed = format!("{outcome:?}");
        assert!(!printed.contains(nonce), "debug leaked nonce: {printed}");
        assert!(printed.contains("<redacted>"), "{printed}");

        let decision = StepDecision::NeedsConfirmation {
            reason: "sensitive".to_string(),
            confirmation_token: nonce.to_string(),
        };
        let printed = format!("{decision:?}");
        assert!(!printed.contains(nonce), "debug leaked nonce: {printed}");
        assert!(printed.contains("<redacted>"), "{printed}");

        let ocm_outcome = OcmCommandOutcome {
            status: "approval_required".to_string(),
            access: OcmAccess::Allow,
            approved: false,
            command: "rules add common".to_string(),
            message: "approval required".to_string(),
            success: false,
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            approval_token: Some("approval-secret-xyz".to_string()),
            expires_in_ms: Some(5000),
        };
        let printed = format!("{ocm_outcome:?}");
        assert!(
            !printed.contains("approval-secret-xyz"),
            "debug leaked approval token: {printed}"
        );
        assert!(printed.contains("<redacted>"), "{printed}");
    }

    #[test]
    fn mcp_act_blocks_plans_created_via_mcp() {
        let mut mcp_plan = stored_plan(vec![stored_step(1, click_action(), RiskLevel::Safe)]);
        mcp_plan.plan_id = 42;
        mcp_plan.origin = PlanOrigin::Mcp;
        let err = ensure_mcp_act_allowed(Some(&mcp_plan), 42).unwrap_err();
        assert!(err.contains("dry-run"), "{err}");
        assert!(err.contains("MultiDive AI"), "{err}");

        let ui_plan = stored_plan(vec![stored_step(1, click_action(), RiskLevel::Safe)]);
        assert!(ensure_mcp_act_allowed(Some(&ui_plan), 7).is_ok());
        // Different plan id or no stored plan falls through to normal validation.
        assert!(ensure_mcp_act_allowed(Some(&mcp_plan), 99).is_ok());
        assert!(ensure_mcp_act_allowed(None, 42).is_ok());
    }

    #[test]
    fn ocm_profile_target_rechecks_exclusions_before_typing() {
        let excluded = normalize_excluded_apps(&["BankingApp.exe".to_string()]).unwrap();
        let banking = ExternalTarget::for_test_with_process(1, 42, "Bank", "bankingapp.exe");
        let notepad = ExternalTarget::for_test_with_process(1, 42, "Doc", "notepad.exe");
        let err = ensure_ocm_target_not_excluded(&banking, &excluded).unwrap_err();
        assert!(err.contains("exclusões"), "{err}");
        assert!(ensure_ocm_target_not_excluded(&notepad, &excluded).is_ok());
        assert!(ensure_ocm_target_not_excluded(&banking, &[]).is_ok());
        // Unobservable process names are never assumed excluded.
        let unknown = ExternalTarget::for_test_with_process(1, 42, "Unknown", "");
        assert!(ensure_ocm_target_not_excluded(&unknown, &excluded).is_ok());
        // Excluded check is case-insensitive after normalization.
        let mixed = normalize_excluded_apps(&["BANKINGAPP.EXE".to_string()]).unwrap();
        assert!(ensure_ocm_target_not_excluded(&banking, &mixed).is_err());
    }

    fn act_outcome(plan_id: u64, status: &str, confirmation_token: Option<&str>) -> ExecuteOutcome {
        ExecuteOutcome {
            plan_id,
            sequence: 1,
            status: status.to_string(),
            message: "sensitive action requires explicit confirmation".to_string(),
            duration_ms: 5,
            target_title: Some("OpenCode".to_string()),
            input_events: 0,
            confirmation_token: confirmation_token.map(str::to_string),
        }
    }

    #[test]
    fn mcp_act_finalize_strips_nonce_and_clears_pending_confirmation() {
        let nonce = "0123456789abcdef0123456789abcdef";
        let mut plan = stored_plan(vec![stored_step(
            1,
            Action::type_text("meu token é abc"),
            RiskLevel::Sensitive,
        )]);
        plan.pending_confirmation = Some(PendingConfirmation {
            sequence: 1,
            nonce: nonce.to_string(),
            expires_at_ms: u64::MAX,
        });
        let outcome = act_outcome(7, "needs_confirmation", Some(nonce));
        let value = finalize_mcp_act_outcome(&outcome, Some(&mut plan)).unwrap();
        let text = value.to_string();
        assert!(value.get("confirmationToken").is_none());
        assert!(!text.contains(nonce), "nonce must never reach the MCP JSON");
        assert!(plan.pending_confirmation.is_none());
        let message = value["message"].as_str().unwrap();
        assert!(message.contains("MultiDive AI"));
        assert!(message.contains("confirmação em duas etapas"));
        assert_eq!(value["planId"], 7);
        assert_eq!(value["status"], "needs_confirmation");

        // A different plan id must not have its pending confirmation cleared.
        let mut other = stored_plan(vec![stored_step(1, click_action(), RiskLevel::Safe)]);
        other.plan_id = 99;
        other.pending_confirmation = Some(PendingConfirmation {
            sequence: 1,
            nonce: "other-nonce".to_string(),
            expires_at_ms: u64::MAX,
        });
        let value = finalize_mcp_act_outcome(&outcome, Some(&mut other)).unwrap();
        assert!(value.get("confirmationToken").is_none());
        assert!(other.pending_confirmation.is_some());

        // Same plan id but a different pending sequence/nonce must be kept.
        for (sequence, pending_nonce, outcome_nonce) in
            [(2, nonce, nonce), (1, "different-pending-nonce", nonce)]
        {
            let mut plan = stored_plan(vec![stored_step(
                1,
                Action::type_text("meu token é abc"),
                RiskLevel::Sensitive,
            )]);
            plan.pending_confirmation = Some(PendingConfirmation {
                sequence,
                nonce: pending_nonce.to_string(),
                expires_at_ms: u64::MAX,
            });
            let outcome = act_outcome(7, "needs_confirmation", Some(outcome_nonce));
            finalize_mcp_act_outcome(&outcome, Some(&mut plan)).unwrap();
            assert!(
                plan.pending_confirmation.is_some(),
                "pending confirmation for different sequence/nonce must be kept"
            );
        }

        // An outcome without a confirmation token must not clear a pending one.
        let mut plan = stored_plan(vec![stored_step(1, click_action(), RiskLevel::Safe)]);
        plan.pending_confirmation = Some(PendingConfirmation {
            sequence: 1,
            nonce: nonce.to_string(),
            expires_at_ms: u64::MAX,
        });
        let outcome = act_outcome(7, "needs_confirmation", None);
        finalize_mcp_act_outcome(&outcome, Some(&mut plan)).unwrap();
        assert!(plan.pending_confirmation.is_some());
    }

    #[test]
    fn mcp_act_finalize_keeps_plan_untouched_for_executed_outcome() {
        let mut plan = stored_plan(vec![stored_step(1, click_action(), RiskLevel::Safe)]);
        plan.pending_confirmation = Some(PendingConfirmation {
            sequence: 1,
            nonce: "sentinel-nonce".to_string(),
            expires_at_ms: u64::MAX,
        });
        let outcome = act_outcome(7, "executed", Some("should-not-leak"));
        let value = finalize_mcp_act_outcome(&outcome, Some(&mut plan)).unwrap();
        assert!(value.get("confirmationToken").is_none());
        assert!(!value.to_string().contains("should-not-leak"));
        assert!(plan.pending_confirmation.is_some());
        assert_eq!(value["status"], "executed");
        assert_eq!(value["sequence"], 1);
        assert!(value.get("targetTitle").is_some());
        assert!(value.get("inputEvents").is_some());
    }

    #[test]
    fn mcp_screenshot_gate_blocks_private_and_excluded() {
        assert!(mcp_screenshot_gate(false, false).is_ok());
        let private_err = mcp_screenshot_gate(true, false).unwrap_err();
        assert!(private_err.contains("Modo privado"));
        let excluded_err = mcp_screenshot_gate(false, true).unwrap_err();
        assert!(excluded_err.contains("lista de exclusões"));
        // Private mode wins when both apply.
        let both_err = mcp_screenshot_gate(true, true).unwrap_err();
        assert!(both_err.contains("Modo privado"));
    }

    #[test]
    fn mcp_running_status_serialization_omits_secret_token() {
        let status = mcp_status_parts(
            true,
            Some(8765),
            Some("http://127.0.0.1:8765/mcp".to_string()),
            true,
        );
        let value = serde_json::to_value(&status).unwrap();
        assert_eq!(value["running"], true);
        assert_eq!(value["tokenConfigured"], true);
        assert_eq!(value["port"], 8765);
        let url = value["url"].as_str().unwrap();
        assert!(url.starts_with("http://127.0.0.1:"));
        let object = value.as_object().unwrap();
        for key in object.keys() {
            assert_ne!(key.to_ascii_lowercase(), "token");
            assert_ne!(key.to_ascii_lowercase(), "tokenvalue");
            assert_ne!(key.to_ascii_lowercase(), "tokenprefix");
        }
        // No 64-char hex run (a real bearer token) anywhere in the JSON.
        let text = value.to_string();
        let mut hex_run = 0usize;
        let mut max_hex_run = 0usize;
        for ch in text.chars() {
            if ch.is_ascii_hexdigit() {
                hex_run += 1;
                max_hex_run = max_hex_run.max(hex_run);
            } else {
                hex_run = 0;
            }
        }
        assert!(max_hex_run < 64, "unexpected token-like hex run");

        let stopped = mcp_status_parts(false, None, None, false);
        let value = serde_json::to_value(&stopped).unwrap();
        assert_eq!(value["running"], false);
        assert_eq!(value["tokenConfigured"], false);
        assert!(value["url"].is_null());
    }

    #[test]
    fn plan_step_event_debug_redacts_client_token() {
        let action = click_action();
        let event = plan_step_view(
            7,
            "token-secret-abc",
            1,
            &action,
            RiskLevel::Safe,
            &Verdict::Allow,
        );
        let debug = format!("{event:?}");
        assert!(!debug.contains("token-secret-abc"));
        assert!(debug.contains("<redacted>"));
        assert!(debug.contains("plan_id: 7"));
    }

    #[test]
    fn hud_state_idle_and_private_mode_derivation() {
        let idle = derive_hud_state(false, ExecutionMode::Preview, PHASE_IDLE, None, None);
        assert_eq!(idle.status, "idle");
        assert_eq!(idle.title, "Ocioso");
        assert_eq!(idle.mode, "preview");
        assert!(!idle.private_mode);
        assert!(!idle.pause_supported);
        assert_eq!(idle.total_steps, 0);
        assert_eq!(idle.completed_steps, 0);
        assert_eq!(idle.progress_percent, None);
        assert!(idle.plan_id.is_none());
        assert!(idle.goal.is_none());
        assert!(idle.current_step.is_none());
        assert!(idle.updated_at_ms > 0);
        assert!(idle.detail.chars().count() <= HUD_MAX_DETAIL_CHARS);

        let snapshot = hud_plan_snapshot(&stored_plan(vec![
            stored_step(1, click_action(), RiskLevel::Safe),
            stored_step(2, click_action(), RiskLevel::Safe),
        ]));
        let over = hud_planning_override("objetivo privado");
        let private = derive_hud_state(
            true,
            ExecutionMode::Drive,
            PHASE_EXECUTING,
            Some(&snapshot),
            Some(&over),
        );
        assert_eq!(private.status, "idle");
        assert_eq!(private.title, "Ocioso");
        assert!(private.private_mode);
        assert_eq!(private.mode, "drive");
        assert!(private.goal.is_none());
        assert!(private.plan_id.is_none());
        assert_eq!(private.total_steps, 0);
        assert_eq!(private.progress_percent, None);
    }

    #[test]
    fn hud_state_planning_and_zero_total_progress() {
        let long_goal = "a".repeat(HUD_MAX_GOAL_CHARS + 30);
        let over = hud_planning_override(&long_goal);
        let planning = derive_hud_state(
            false,
            ExecutionMode::Preview,
            PHASE_PLANNING,
            None,
            Some(&over),
        );
        assert_eq!(planning.status, "planning");
        assert_eq!(planning.title, "Planejando");
        assert_eq!(planning.detail, "Gerando plano com deepseek-flash...");
        assert_eq!(planning.mode, "preview");
        assert_eq!(planning.total_steps, 0);
        assert_eq!(planning.completed_steps, 0);
        assert_eq!(planning.progress_percent, None);
        assert!(planning.plan_id.is_none());
        let goal = planning.goal.as_deref().unwrap();
        assert!(goal.chars().count() <= HUD_MAX_GOAL_CHARS);

        let fallback = derive_hud_state(false, ExecutionMode::Guide, PHASE_PLANNING, None, None);
        assert_eq!(fallback.status, "planning");
        assert_eq!(fallback.title, "Planejando");
        assert_eq!(fallback.mode, "guide");

        let zero_plan = HudPlanSnapshot {
            plan_id: 9,
            goal: "nada".to_string(),
            total_steps: 0,
            completed_steps: 0,
            total_executable: 0,
            completed_executable: 0,
            executable_remaining: 0,
        };
        let zero = derive_hud_state(
            false,
            ExecutionMode::Drive,
            PHASE_IDLE,
            Some(&zero_plan),
            None,
        );
        assert_eq!(zero.status, "completed");
        assert_eq!(zero.title, "Concluído");
        assert_eq!(zero.detail, "Nenhuma etapa executável no plano");
        assert_eq!(zero.total_steps, 0);
        assert_eq!(zero.progress_percent, None);
        assert_eq!(zero.plan_id, Some(9));
    }

    #[test]
    fn hud_state_executing_uses_real_plan_progress() {
        let mut steps = Vec::new();
        for seq in 1..=5 {
            let mut step = stored_step(seq, click_action(), RiskLevel::Safe);
            step.executed = seq <= 2;
            steps.push(step);
        }
        let snapshot = hud_plan_snapshot(&stored_plan(steps));
        assert_eq!(snapshot.total_steps, 5);
        assert_eq!(snapshot.completed_steps, 2);
        assert_eq!(snapshot.executable_remaining, 3);
        let over = hud_executing_override(3, snapshot.total_steps, &click_action());
        let executing = derive_hud_state(
            false,
            ExecutionMode::Drive,
            PHASE_EXECUTING,
            Some(&snapshot),
            Some(&over),
        );
        assert_eq!(executing.status, "executing");
        assert_eq!(executing.title, "Executando");
        assert_eq!(executing.mode, "drive");
        assert_eq!(executing.current_step, Some(3));
        assert_eq!(executing.total_steps, 5);
        assert_eq!(executing.completed_steps, 2);
        assert_eq!(executing.progress_percent, Some(40));
        assert_eq!(executing.plan_id, Some(7));
        assert_eq!(executing.goal.as_deref(), Some("test goal"));
        assert!(executing.detail.contains("Executando passo 3 de 5"));
        assert_eq!(hud_progress_percent(1, 3), Some(33));
        assert_eq!(hud_progress_percent(2, 3), Some(67));
        assert_eq!(hud_progress_percent(0, 0), None);
    }

    #[test]
    fn hud_state_awaiting_and_completed_derivation() {
        let ready_plan = hud_plan_snapshot(&stored_plan(vec![
            stored_step(1, click_action(), RiskLevel::Safe),
            stored_step(2, click_action(), RiskLevel::Safe),
            stored_step(3, Action::type_text("x"), RiskLevel::Blocked),
            stored_step(4, Action::done("fim"), RiskLevel::Safe),
        ]));
        assert_eq!(ready_plan.total_steps, 4);
        assert_eq!(ready_plan.completed_steps, 0);
        assert_eq!(ready_plan.executable_remaining, 2);
        let awaiting = derive_hud_state(
            false,
            ExecutionMode::Preview,
            PHASE_IDLE,
            Some(&ready_plan),
            None,
        );
        assert_eq!(awaiting.status, "awaiting_approval");
        assert_eq!(awaiting.title, "Aguardando aprovação");
        assert_eq!(awaiting.detail, "Plano pronto · 4 etapa(s) para revisar");
        assert_eq!(awaiting.total_steps, 4);
        assert_eq!(awaiting.completed_steps, 0);
        assert_eq!(awaiting.progress_percent, Some(0));
        assert_eq!(awaiting.plan_id, Some(7));

        let completed_plan = HudPlanSnapshot {
            plan_id: 8,
            goal: "finalizado".to_string(),
            total_steps: 2,
            completed_steps: 2,
            total_executable: 2,
            completed_executable: 2,
            executable_remaining: 0,
        };
        let completed = derive_hud_state(
            false,
            ExecutionMode::Background,
            PHASE_IDLE,
            Some(&completed_plan),
            None,
        );
        assert_eq!(completed.status, "completed");
        assert_eq!(completed.title, "Concluído");
        assert_eq!(
            completed.detail,
            "Todas as etapas executáveis foram concluídas"
        );
        assert_eq!(completed.total_steps, 2);
        assert_eq!(completed.completed_steps, 2);
        assert_eq!(completed.progress_percent, Some(100));
        assert_eq!(completed.mode, "background");
    }

    #[test]
    fn hud_state_error_stopped_and_detail_safety() {
        let snapshot = hud_plan_snapshot(&stored_plan(vec![stored_step(
            1,
            click_action(),
            RiskLevel::Safe,
        )]));
        let detail = format!(
            "Falha com DEEPSEEK_API_KEY=sk-1234567890abcdef {}",
            "b".repeat(300)
        );
        let error_over = hud_terminal_override(
            "error",
            "Erro",
            &detail,
            Some(format!("objetivo {}", "g".repeat(200))),
            None,
        );
        let error = derive_hud_state(
            false,
            ExecutionMode::Drive,
            PHASE_IDLE,
            Some(&snapshot),
            Some(&error_over),
        );
        assert_eq!(error.status, "error");
        assert_eq!(error.title, "Erro");
        assert!(!error.detail.contains("sk-1234567890abcdef"));
        assert!(error.detail.chars().count() <= HUD_MAX_DETAIL_CHARS);
        let goal = error.goal.as_deref().unwrap();
        assert!(goal.chars().count() <= HUD_MAX_GOAL_CHARS);
        assert!(error.plan_id.is_some());
        assert_eq!(error.progress_percent, Some(0));

        let stopped_over = hud_terminal_override(
            "stopped",
            "Parado",
            "Parada global acionada (bandeja)",
            None,
            None,
        );
        let stopped = derive_hud_state(
            false,
            ExecutionMode::Preview,
            PHASE_IDLE,
            None,
            Some(&stopped_over),
        );
        assert_eq!(stopped.status, "stopped");
        assert_eq!(stopped.title, "Parado");
        assert!(stopped.detail.contains("Parada global acionada"));
        assert_eq!(stopped.progress_percent, None);
        assert!(stopped.plan_id.is_none());
    }

    #[test]
    fn hud_executing_detail_redacts_reason_and_respects_limit() {
        let mut action = click_action();
        action.reason = Some(format!("Bearer abcdefghijklmnop {}", "z".repeat(200)));
        let detail = hud_executing_detail(2, 5, &action);
        assert!(detail.starts_with("Executando passo 2 de 5: click"));
        assert!(!detail.contains("abcdefghijklmnop"));
        assert!(detail.chars().count() <= HUD_MAX_DETAIL_CHARS);
    }

    #[test]
    fn hud_plan_snapshot_counts_only_executable_remaining() {
        let mut executed = stored_step(2, click_action(), RiskLevel::Safe);
        executed.executed = true;
        let plan = stored_plan(vec![
            stored_step(1, click_action(), RiskLevel::Safe),
            executed,
            stored_step(3, Action::type_text("rm -rf /"), RiskLevel::Blocked),
            stored_step(4, Action::done("fim"), RiskLevel::Safe),
        ]);
        let snapshot = hud_plan_snapshot(&plan);
        assert_eq!(snapshot.plan_id, 7);
        assert_eq!(snapshot.goal, "test goal");
        assert_eq!(snapshot.total_steps, 4);
        assert_eq!(snapshot.completed_steps, 1);
        assert_eq!(snapshot.total_executable, 2);
        assert_eq!(snapshot.completed_executable, 1);
        assert_eq!(snapshot.executable_remaining, 1);
    }

    #[test]
    fn hud_progress_uses_executable_work_only() {
        let mut click = stored_step(1, click_action(), RiskLevel::Safe);
        click.executed = true;
        let plan = stored_plan(vec![
            click,
            stored_step(2, Action::type_text("rm -rf /"), RiskLevel::Blocked),
            stored_step(3, Action::done("fim"), RiskLevel::Safe),
        ]);
        let snapshot = hud_plan_snapshot(&plan);
        assert_eq!(snapshot.total_steps, 3);
        assert_eq!(snapshot.completed_steps, 1);
        assert_eq!(snapshot.total_executable, 1);
        assert_eq!(snapshot.completed_executable, 1);
        assert_eq!(snapshot.executable_remaining, 0);
        let completed = derive_hud_state(
            false,
            ExecutionMode::Drive,
            PHASE_IDLE,
            Some(&snapshot),
            None,
        );
        assert_eq!(completed.status, "completed");
        assert_eq!(completed.total_steps, 3);
        assert_eq!(completed.completed_steps, 1);
        assert_eq!(completed.progress_percent, Some(100));

        // Partial progress denominator excludes blocked/done steps too.
        let mut click_done = stored_step(1, click_action(), RiskLevel::Safe);
        click_done.executed = true;
        let partial = hud_plan_snapshot(&stored_plan(vec![
            click_done,
            stored_step(2, click_action(), RiskLevel::Safe),
            stored_step(3, Action::type_text("rm -rf /"), RiskLevel::Blocked),
            stored_step(4, Action::done("fim"), RiskLevel::Safe),
        ]));
        assert_eq!(partial.total_steps, 4);
        assert_eq!(partial.completed_steps, 1);
        assert_eq!(partial.total_executable, 2);
        assert_eq!(partial.completed_executable, 1);
        let awaiting = derive_hud_state(
            false,
            ExecutionMode::Drive,
            PHASE_IDLE,
            Some(&partial),
            None,
        );
        assert_eq!(awaiting.status, "awaiting_approval");
        assert_eq!(awaiting.progress_percent, Some(50));
    }

    #[test]
    fn hud_window_visibility_and_click_through_predicates() {
        assert!(!hud_should_show("idle", false, false));
        assert!(!hud_should_show("planning", true, false));
        assert!(!hud_should_show("planning", false, true));
        assert!(!hud_should_show("executing", false, true));
        assert!(hud_should_show("planning", false, false));
        assert!(hud_should_show("executing", false, false));
        assert!(hud_should_show("awaiting_approval", false, false));
        assert!(hud_click_through("executing"));
        assert!(!hud_click_through("planning"));
        assert!(!hud_click_through("awaiting_approval"));
        assert!(!hud_click_through("idle"));
    }

    #[test]
    fn hud_global_stop_when_idle_does_not_store_terminal_override() {
        assert!(!hud_global_stop_is_terminal(
            false, false, PHASE_IDLE, "idle"
        ));
        assert!(!hud_global_stop_is_terminal(
            false,
            false,
            PHASE_IDLE,
            "completed"
        ));
        assert!(!hud_global_stop_is_terminal(
            false, false, PHASE_IDLE, "error"
        ));
        assert!(!hud_global_stop_is_terminal(
            false, false, PHASE_IDLE, "stopped"
        ));
        assert!(hud_global_stop_is_terminal(
            true,
            false,
            PHASE_PLANNING,
            "planning"
        ));
        assert!(hud_global_stop_is_terminal(
            false,
            false,
            PHASE_PLANNING,
            "planning"
        ));
        assert!(hud_global_stop_is_terminal(
            false,
            false,
            PHASE_EXECUTING,
            "idle"
        ));
        assert!(hud_global_stop_is_terminal(false, true, PHASE_IDLE, "idle"));
        assert!(hud_global_stop_is_terminal(
            false,
            false,
            PHASE_IDLE,
            "awaiting_approval"
        ));
    }

    #[test]
    fn hud_override_private_mode_toggle_does_not_resurrect() {
        let state = AppState::default();
        set_hud_override_for(
            &state,
            hud_terminal_override(
                "stopped",
                "Parado",
                "Parada global acionada (bandeja)",
                Some("objetivo antigo".to_string()),
                None,
            ),
        );
        assert_eq!(current_hud_state(&state).status, "stopped");
        apply_private_mode_flag(&state, true);
        assert!(state.execution.hud_override.lock().unwrap().is_none());
        assert_eq!(current_hud_state(&state).status, "idle");
        apply_private_mode_flag(&state, false);
        assert!(state.execution.hud_override.lock().unwrap().is_none());
        assert_eq!(current_hud_state(&state).status, "idle");

        // Overrides attempted while private mode is active are discarded.
        apply_private_mode_flag(&state, true);
        set_hud_override_for(
            &state,
            hud_terminal_override("error", "Erro", "falha", Some("g".to_string()), None),
        );
        assert!(state.execution.hud_override.lock().unwrap().is_none());
        apply_private_mode_flag(&state, false);
        assert_eq!(current_hud_state(&state).status, "idle");
    }

    #[test]
    fn hud_mode_change_clears_confirmation_override() {
        let state = AppState::default();
        let mut plan = stored_plan(vec![stored_step(1, click_action(), RiskLevel::Safe)]);
        plan.pending_confirmation = Some(PendingConfirmation {
            sequence: 1,
            nonce: "armed-nonce".to_string(),
            expires_at_ms: u64::MAX,
        });
        *state.execution.last_plan.lock().unwrap() = Some(plan);
        set_hud_override_for(
            &state,
            hud_confirmation_override("Passo 1 aguarda confirmação na janela principal"),
        );
        let before = current_hud_state(&state);
        assert_eq!(before.status, "awaiting_approval");
        assert!(before.detail.contains("aguarda confirmação"));

        apply_execution_mode(ExecutionMode::Drive, &state).unwrap();

        assert!(state.execution.hud_override.lock().unwrap().is_none());
        assert!(state
            .execution
            .last_plan
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .pending_confirmation
            .is_none());
        let after = current_hud_state(&state);
        assert_eq!(after.status, "awaiting_approval");
        assert!(!after.detail.contains("aguarda confirmação"));
        assert_eq!(after.detail, "Plano pronto · 1 etapa(s) para revisar");
    }

    #[test]
    fn hud_non_terminal_override_is_ignored_when_phase_is_idle() {
        let over = hud_executing_override(1, 2, &click_action());
        let idle = derive_hud_state(false, ExecutionMode::Drive, PHASE_IDLE, None, Some(&over));
        assert_eq!(idle.status, "idle");
        assert_eq!(idle.title, "Ocioso");
        let executing = derive_hud_state(
            false,
            ExecutionMode::Drive,
            PHASE_EXECUTING,
            None,
            Some(&over),
        );
        assert_eq!(executing.status, "executing");
    }

    #[test]
    fn hud_state_serializes_camel_case_contract() {
        let over = hud_terminal_override("stopped", "Parado", "Plano cancelado", None, Some(2));
        let hud = derive_hud_state(false, ExecutionMode::Drive, PHASE_IDLE, None, Some(&over));
        let value = serde_json::to_value(&hud).unwrap();
        for key in [
            "status",
            "title",
            "detail",
            "goal",
            "planId",
            "totalSteps",
            "completedSteps",
            "currentStep",
            "progressPercent",
            "pauseSupported",
            "mode",
            "privateMode",
            "updatedAtMs",
        ] {
            assert!(value.get(key).is_some(), "missing camelCase key {key}");
        }
        assert!(value.get("plan_id").is_none());
        assert!(value.get("updated_at_ms").is_none());
        assert_eq!(value["status"], "stopped");
        assert_eq!(value["title"], "Parado");
        assert_eq!(value["currentStep"], 2);
        assert_eq!(value["pauseSupported"], false);
        assert_eq!(value["privateMode"], false);
        assert_eq!(value["mode"], "drive");
        assert!(value.get("confirmationToken").is_none());
        assert!(value.get("clientToken").is_none());
        assert!(value.get("nonce").is_none());
    }

    #[test]
    fn hud_top_right_position_uses_24px_margin() {
        assert_eq!(hud_top_right_position(0, 0, 1920, 480), (1416, 24));
        assert_eq!(
            hud_top_right_position(1920, -1080, 2560, 480),
            (3976, -1056)
        );
        assert_eq!(hud_top_right_position(0, 0, 320, 480), (0, 24));
    }

    #[test]
    fn voice_vad_requires_speech_then_stops_on_silence() {
        let mut vad = VoiceVad::default();
        // 4 x 50 ms = 200 ms of loud audio is below the 250 ms threshold.
        for _ in 0..4 {
            assert_eq!(vad.observe(30, 50), VoiceVadDecision::Continue);
        }
        assert!(!vad.speech_detected());
        // The 5th chunk reaches 250 ms and marks speech as detected.
        assert_eq!(vad.observe(30, 50), VoiceVadDecision::Continue);
        assert!(vad.speech_detected());
        // Below-threshold chunks (level 11) count as trailing silence.
        assert_eq!(vad.observe(11, 50), VoiceVadDecision::Continue);
        for _ in 0..22 {
            assert_eq!(vad.observe(0, 50), VoiceVadDecision::Continue);
        }
        // 23 x 50 ms = 1150 ms silence; the 24th reaches 1200 ms.
        assert_eq!(vad.observe(0, 50), VoiceVadDecision::StopSpeechEnded);
    }

    #[test]
    fn voice_vad_bounds_no_speech_and_max_duration() {
        let mut no_speech = VoiceVad::default();
        let mut decision = VoiceVadDecision::Continue;
        for _ in 0..300 {
            decision = no_speech.observe(0, 50);
            if decision != VoiceVadDecision::Continue {
                break;
            }
        }
        assert_eq!(decision, VoiceVadDecision::StopNoSpeechTimeout);
        assert!(!no_speech.speech_detected());

        let mut speaking = VoiceVad::default();
        let mut max_decision = VoiceVadDecision::Continue;
        for _ in 0..600 {
            max_decision = speaking.observe(50, 50);
            if max_decision != VoiceVadDecision::Continue {
                break;
            }
        }
        assert_eq!(max_decision, VoiceVadDecision::StopMaxDuration);
        assert!(speaking.speech_detected());
    }

    #[test]
    fn voice_level_emit_throttles_interval() {
        assert!(voice_level_emit_due(0, None));
        assert!(!voice_level_emit_due(0, Some(0)));
        assert!(!voice_level_emit_due(59, Some(0)));
        assert!(voice_level_emit_due(60, Some(0)));
        assert!(voice_level_emit_due(150, Some(60)));
        assert!(!voice_level_emit_due(30, Some(60)));
    }

    #[test]
    fn voice_error_sanitization_redacts_and_truncates() {
        let key = "sk-live-1234567890";
        let input = format!(
            "Falha Bearer abc.def xi-api-key: el-secret Authorization: custom-token {key} sk-othertoken {}",
            "x".repeat(500)
        );
        let out = sanitize_voice_error(&input, Some(key));
        assert!(!out.contains(key), "out: {out}");
        assert!(!out.contains("abc.def"), "out: {out}");
        assert!(!out.contains("el-secret"), "out: {out}");
        assert!(!out.contains("custom-token"), "out: {out}");
        assert!(!out.contains("sk-othertoken"), "out: {out}");
        assert!(out.contains("[redacted]"));
        assert!(out.chars().count() <= VOICE_ERROR_MAX_CHARS);
        assert!(!out.contains('\n'));
        assert_eq!(
            sanitize_voice_error("  \n\t ", None),
            "Erro desconhecido na captura de voz."
        );
    }

    #[test]
    fn voice_error_sanitization_redacts_github_tokens_without_echo() {
        let tokens: Vec<String> = [
            ("ghp_", "LeakMarker0123456789abcdef"),
            ("gho_", "LeakMarker0123456789"),
            ("ghu_", "LeakMarker0123456789"),
            ("ghs_", "LeakMarker0123456789"),
            ("ghr_", "LeakMarker0123456789"),
            ("github_pat_", "11LeakMarker0123456789_abcdefghij"),
        ]
        .into_iter()
        .map(|(prefix, tail)| format!("{prefix}{tail}"))
        .collect();
        for token in &tokens {
            let input = format!("Falha ao transcrever com token {token} retornado");
            let out = sanitize_voice_error(&input, None);
            assert!(!out.contains(token.as_str()), "token echoed: {out}");
            assert!(!out.contains("LeakMarker"), "token part echoed: {out}");
            assert!(out.contains("[redacted]"), "out: {out}");
        }
    }

    #[test]
    fn voice_privacy_recheck_throttles_interval() {
        assert!(voice_privacy_recheck_due(0, None));
        assert!(!voice_privacy_recheck_due(0, Some(0)));
        assert!(!voice_privacy_recheck_due(499, Some(0)));
        assert!(voice_privacy_recheck_due(500, Some(0)));
        assert!(voice_privacy_recheck_due(1000, Some(500)));
        assert!(!voice_privacy_recheck_due(700, Some(500)));
    }

    #[test]
    fn shutdown_decision_detaches_only_processing_workers() {
        assert!(!shutdown_should_join("processing"));
        assert!(shutdown_should_join("listening"));
        assert!(shutdown_should_join("idle"));
        assert!(shutdown_should_join("error"));
    }

    #[test]
    fn shutdown_detaches_processing_worker_without_waiting() {
        let voice = VoiceState::default();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
            let _ = done_tx.send(());
        });
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker started");
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut inner = voice.inner.lock().unwrap();
            inner.status = "processing".to_string();
            inner.active = Some(ActiveVoiceCapture {
                id: 7,
                cancel: cancel.clone(),
                stop: Arc::new(AtomicBool::new(false)),
                join: Some(worker),
            });
        }
        let started = Instant::now();
        let (active, should_join) = take_voice_capture_for_shutdown(&voice, VOICE_CANCELLED_DETAIL)
            .expect("active capture");
        assert!(!should_join);
        assert!(cancel.load(Ordering::SeqCst));
        if should_join {
            if let Some(join) = active.join {
                let _ = join.join();
            }
        } else {
            drop(active.join);
        }
        assert!(
            started.elapsed() < Duration::from_millis(150),
            "shutdown waited on an in-flight transcription worker"
        );
        assert!(
            done_rx.try_recv().is_err(),
            "worker should still be blocked in the fake STT call"
        );
        {
            let inner = voice.inner.lock().unwrap();
            assert!(inner.active.is_none());
            assert_eq!(inner.status, "idle");
            assert_eq!(inner.detail, VOICE_CANCELLED_DETAIL);
            assert!(inner.error.is_none());
        }
        release_tx.send(()).unwrap();
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker released");
    }

    #[test]
    fn voice_worker_cleanup_clears_owner_state_on_drop() {
        let voice = VoiceState::default();
        {
            let mut inner = voice.inner.lock().unwrap();
            inner.status = "processing".to_string();
            inner.active = Some(ActiveVoiceCapture {
                id: 3,
                cancel: Arc::new(AtomicBool::new(false)),
                stop: Arc::new(AtomicBool::new(false)),
                join: None,
            });
        }
        {
            let _cleanup = VoiceWorkerCleanup {
                shared: &voice,
                id: 3,
            };
        }
        let inner = voice.inner.lock().unwrap();
        assert!(inner.active.is_none());
        assert_eq!(inner.status, "idle");
        assert_eq!(inner.detail, VOICE_CANCELLED_DETAIL);
    }

    #[test]
    fn voice_capture_preflight_blocks_private_excluded_and_duplicate() {
        assert_eq!(
            voice_capture_preflight(true, true, true),
            Err(VOICE_PRIVATE_ERROR)
        );
        assert_eq!(
            voice_capture_preflight(false, true, true),
            Err(VOICE_EXCLUDED_ERROR)
        );
        assert_eq!(
            voice_capture_preflight(false, false, true),
            Err(VOICE_ALREADY_ERROR)
        );
        assert_eq!(voice_capture_preflight(false, false, false), Ok(()));
    }

    #[test]
    fn voice_stt_status_reports_provider_source_and_config_errors() {
        use mda_provider::stt::{SttKeySource, SttProvider};

        let missing = SttConfig {
            provider: SttProvider::ElevenLabs,
            url: mda_provider::stt::DEFAULT_ELEVENLABS_STT_URL.to_string(),
            model: mda_provider::stt::DEFAULT_ELEVENLABS_STT_MODEL.to_string(),
            api_key: None,
            key_source: SttKeySource::Missing,
        };
        assert_eq!(
            voice_stt_status(&missing),
            (false, "elevenlabs".to_string(), "missing".to_string())
        );
        assert_eq!(
            voice_stt_config_error(&missing).as_deref(),
            Some(VOICE_STT_MISSING_ERROR)
        );

        let env_store = |source, key: &str| SttConfig {
            provider: SttProvider::OpenAI,
            url: mda_provider::stt::DEFAULT_OPENAI_STT_URL.to_string(),
            model: mda_provider::stt::DEFAULT_OPENAI_STT_MODEL.to_string(),
            api_key: Some(key.to_string()),
            key_source: source,
        };
        let env = env_store(SttKeySource::Env, "sk-env-123456");
        assert_eq!(
            voice_stt_status(&env),
            (true, "openai".to_string(), "env".to_string())
        );
        assert_eq!(voice_stt_config_error(&env), None);
        let store = env_store(SttKeySource::Store, "sk-store-123456");
        assert_eq!(
            voice_stt_status(&store),
            (true, "openai".to_string(), "store".to_string())
        );

        let mut invalid_url = store.clone();
        invalid_url.url = "http://api.openai.com/v1/audio/transcriptions".to_string();
        let error = voice_stt_config_error(&invalid_url).expect("invalid url must fail");
        assert!(
            error.contains("Configuração de STT inválida"),
            "error: {error}"
        );
        assert!(!error.contains("sk-store-123456"));
        assert_eq!(
            voice_stt_status(&invalid_url),
            (false, "openai".to_string(), "store".to_string())
        );
    }

    #[test]
    fn voice_status_snapshot_uses_privacy_and_config_detail() {
        use mda_provider::stt::{SttKeySource, SttProvider};

        let state = AppState::default();
        let mut config = SttConfig {
            provider: SttProvider::OpenAI,
            url: mda_provider::stt::DEFAULT_OPENAI_STT_URL.to_string(),
            model: mda_provider::stt::DEFAULT_OPENAI_STT_MODEL.to_string(),
            api_key: None,
            key_source: SttKeySource::Missing,
        };
        let status = voice_status_snapshot(&state, &config);
        assert_eq!(status.status, "idle");
        assert!(!status.stt_configured);
        assert!(!status.capturing);
        assert_eq!(status.stt_source, "missing");
        assert_eq!(status.max_duration_ms, MAX_VOICE_DURATION_MS);
        assert_eq!(status.detail, VOICE_STT_MISSING_ERROR);

        config.api_key = Some("sk-test-123456".to_string());
        config.key_source = SttKeySource::Env;
        let status = voice_status_snapshot(&state, &config);
        assert!(status.stt_configured);
        assert_eq!(status.stt_source, "env");
        assert_eq!(status.detail, VOICE_IDLE_DETAIL);

        state.voice.inner.lock().unwrap().last_transcript =
            Some("transcrição anterior".to_string());
        let status = voice_status_snapshot(&state, &config);
        assert_eq!(
            status.last_transcript.as_deref(),
            Some("transcrição anterior")
        );

        *state.privacy.private_mode.lock().unwrap() = true;
        let status = voice_status_snapshot(&state, &config);
        assert_eq!(status.detail, VOICE_PRIVATE_ERROR);
        assert_eq!(status.error, None);
        assert_eq!(status.last_transcript, None);
    }

    #[test]
    fn voice_contract_serializes_camel_case() {
        let status = VoiceStatus {
            status: "idle".to_string(),
            detail: "detalhe".to_string(),
            stt_configured: true,
            stt_provider: "openai".to_string(),
            stt_source: "env".to_string(),
            capturing: false,
            last_transcript: Some("olá".to_string()),
            max_duration_ms: MAX_VOICE_DURATION_MS,
            error: None,
        };
        let value = serde_json::to_value(&status).unwrap();
        for key in [
            "status",
            "detail",
            "sttConfigured",
            "sttProvider",
            "sttSource",
            "capturing",
            "lastTranscript",
            "maxDurationMs",
            "error",
        ] {
            assert!(value.get(key).is_some(), "missing key {key}");
        }
        assert!(value.get("stt_configured").is_none());
        assert!(value.get("stt_provider").is_none());
        assert!(value.get("stt_source").is_none());
        assert!(value.get("last_transcript").is_none());
        assert!(value.get("max_duration_ms").is_none());
        assert_eq!(value["maxDurationMs"], MAX_VOICE_DURATION_MS);

        let state_event = VoiceStateEvent {
            status: "idle".to_string(),
            detail: "ok".to_string(),
            error: None,
        };
        let state_value = serde_json::to_value(&state_event).unwrap();
        assert_eq!(state_value["status"], "idle");
        assert_eq!(state_value["detail"], "ok");
        assert!(state_value["error"].is_null());

        let level = VoiceLevelEvent {
            level: 42,
            captured_ms: 120,
        };
        let level_value = serde_json::to_value(&level).unwrap();
        assert_eq!(level_value["level"], 42);
        assert_eq!(level_value["capturedMs"], 120);

        let transcript = VoiceTranscriptEvent {
            text: "oi".to_string(),
            is_final: true,
            error: None,
        };
        let transcript_value = serde_json::to_value(&transcript).unwrap();
        assert_eq!(transcript_value["text"], "oi");
        assert_eq!(transcript_value["isFinal"], true);
        assert!(transcript_value["error"].is_null());
    }
}
