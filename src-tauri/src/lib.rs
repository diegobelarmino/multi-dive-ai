use base64::Engine as _;
use mda_core::{Action, ActionKind, NormalizedPoint};
use mda_ocm::{
    build_ocm_mcp_preset, build_ocm_slash_command, classify_args, detect_ocm_plugin,
    invalidate_npm_prefix_cache, redact_sensitive, resolve_npm_program_detailed,
    resolve_ocm_program_detailed, resolve_opencode_program, resolve_opencode_program_detailed,
    resolve_project_dir, validate_mcp_token, OcmAccess, OcmAutomationProfile, OcmBridge, OcmError,
    OcmOutput,
};
use mda_platform::{AudioCapture, CaptureConfig, MonitorInfo, SecretKind, SecretStore};
use mda_provider::download::{
    download_percent, download_to_file, find_offline_model, normalize_offline_model,
    DownloadOutcome, ExpectedSize, OfflineModelSpec, OFFLINE_MODELS, WHISPER_ENGINE_EXPECTED_BYTES,
    WHISPER_ENGINE_SHA256, WHISPER_ENGINE_URL,
};
use mda_provider::stt::{transcribe as transcribe_audio, transcribe_local_whisper, SttConfig};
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
use mda_win::windows_list::VisibleWindow;
use mda_win::{
    encode_wav_pcm16, rms_level, run_capture_stream, CaptureBackend, ProcessTreeGuard,
    StreamControl, StreamOptions, StreamStats, StreamSummary, WasapiCapture, WindowsCapture,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, OnceLock};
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

const MAX_ALLOWED_TARGETS: usize = 32;
const MAX_ALLOWED_PROCESS_CHARS: usize = 80;
const MAX_ALLOWED_TITLE_CHARS: usize = 200;
const MAX_ALLOWED_MONITOR_CHARS: usize = 120;
const MAX_AGENT_MONITORS: usize = 16;
const MAX_LISTED_WINDOWS: usize = 64;
const MONITOR_NOT_ALLOWED_ERROR: &str =
    "Este alvo está em uma tela não permitida. Ajuste em Configuração › Permissões.";
const TARGET_NOT_ALLOWED_ERROR: &str =
    "Este alvo não está nas permissões do agente. Ajuste em Configuração › Permissões.";
const NO_APPS_ALLOWED_ERROR: &str = "Nenhum app permitido. Em Configuração › Permissões, escolha Permitir tudo ou selecione apps específicos.";
const MONITOR_CHECK_FAILED_ERROR: &str =
    "Não foi possível verificar a tela permitida. Ajuste em Configuração › Permissões.";
const CAPTURE_PERMISSIONS_ERROR: &str =
    "Captura bloqueada pelas permissões do agente. Ajuste em Configuração › Permissões.";
const PRIVATE_OPENCODE_ERROR: &str =
    "Modo privado ativo: execução do OpenCode bloqueada. Desative o modo privado primeiro.";
const PRIVATE_INSTALL_ERROR: &str =
    "Modo privado ativo: instalação bloqueada. Desative o modo privado primeiro.";
const PRIVATE_TARGET_LIST_ERROR: &str = "Modo privado ativo: lista de alvos bloqueada.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct AgentPermissions {
    allowed_monitor: Option<String>,
    allowed_targets: Vec<AllowedTarget>,
    allow_all_apps: bool,
}

impl Default for AgentPermissions {
    fn default() -> Self {
        Self {
            allowed_monitor: None,
            allowed_targets: Vec::new(),
            allow_all_apps: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct AllowedTarget {
    process_name: String,
    title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentMonitor {
    id: String,
    name: String,
    width: u32,
    height: u32,
    primary: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct AgentTargets {
    monitors: Vec<AgentMonitor>,
    windows: Vec<VisibleWindow>,
    permissions: AgentPermissions,
}

fn normalize_allowed_monitor(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(value) = raw else {
        return Ok(None);
    };
    if value.chars().any(char::is_control) {
        return Err("Monitor permitido contém caracteres de controle.".to_string());
    }
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > MAX_ALLOWED_MONITOR_CHARS {
        return Err(format!(
            "Identificador de monitor muito longo (máximo {MAX_ALLOWED_MONITOR_CHARS} caracteres)."
        ));
    }
    Ok(Some(trimmed.to_string()))
}

fn is_allowed_process_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.')
}

fn normalize_allowed_target(target: &AllowedTarget) -> Result<Option<AllowedTarget>, String> {
    let process_raw = target.process_name.trim();
    if process_raw.is_empty() {
        return Ok(None);
    }
    if process_raw
        .chars()
        .any(|ch| ch.is_control() || !is_allowed_process_char(ch))
    {
        return Err("Nome de processo permitido contém caracteres inválidos.".to_string());
    }
    if process_raw.chars().count() > MAX_ALLOWED_PROCESS_CHARS {
        return Err(format!(
            "Nome de processo muito longo (máximo {MAX_ALLOWED_PROCESS_CHARS} caracteres)."
        ));
    }
    let process_name = process_raw.to_ascii_lowercase();
    let title = match target.title.as_deref() {
        None => None,
        Some(raw) => {
            if raw.chars().any(char::is_control) {
                return Err("Título permitido contém caracteres de controle.".to_string());
            }
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else if trimmed.chars().count() > MAX_ALLOWED_TITLE_CHARS {
                return Err(format!(
                    "Título permitido muito longo (máximo {MAX_ALLOWED_TITLE_CHARS} caracteres)."
                ));
            } else {
                Some(trimmed.to_string())
            }
        }
    };
    Ok(Some(AllowedTarget {
        process_name,
        title,
    }))
}

fn allowed_target_key(target: &AllowedTarget) -> (String, Option<String>) {
    (
        target.process_name.trim().to_ascii_lowercase(),
        target
            .title
            .as_deref()
            .map(|title| title.trim().to_lowercase()),
    )
}

fn normalize_agent_permissions_strict(
    permissions: &AgentPermissions,
) -> Result<AgentPermissions, String> {
    let allowed_monitor = normalize_allowed_monitor(permissions.allowed_monitor.as_deref())?;
    let allow_all_apps = permissions.allow_all_apps;
    let mut allowed_targets: Vec<AllowedTarget> = Vec::new();
    for raw in &permissions.allowed_targets {
        let Some(target) = normalize_allowed_target(raw)? else {
            continue;
        };
        let key = allowed_target_key(&target);
        if !allowed_targets
            .iter()
            .any(|existing| allowed_target_key(existing) == key)
        {
            allowed_targets.push(target);
            if allowed_targets.len() > MAX_ALLOWED_TARGETS {
                return Err(format!("Máximo de {MAX_ALLOWED_TARGETS} alvos permitidos."));
            }
        }
    }
    if allow_all_apps {
        allowed_targets.clear();
    }
    Ok(AgentPermissions {
        allowed_monitor,
        allowed_targets,
        allow_all_apps,
    })
}

fn normalize_agent_permissions_lenient(permissions: &AgentPermissions) -> AgentPermissions {
    let allowed_monitor =
        normalize_allowed_monitor(permissions.allowed_monitor.as_deref()).unwrap_or(None);
    let mut allowed_targets: Vec<AllowedTarget> = Vec::new();
    for raw in &permissions.allowed_targets {
        if allowed_targets.len() >= MAX_ALLOWED_TARGETS {
            break;
        }
        let Ok(Some(target)) = normalize_allowed_target(raw) else {
            continue;
        };
        let key = allowed_target_key(&target);
        if !allowed_targets
            .iter()
            .any(|existing| allowed_target_key(existing) == key)
        {
            allowed_targets.push(target);
        }
    }
    // Legacy settings lacked `allow_all_apps`: empty targets meant unrestricted
    // and non-empty targets meant a selected allow-list. Infer selected mode so
    // old restricted configs keep restricting after upgrade.
    let allow_all_apps = if permissions.allow_all_apps && !allowed_targets.is_empty() {
        false
    } else {
        permissions.allow_all_apps
    };
    if allow_all_apps {
        allowed_targets.clear();
    }
    AgentPermissions {
        allowed_monitor,
        allowed_targets,
        allow_all_apps,
    }
}

const VOICE_MODE_API: &str = "api";
const VOICE_MODE_OFFLINE: &str = "offline";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct VoiceSettings {
    mode: String,
    offline_model: String,
    partial_enabled: bool,
}

impl Default for VoiceSettings {
    fn default() -> Self {
        Self {
            mode: VOICE_MODE_API.to_string(),
            offline_model: "base".to_string(),
            partial_enabled: false,
        }
    }
}

fn normalize_voice_settings_lenient(settings: &VoiceSettings) -> VoiceSettings {
    let mode = if settings
        .mode
        .trim()
        .eq_ignore_ascii_case(VOICE_MODE_OFFLINE)
    {
        VOICE_MODE_OFFLINE
    } else {
        VOICE_MODE_API
    };
    VoiceSettings {
        mode: mode.to_string(),
        offline_model: normalize_offline_model(&settings.offline_model).to_string(),
        partial_enabled: settings.partial_enabled,
    }
}

fn normalize_voice_settings_strict(
    mode: &str,
    offline_model: &str,
    partial_enabled: bool,
) -> Result<VoiceSettings, String> {
    let normalized_mode = match mode.trim().to_ascii_lowercase().as_str() {
        VOICE_MODE_API => VOICE_MODE_API,
        VOICE_MODE_OFFLINE => VOICE_MODE_OFFLINE,
        _ => return Err("Modo de voz inválido (use api ou offline).".to_string()),
    };
    let spec = find_offline_model(offline_model)
        .ok_or_else(|| "Modelo offline inválido (use base, small ou turbo).".to_string())?;
    Ok(VoiceSettings {
        mode: normalized_mode.to_string(),
        offline_model: spec.id.to_string(),
        partial_enabled,
    })
}

fn read_voice_settings(privacy: &PrivacyState) -> VoiceSettings {
    privacy
        .voice
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct PersistedSettings {
    excluded_processes: Vec<String>,
    auto_replan: bool,
    onboarding_completed: bool,
    permissions: AgentPermissions,
    #[serde(default)]
    voice: VoiceSettings,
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
    settings.permissions = normalize_agent_permissions_lenient(&settings.permissions);
    settings.voice = normalize_voice_settings_lenient(&settings.voice);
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
    permissions: Mutex<AgentPermissions>,
    voice: Mutex<VoiceSettings>,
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
            permissions: Mutex::new(persisted.permissions),
            voice: Mutex::new(persisted.voice),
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
        let permissions = self
            .permissions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let voice = read_voice_settings(self);
        save_settings_to_path(
            &self.settings_path,
            &PersistedSettings {
                excluded_processes,
                auto_replan,
                onboarding_completed,
                permissions,
                voice,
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

fn privacy_private_mode(privacy: &PrivacyState) -> bool {
    *privacy
        .private_mode
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn is_private_mode(state: &AppState) -> bool {
    privacy_private_mode(&state.privacy)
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

fn current_agent_permissions(state: &AppState) -> AgentPermissions {
    state
        .privacy
        .permissions
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

fn permissions_snapshot(privacy: &PrivacyState) -> AgentPermissions {
    privacy
        .permissions
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

fn allowed_target_matches(allowed: &AllowedTarget, process: &str, title: &str) -> bool {
    let process_norm = process.trim().to_ascii_lowercase();
    if process_norm.is_empty() || allowed.process_name.trim().to_ascii_lowercase() != process_norm {
        return false;
    }
    match allowed
        .title
        .as_deref()
        .map(|title| title.trim().to_lowercase())
    {
        None => true,
        Some(pattern) => {
            let title_norm = title.trim().to_lowercase();
            !title_norm.is_empty() && pattern == title_norm
        }
    }
}

fn permissions_allow_target(
    process: &str,
    title: &str,
    permissions: &AgentPermissions,
) -> Result<(), String> {
    if permissions.allow_all_apps {
        return Ok(());
    }
    if permissions.allowed_targets.is_empty() {
        return Err(NO_APPS_ALLOWED_ERROR.to_string());
    }
    if permissions
        .allowed_targets
        .iter()
        .any(|allowed| allowed_target_matches(allowed, process, title))
    {
        Ok(())
    } else {
        Err(TARGET_NOT_ALLOWED_ERROR.to_string())
    }
}

fn enforce_allowed_plan_monitor(
    selected: Option<PlanMonitor>,
    monitors: &[MonitorInfo],
    has_target: bool,
    permissions: &AgentPermissions,
) -> Result<Option<PlanMonitor>, String> {
    let Some(allowed) = permissions
        .allowed_monitor
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return Ok(selected);
    };
    if has_target {
        let selected = selected.ok_or_else(|| MONITOR_CHECK_FAILED_ERROR.to_string())?;
        if selected.id == allowed {
            Ok(Some(selected))
        } else {
            Err(MONITOR_NOT_ALLOWED_ERROR.to_string())
        }
    } else {
        monitors
            .iter()
            .find(|monitor| monitor.id == allowed)
            .map(|monitor| Some(PlanMonitor::from_info(monitor)))
            .ok_or_else(|| MONITOR_CHECK_FAILED_ERROR.to_string())
    }
}

fn permissions_allow_monitor(
    permissions: &AgentPermissions,
    bounds: Option<(i32, i32, i32, i32)>,
    monitors: &[MonitorInfo],
) -> Result<(), String> {
    let Some(allowed) = permissions
        .allowed_monitor
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return Ok(());
    };
    let Some(bounds) = bounds else {
        return Err(MONITOR_NOT_ALLOWED_ERROR.to_string());
    };
    if monitors.is_empty() {
        return Err(MONITOR_CHECK_FAILED_ERROR.to_string());
    }
    let monitor = select_monitor_for_target(monitors, Some(bounds))
        .ok_or_else(|| MONITOR_CHECK_FAILED_ERROR.to_string())?;
    if monitor.id == allowed {
        Ok(())
    } else {
        Err(MONITOR_NOT_ALLOWED_ERROR.to_string())
    }
}

fn ensure_target_permitted_with(
    permissions: &AgentPermissions,
    target: &ExternalTarget,
) -> Result<(), String> {
    if permissions
        .allowed_monitor
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_some()
    {
        let monitors = WindowsCapture::new()
            .list_monitors()
            .map_err(|_| MONITOR_CHECK_FAILED_ERROR.to_string())?;
        permissions_allow_monitor(permissions, Some(target.bounds()), &monitors)?;
    }
    permissions_allow_target(
        target.process_name().unwrap_or(""),
        target.title(),
        permissions,
    )
}

/// Enforce agent target permissions. Private mode and excluded apps are always
/// checked first so an allowed target can never bypass them.
fn ensure_target_permitted(state: &AppState, target: &ExternalTarget) -> Result<(), String> {
    if is_private_mode(state) {
        return Err(
            "Modo privado ativo: ação bloqueada. Desative o modo privado primeiro.".to_string(),
        );
    }
    let excluded = state
        .privacy
        .excluded_processes
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    if target_is_excluded(target, &excluded) {
        return Err(EXCLUDED_CAPTURE_ERROR.to_string());
    }
    let permissions = current_agent_permissions(state);
    ensure_target_permitted_with(&permissions, target)
}

/// Gate screen captures (MCP screenshot, UI preview, continuous perception)
/// against agent target permissions. Monitor-only restrictions are handled by
/// `apply_allowed_monitor`; in selected mode the current foreground target (or
/// the last known valid target) must be permitted, and an empty selection fails
/// closed with a clear error.
fn capture_target_gate(
    permissions: &AgentPermissions,
    target: Option<&ExternalTarget>,
) -> Result<(), String> {
    if permissions.allow_all_apps {
        return Ok(());
    }
    if permissions.allowed_targets.is_empty() {
        return Err(NO_APPS_ALLOWED_ERROR.to_string());
    }
    let Some(target) = target else {
        return Err(CAPTURE_PERMISSIONS_ERROR.to_string());
    };
    ensure_target_permitted_with(permissions, target)
        .map_err(|_| CAPTURE_PERMISSIONS_ERROR.to_string())
}

fn resolve_capture_permission_target(state: &AppState) -> Option<ExternalTarget> {
    external_foreground_target().or_else(|| {
        state
            .execution
            .last_target
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
            .filter(|target| target.handle_is_valid())
    })
}

fn capture_target_gate_for_state(
    state: &AppState,
    permissions: &AgentPermissions,
) -> Result<(), String> {
    if permissions.allow_all_apps {
        return Ok(());
    }
    let target = resolve_capture_permission_target(state);
    capture_target_gate(permissions, target.as_ref())
}

/// Re-check the active perception frame against the current permissions
/// snapshot (captured monitor id and target allow-list).
fn perception_frame_permitted(
    permissions: &AgentPermissions,
    monitor_id: &str,
    target: Option<&ExternalTarget>,
) -> Result<(), String> {
    if let Some(allowed) = permissions
        .allowed_monitor
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if allowed != monitor_id.trim() {
            return Err(CAPTURE_PERMISSIONS_ERROR.to_string());
        }
    }
    if permissions.allow_all_apps {
        return Ok(());
    }
    if permissions.allowed_targets.is_empty() {
        return Err(CAPTURE_PERMISSIONS_ERROR.to_string());
    }
    let Some(target) = target else {
        return Err(CAPTURE_PERMISSIONS_ERROR.to_string());
    };
    permissions_allow_target(
        target.process_name().unwrap_or(""),
        target.title(),
        permissions,
    )
    .map_err(|_| CAPTURE_PERMISSIONS_ERROR.to_string())
}

fn permissions_restrict_observation(permissions: &AgentPermissions) -> bool {
    !permissions.allow_all_apps
        || permissions
            .allowed_monitor
            .as_deref()
            .map(str::trim)
            .is_some_and(|value| !value.is_empty())
}

/// Pure gate for MCP `observe`: when agent permissions restrict targets or
/// monitors, every displayed target (fresh foreground and cached target/plan
/// target) must be verifiable as permitted; fail closed when no target can be
/// verified or the checker rejects one.
fn observation_blocked_by_permissions<F>(
    permissions: &AgentPermissions,
    fresh_target: Option<&ExternalTarget>,
    cached_targets: &[&ExternalTarget],
    mut target_permitted: F,
) -> bool
where
    F: FnMut(&AgentPermissions, &ExternalTarget) -> bool,
{
    if !permissions_restrict_observation(permissions) {
        return false;
    }
    if fresh_target.is_none() && cached_targets.is_empty() {
        return true;
    }
    if let Some(target) = fresh_target {
        if !target_permitted(permissions, target) {
            return true;
        }
    }
    cached_targets
        .iter()
        .any(|target| !target_permitted(permissions, target))
}

/// Apply the allowed-monitor restriction to a requested capture/perception
/// monitor: default to the allowed monitor when none is requested and reject a
/// mismatched explicit request.
fn apply_allowed_monitor(
    requested: Option<&str>,
    allowed: Option<&str>,
) -> Result<Option<String>, String> {
    let requested = requested.map(str::trim).filter(|value| !value.is_empty());
    let allowed = allowed.map(str::trim).filter(|value| !value.is_empty());
    match allowed {
        None => Ok(requested.map(str::to_string)),
        Some(allowed) => match requested {
            None => Ok(Some(allowed.to_string())),
            Some(requested) if requested == allowed => Ok(Some(allowed.to_string())),
            Some(_) => Err(MONITOR_NOT_ALLOWED_ERROR.to_string()),
        },
    }
}

#[tauri::command]
async fn list_agent_targets(
    webview: tauri::Webview,
    state: State<'_, AppState>,
) -> Result<AgentTargets, String> {
    ensure_main_webview(&webview)?;
    if is_private_mode(&state) {
        return Err(PRIVATE_TARGET_LIST_ERROR.to_string());
    }
    let permissions = current_agent_permissions(&state);
    tauri::async_runtime::spawn_blocking(move || {
        let monitors = WindowsCapture::new()
            .list_monitors()
            .map_err(|err| format!("Falha ao listar monitores: {err}"))?;
        let monitors = monitors
            .into_iter()
            .enumerate()
            .take(MAX_AGENT_MONITORS)
            .map(|(index, monitor)| AgentMonitor {
                id: monitor.id,
                name: monitor
                    .name
                    .unwrap_or_else(|| format!("Tela {}", index + 1)),
                width: monitor.width,
                height: monitor.height,
                primary: monitor.primary,
            })
            .collect();
        let windows = mda_win::list_visible_windows(MAX_LISTED_WINDOWS);
        Ok(AgentTargets {
            monitors,
            windows,
            permissions,
        })
    })
    .await
    .map_err(|err| format!("Tarefa de listagem de alvos falhou: {err}"))?
}

#[tauri::command]
fn set_agent_permissions(
    permissions: AgentPermissions,
    webview: tauri::Webview,
    app: AppHandle,
    state: State<AppState>,
) -> Result<AgentPermissions, String> {
    ensure_main_webview(&webview)?;
    let normalized = normalize_agent_permissions_strict(&permissions)?;
    let previous = {
        let mut guard = state
            .privacy
            .permissions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = guard.clone();
        *guard = normalized.clone();
        previous
    };
    if let Err(err) = state.privacy.persist() {
        let mut guard = state
            .privacy
            .permissions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = previous;
        return Err(err);
    }
    if normalized != previous {
        clear_state_after_permission_change(&app, &state);
    }
    Ok(normalized)
}

/// Fail-closed cleanup after agent permissions change: stop continuous
/// perception and drop cached target/UIA/overlay/plan data that may now be
/// outside the allowed target or monitor.
fn clear_state_after_permission_change(app: &AppHandle, state: &AppState) {
    let _ = stop_capture_thread(state);
    let shared = state.perception.clone();
    if let Ok(mut latest) = shared.latest.lock() {
        *latest = None;
    }
    if let Ok(mut status) = shared.status.lock() {
        status.running = false;
        status.last_reason = Some("permissions_changed".to_string());
    }
    clear_target_and_caches(state);
    if let Ok(mut plan) = state.execution.last_plan.lock() {
        *plan = None;
    }
    clear_overlay_state(state, app);
    emit_hud_state(app, state);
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
    opencode_native: Arc<OpenCodeNativeState>,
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
            opencode_native: Arc::new(OpenCodeNativeState::default()),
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
        stop_offline_engine(&state.voice);
        cancel_opencode_native(&state);
        cancel_opencode_install(&state);
        clear_pending_install(&state.ocm);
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
    cancel_voice_download(&state.voice);
    cancel_opencode_native(&state);
    cancel_opencode_install(&state);
    clear_pending_install(&state.ocm);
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
    pending_install: Mutex<Option<PendingOcmInstall>>,
    install_active: Mutex<Option<Arc<AtomicBool>>>,
}

/// Pending two-step confirmation for the global npm install of OpenCode + OCM.
#[derive(Clone)]
struct PendingOcmInstall {
    nonce: String,
    expires_at_ms: u64,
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

fn clear_pending_install(ocm: &OcmState) {
    if let Ok(mut pending) = ocm.pending_install.lock() {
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
    clear_pending_install(&state.ocm);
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

const OCM_PLUGIN_ONLY_DETAIL: &str = "OCM instalado como plugin do OpenCode (CLI `ocm` não encontrado no PATH/npm). Use a execução nativa do OpenCode ou instale o CLI OCM.";

fn ocm_plugin_only_check() -> OcmCheck {
    OcmCheck {
        available: false,
        detail: OCM_PLUGIN_ONLY_DETAIL.to_string(),
        version_line: None,
        exit_code: None,
    }
}

#[tauri::command]
fn check_ocm() -> OcmCheck {
    let resolution = resolve_ocm_program_detailed();
    // When the `ocm` CLI is absent but OCM is installed as an OpenCode plugin,
    // report that clearly instead of a raw spawn error. The CLI bridge still
    // requires the `ocm` binary, so `available` stays false.
    if !resolution.found && detect_ocm_plugin().is_some() {
        return ocm_plugin_only_check();
    }
    let bridge = OcmBridge::new(resolution.program.clone());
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
        Err(err) => {
            if !resolution.found && detect_ocm_plugin().is_some() {
                return ocm_plugin_only_check();
            }
            let raw_error = truncate_safe_text(&err.to_string(), 140);
            OcmCheck {
                available: false,
                detail: if resolution.found {
                    format!("CLI ocm encontrado, mas falhou ao executar: {raw_error}")
                } else {
                    format!(
                        "OCM não encontrado — use Instalar OpenCode + OCM na Configuração. ({raw_error})"
                    )
                },
                version_line: None,
                exit_code: None,
            }
        }
    }
}

const VERSION_PROBE_TIMEOUT_MS: u64 = 3_000;
const VERSION_PROBE_POLL_MS: u64 = 25;
const VERSION_PROBE_MAX_BYTES: usize = 8 * 1024;
const VERSION_LINE_MAX_CHARS: usize = 120;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct OpenCodeRuntimeStatus {
    npm_available: bool,
    opencode_available: bool,
    ocm_available: bool,
    opencode_version: Option<String>,
    ocm_version: Option<String>,
    detail: String,
}

struct VersionProbe {
    stdout: String,
    stderr: String,
}

/// Run `<program> --version` with a short wall-clock bound, killing the child
/// on timeout. Returns `None` only when the process could not be spawned.
fn run_version_probe(program: &Path, args: &[&str]) -> Option<VersionProbe> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let tree = ProcessTreeGuard::attach(&child);
    let stdout_rx = child
        .stdout
        .take()
        .map(|pipe| drain_bounded_channel(pipe, VERSION_PROBE_MAX_BYTES));
    let stderr_rx = child
        .stderr
        .take()
        .map(|pipe| drain_bounded_channel(pipe, VERSION_PROBE_MAX_BYTES));
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if started.elapsed() >= Duration::from_millis(VERSION_PROBE_TIMEOUT_MS) {
                    tree.terminate();
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                std::thread::sleep(Duration::from_millis(VERSION_PROBE_POLL_MS));
            }
            Err(_) => {
                tree.terminate();
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    let stdout_bytes = collect_bounded_channel(stdout_rx);
    let stderr_bytes = collect_bounded_channel(stderr_rx);
    drop(tree);
    Some(VersionProbe {
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
    })
}

fn first_version_line(stdout: &str, stderr: &str) -> Option<String> {
    stdout
        .lines()
        .chain(stderr.lines())
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| truncate_safe_text(line, VERSION_LINE_MAX_CHARS))
}

fn probe_program_runtime(program: &Path, found: bool) -> (bool, Option<String>) {
    let probe = run_version_probe(program, &["--version"]);
    let available = found || probe.is_some();
    let version = probe
        .as_ref()
        .and_then(|probe| first_version_line(&probe.stdout, &probe.stderr));
    (available, version)
}

const OCM_PLUGIN_VERSION_LABEL: &str = "plugin (OpenCode)";

/// Extract the first `major.minor.patch` numeric triplet from a version line
/// such as `opencode v2.5.1` -> `2.5.1`.
fn extract_version_triplet(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let mut parts: Vec<&str> = Vec::new();
        let mut j = i;
        loop {
            let start = j;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j == start {
                break;
            }
            parts.push(&text[start..j]);
            if parts.len() == 3 {
                return Some(format!("{}.{}.{}", parts[0], parts[1], parts[2]));
            }
            if j < bytes.len() && bytes[j] == b'.' {
                j += 1;
            } else {
                break;
            }
        }
        i = j.max(i + 1);
    }
    None
}

#[cfg(test)]
fn build_opencode_runtime_status(
    npm_available: bool,
    opencode_available: bool,
    ocm_available: bool,
    opencode_version: Option<String>,
    ocm_version: Option<String>,
) -> OpenCodeRuntimeStatus {
    build_opencode_runtime_status_with_plugin(
        npm_available,
        opencode_available,
        ocm_available,
        opencode_version,
        ocm_version,
        None,
    )
}

fn build_opencode_runtime_status_with_plugin(
    npm_available: bool,
    opencode_available: bool,
    ocm_available: bool,
    opencode_version: Option<String>,
    ocm_version: Option<String>,
    ocm_plugin: Option<&str>,
) -> OpenCodeRuntimeStatus {
    let plugin_only = ocm_available
        && ocm_plugin.is_some_and(|detail| !detail.trim().is_empty())
        && ocm_version.as_deref() == Some(OCM_PLUGIN_VERSION_LABEL);
    if opencode_available && plugin_only {
        let detail = match opencode_version
            .as_deref()
            .and_then(extract_version_triplet)
        {
            Some(version) => {
                format!("OpenCode {version} + OCM (plugin do OpenCode) prontos.")
            }
            None => "OpenCode + OCM (plugin do OpenCode) prontos.".to_string(),
        };
        return OpenCodeRuntimeStatus {
            npm_available,
            opencode_available,
            ocm_available,
            opencode_version,
            ocm_version,
            detail,
        };
    }
    let missing = match (opencode_available, ocm_available) {
        (true, true) => None,
        (false, false) => Some("OpenCode e OCM não encontrados — clique em Instalar."),
        (false, true) => Some("OpenCode não encontrado — clique em Instalar."),
        (true, false) => Some("OCM não encontrado — clique em Instalar."),
    };
    let detail = match (missing, npm_available) {
        (Some(detail), true) => detail.to_string(),
        (Some(detail), false) => format!("{detail} npm não encontrado no PATH."),
        (None, true) => "OpenCode e OCM prontos.".to_string(),
        (None, false) => "npm não encontrado no PATH.".to_string(),
    };
    OpenCodeRuntimeStatus {
        npm_available,
        opencode_available,
        ocm_available,
        opencode_version,
        ocm_version,
        detail,
    }
}

fn collect_opencode_runtime_status() -> OpenCodeRuntimeStatus {
    let npm_resolution = resolve_npm_program_detailed();
    let opencode_resolution = resolve_opencode_program_detailed();
    let ocm_resolution = resolve_ocm_program_detailed();
    let ocm_plugin = detect_ocm_plugin();
    let npm_probe = run_version_probe(&npm_resolution.program, &["--version"]);
    let npm_available = npm_resolution.found || npm_probe.is_some();
    let (opencode_available, opencode_version) =
        probe_program_runtime(&opencode_resolution.program, opencode_resolution.found);
    // When the `ocm` CLI is missing, do not spawn it; a detected OpenCode
    // plugin layout still counts as OCM available for the runtime status.
    let (ocm_available, ocm_version) = if ocm_resolution.found {
        probe_program_runtime(&ocm_resolution.program, true)
    } else if ocm_plugin.is_some() {
        (true, Some(OCM_PLUGIN_VERSION_LABEL.to_string()))
    } else {
        (false, None)
    };
    build_opencode_runtime_status_with_plugin(
        npm_available,
        opencode_available,
        ocm_available,
        opencode_version,
        ocm_version,
        ocm_plugin.as_deref(),
    )
}

#[tauri::command]
async fn get_opencode_runtime_status(
    webview: tauri::Webview,
) -> Result<OpenCodeRuntimeStatus, String> {
    ensure_main_webview(&webview)?;
    tauri::async_runtime::spawn_blocking(collect_opencode_runtime_status)
        .await
        .map_err(|err| format!("Falha ao verificar o runtime OpenCode/OCM: {err}"))
}

const OPENCODE_INSTALL_TTL_MS: u64 = 60_000;
const OPENCODE_INSTALL_TIMEOUT_MS: u64 = 300_000;
const OPENCODE_INSTALL_POLL_MS: u64 = 100;
const OPENCODE_INSTALL_MAX_CAPTURE_BYTES: usize = 256 * 1024;
const OPENCODE_INSTALL_MAX_OUTPUT_CHARS: usize = 12_000;
const OPENCODE_CLI_VERSION: &str = "2.5.1";
const OPENCODE_MASTER_VERSION: &str = "0.12.0";
const OPENCODE_CLI_SPEC: &str = "@opencode/cli@2.5.1";
const OPENCODE_MASTER_SPEC: &str = "opencode-master@0.12.0";
const OPENCODE_INSTALL_ARGS: &[&str] = &["install", "-g", OPENCODE_CLI_SPEC, OPENCODE_MASTER_SPEC];

fn remaining_install_approval_ms(issued_at_ms: u64, now_ms: u64) -> u64 {
    issued_at_ms
        .saturating_add(OPENCODE_INSTALL_TTL_MS)
        .saturating_sub(now_ms)
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct OpenCodeInstallOutcome {
    /// "approval_required" | "executed" | "failed" | "cancelled" | "timed_out"
    status: String,
    message: String,
    approval_token: Option<String>,
    expires_in_ms: Option<u64>,
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
    duration_ms: u64,
    runtime: OpenCodeRuntimeStatus,
}

impl std::fmt::Debug for OpenCodeInstallOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let approval_token = self.approval_token.as_ref().map(|_| "<redacted>");
        f.debug_struct("OpenCodeInstallOutcome")
            .field("status", &self.status)
            .field("message", &self.message)
            .field("approval_token", &approval_token)
            .field("expires_in_ms", &self.expires_in_ms)
            .field("exit_code", &self.exit_code)
            .field("stdout", &self.stdout)
            .field("stderr", &self.stderr)
            .field("duration_ms", &self.duration_ms)
            .field("runtime", &self.runtime)
            .finish()
    }
}

enum InstallApprovalDecision {
    ApprovalRequired { nonce: String, expires_in_ms: u64 },
    Approved,
}

impl std::fmt::Debug for InstallApprovalDecision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ApprovalRequired { expires_in_ms, .. } => f
                .debug_struct("ApprovalRequired")
                .field("nonce", &"<redacted>")
                .field("expires_in_ms", expires_in_ms)
                .finish(),
            Self::Approved => f.write_str("Approved"),
        }
    }
}

fn evaluate_install_approval(
    ocm: &OcmState,
    approval_token: Option<&str>,
    now: u64,
) -> Result<InstallApprovalDecision, String> {
    let provided = approval_token
        .map(str::trim)
        .filter(|token| !token.is_empty());
    if let Some(token) = provided {
        let valid = {
            let mut pending = ocm
                .pending_install
                .lock()
                .map_err(|_| "Estado de confirmação de instalação indisponível.".to_string())?;
            match pending.take() {
                Some(entry) => {
                    !entry.nonce.is_empty() && entry.nonce == token && now <= entry.expires_at_ms
                }
                None => false,
            }
        };
        if !valid {
            return Err(
                "Confirmação de instalação inválida ou expirada. Clique em Instalar novamente para gerar uma nova confirmação."
                    .to_string(),
            );
        }
        return Ok(InstallApprovalDecision::Approved);
    }
    let mut random = [0u8; 16];
    getrandom::fill(&mut random)
        .map_err(|err| format!("Falha ao gerar confirmação de instalação: {err}"))?;
    let nonce: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    {
        let mut pending = ocm
            .pending_install
            .lock()
            .map_err(|_| "Estado de confirmação de instalação indisponível.".to_string())?;
        *pending = Some(PendingOcmInstall {
            nonce: nonce.clone(),
            expires_at_ms: now.saturating_add(OPENCODE_INSTALL_TTL_MS),
        });
    }
    Ok(InstallApprovalDecision::ApprovalRequired {
        nonce,
        expires_in_ms: OPENCODE_INSTALL_TTL_MS,
    })
}

struct OpenCodeInstallRegistration {
    ocm: Arc<OcmState>,
    cancel: Arc<AtomicBool>,
}

impl OpenCodeInstallRegistration {
    fn begin(ocm: Arc<OcmState>) -> Result<Self, String> {
        let cancel = {
            let mut active = ocm
                .install_active
                .lock()
                .map_err(|_| "Estado de instalação indisponível.".to_string())?;
            if active.is_some() {
                return Err("Já existe uma instalação em andamento.".to_string());
            }
            let cancel = Arc::new(AtomicBool::new(false));
            *active = Some(cancel.clone());
            cancel
        };
        Ok(Self { ocm, cancel })
    }

    fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }
}

impl Drop for OpenCodeInstallRegistration {
    fn drop(&mut self) {
        let mut active = self
            .ocm
            .install_active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if active
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &self.cancel))
        {
            *active = None;
        }
    }
}

fn cancel_opencode_install(state: &AppState) {
    if let Ok(active) = state.ocm.install_active.lock() {
        if let Some(cancel) = active.as_ref() {
            cancel.store(true, Ordering::SeqCst);
        }
    }
}

struct InstallProcessResult {
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
    cancelled: bool,
    timed_out: bool,
}

fn run_npm_install(
    program: &Path,
    cancel: &Arc<AtomicBool>,
) -> Result<InstallProcessResult, String> {
    if cancel.load(Ordering::SeqCst) {
        return Ok(InstallProcessResult {
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            cancelled: true,
            timed_out: false,
        });
    }
    let mut child = Command::new(program)
        .args(OPENCODE_INSTALL_ARGS)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| {
            format!(
                "Falha ao iniciar o npm: {}",
                truncate_safe_text(&err.to_string(), 300)
            )
        })?;
    let tree = ProcessTreeGuard::attach(&child);
    let stdout_rx = child
        .stdout
        .take()
        .map(|pipe| drain_bounded_channel(pipe, OPENCODE_INSTALL_MAX_CAPTURE_BYTES));
    let stderr_rx = child
        .stderr
        .take()
        .map(|pipe| drain_bounded_channel(pipe, OPENCODE_INSTALL_MAX_CAPTURE_BYTES));
    let started = Instant::now();
    let mut cancelled = false;
    let mut timed_out = false;
    let exit_status = loop {
        if cancel.load(Ordering::SeqCst) {
            cancelled = true;
            tree.terminate();
            let _ = child.kill();
            break child.wait().ok();
        }
        if started.elapsed() >= Duration::from_millis(OPENCODE_INSTALL_TIMEOUT_MS) {
            timed_out = true;
            tree.terminate();
            let _ = child.kill();
            break child.wait().ok();
        }
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => std::thread::sleep(Duration::from_millis(OPENCODE_INSTALL_POLL_MS)),
            Err(_) => {
                tree.terminate();
                let _ = child.kill();
                break child.wait().ok();
            }
        }
    };
    let stdout_bytes = collect_bounded_channel(stdout_rx);
    let stderr_bytes = collect_bounded_channel(stderr_rx);
    drop(tree);
    Ok(InstallProcessResult {
        exit_code: exit_status.and_then(|status| status.code()),
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        cancelled,
        timed_out,
    })
}

fn install_status(cancelled: bool, timed_out: bool, exit_code: Option<i32>) -> &'static str {
    if cancelled {
        "cancelled"
    } else if timed_out {
        "timed_out"
    } else if exit_code == Some(0) {
        "executed"
    } else {
        "failed"
    }
}

fn install_status_message(status: &str, exit_code: Option<i32>) -> String {
    match status {
        "executed" => format!(
            "OpenCode {OPENCODE_CLI_VERSION} e OCM {OPENCODE_MASTER_VERSION} instalados globalmente via npm. Reabra janelas do OpenCode já abertas, se houver."
        ),
        "cancelled" => "Instalação cancelada.".to_string(),
        "timed_out" => format!(
            "Instalação excedeu o tempo limite ({} s) e foi encerrada.",
            OPENCODE_INSTALL_TIMEOUT_MS / 1000
        ),
        _ => match exit_code {
            Some(code) => format!("Instalação falhou (npm retornou código {code})."),
            None => "Instalação falhou (npm encerrado sem código de saída).".to_string(),
        },
    }
}

fn build_opencode_install_outcome(
    result: InstallProcessResult,
    duration_ms: u64,
    runtime: OpenCodeRuntimeStatus,
) -> OpenCodeInstallOutcome {
    let status = install_status(result.cancelled, result.timed_out, result.exit_code);
    OpenCodeInstallOutcome {
        status: status.to_string(),
        message: install_status_message(status, result.exit_code),
        approval_token: None,
        expires_in_ms: None,
        exit_code: result.exit_code,
        stdout: truncate_safe_text(&result.stdout, OPENCODE_INSTALL_MAX_OUTPUT_CHARS),
        stderr: truncate_safe_text(&result.stderr, OPENCODE_INSTALL_MAX_OUTPUT_CHARS),
        duration_ms,
        runtime,
    }
}

#[tauri::command]
async fn install_opencode_runtime(
    approval_token: Option<String>,
    webview: tauri::Webview,
    state: State<'_, AppState>,
) -> Result<OpenCodeInstallOutcome, String> {
    ensure_main_webview(&webview)?;
    if is_private_mode(&state) {
        return Err(PRIVATE_INSTALL_ERROR.to_string());
    }
    let ocm = state.ocm.clone();
    let privacy = state.privacy.clone();
    let registration = OpenCodeInstallRegistration::begin(ocm.clone())?;
    let cancel = registration.cancel_flag();
    tauri::async_runtime::spawn_blocking(move || {
        let _registration = registration;
        if privacy_private_mode(&privacy) {
            return Err(PRIVATE_INSTALL_ERROR.to_string());
        }
        let started = Instant::now();
        let npm_resolution = resolve_npm_program_detailed();
        let npm_probe = run_version_probe(&npm_resolution.program, &["--version"]);
        let npm_available = npm_resolution.found || npm_probe.is_some();
        if !npm_available {
            return Err("npm não encontrado. Instale o Node.js/npm e tente novamente.".to_string());
        }
        let approval_issued_at = monotonic_ms();
        let decision =
            evaluate_install_approval(&ocm, approval_token.as_deref(), approval_issued_at)?;
        match decision {
            InstallApprovalDecision::ApprovalRequired { nonce, .. } => {
                let runtime = collect_opencode_runtime_status();
                let expires_in_ms = remaining_install_approval_ms(approval_issued_at, monotonic_ms());
                Ok(OpenCodeInstallOutcome {
                    status: "approval_required".to_string(),
                    message: format!(
                        "Confirme para instalar OpenCode {OPENCODE_CLI_VERSION} e OCM {OPENCODE_MASTER_VERSION} globalmente via npm (confirmação válida por {} s).",
                        OPENCODE_INSTALL_TTL_MS / 1000
                    ),
                    approval_token: Some(nonce),
                    expires_in_ms: Some(expires_in_ms),
                    exit_code: None,
                    stdout: String::new(),
                    stderr: String::new(),
                    duration_ms: started.elapsed().as_millis() as u64,
                    runtime,
                })
            }
            InstallApprovalDecision::Approved => {
                let result = run_npm_install(&npm_resolution.program, &cancel)?;
                invalidate_npm_prefix_cache();
                let runtime = collect_opencode_runtime_status();
                let duration_ms = started.elapsed().as_millis() as u64;
                Ok(build_opencode_install_outcome(result, duration_ms, runtime))
            }
        }
    })
    .await
    .map_err(|err| format!("Tarefa de instalação falhou: {err}"))?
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
    let permissions = current_agent_permissions(&state);
    let target = resolve_capture_permission_target(&state);
    capture_target_gate(&permissions, target.as_ref())?;
    let monitor_id = apply_allowed_monitor(
        monitor_id.as_deref(),
        permissions.allowed_monitor.as_deref(),
    )?;
    capture_screen_preview_impl(
        Some(state.privacy.clone()),
        target,
        monitor_id,
        max_edge,
        quality,
    )
    .await
}

async fn capture_screen_preview_impl(
    privacy: Option<Arc<PrivacyState>>,
    fallback_target: Option<ExternalTarget>,
    monitor_id: Option<String>,
    max_edge: Option<u32>,
    quality: Option<u8>,
) -> Result<CapturePreview, String> {
    let max_edge = max_edge.unwrap_or(1280).clamp(320, 2560);
    let quality = quality.unwrap_or(78).clamp(40, 90);
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(privacy) = privacy.as_deref() {
            // Re-check private mode, exclusions and agent permissions right
            // before the capture to narrow the TOCTOU window.
            let raw_target = external_foreground_target();
            capture_privacy_gate(privacy, raw_target.as_ref()).map_err(str::to_string)?;
            let permissions_now = permissions_snapshot(privacy);
            let effective_target = raw_target.as_ref().or(fallback_target.as_ref());
            capture_target_gate(&permissions_now, effective_target)?;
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
    let permissions = current_agent_permissions(&state);
    capture_target_gate_for_state(&state, &permissions)?;
    let monitor_id = apply_allowed_monitor(
        cfg.monitor_id.as_deref(),
        permissions.allowed_monitor.as_deref(),
    )?;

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
    let execution_thread = state.execution.clone();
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
            let execution_cb = execution_thread.clone();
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
                // Re-check current agent permissions on every emitted frame
                // (captured monitor + permitted target) and stop perception if
                // they no longer allow this frame.
                let permissions_now = permissions_snapshot(&privacy_cb);
                let cached_target = execution_cb
                    .last_target
                    .lock()
                    .ok()
                    .and_then(|guard| guard.clone())
                    .filter(|target| target.handle_is_valid());
                let permission_target = raw_target.as_ref().or(cached_target.as_ref());
                if perception_frame_permitted(
                    &permissions_now,
                    &update.monitor_id,
                    permission_target,
                )
                .is_err()
                {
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
                    let permissions_now = permissions_snapshot(&privacy_capture);
                    ensure_target_permitted_with(&permissions_now, &target)?;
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
        let permissions_now = permissions_snapshot(&privacy_capture);
        // Fail closed before any screenshot/upload: when agent permissions
        // restrict `allowed_targets`, a missing target is rejected here even
        // though the target-specific block below is skipped for `None`.
        capture_target_gate(&permissions_now, monitor_target.as_ref())?;
        if let Some(target) = monitor_target.as_ref() {
            permissions_allow_monitor(&permissions_now, Some(target.bounds()), &monitors)?;
            permissions_allow_target(
                target.process_name().unwrap_or(""),
                target.title(),
                &permissions_now,
            )?;
        }
        let plan_monitor = enforce_allowed_plan_monitor(
            select_monitor_for_target(&monitors, target_bounds).map(PlanMonitor::from_info),
            &monitors,
            monitor_target.is_some(),
            &permissions_now,
        )?;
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
    if let Some(target) = plan_target.as_ref() {
        let permissions_now = permissions_snapshot(&state.privacy);
        if let Err(err) = ensure_target_permitted_with(&permissions_now, target) {
            emit_hud_error(app, state, &err, Some(goal.clone()));
            return Err(err);
        }
    }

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
    if let Some(target) = current_target.as_ref() {
        if let Err(err) = ensure_target_permitted(&state, target) {
            if let Ok(mut cache) = execution.last_uia_snapshot.lock() {
                *cache = None;
            }
            return Err(err);
        }
    }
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
    ensure_target_permitted(state, &target)?;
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
    ensure_target_permitted(state, &target)?;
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
        let fresh_target = external_foreground_target();
        let excluded_foreground = {
            let excluded = state
                .privacy
                .excluded_processes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            fresh_target
                .as_ref()
                .is_some_and(|target| target_is_excluded(target, &excluded))
        };
        // Private mode must never expose stale cached target, plan or
        // perception state, even if a race could leave values in memory.
        let cached_target = state
            .execution
            .last_target
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
            .filter(|target| target.handle_is_valid());
        let cached_plan = state
            .execution
            .last_plan
            .lock()
            .ok()
            .and_then(|guard| guard.clone());
        let base_redact = observation_should_redact(private_mode, excluded_foreground);
        // Agent permissions: when targets or monitors are restricted, redact
        // target and plan unless every displayed target is verifiably permitted
        // (fail closed when unsure).
        let permissions_block = if base_redact {
            false
        } else {
            let permissions = current_agent_permissions(&state);
            let mut cached_targets: Vec<&ExternalTarget> = Vec::new();
            if let Some(target) = cached_target.as_ref() {
                cached_targets.push(target);
            }
            if let Some(target) = cached_plan.as_ref().and_then(|plan| plan.target.as_ref()) {
                cached_targets.push(target);
            }
            let fresh = fresh_target.as_ref();
            observation_blocked_by_permissions(
                &permissions,
                fresh,
                &cached_targets,
                |permissions, target| ensure_target_permitted_with(permissions, target).is_ok(),
            )
        };
        let (perception, target, plan) = if base_redact || permissions_block {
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
            let target = cached_target.as_ref().map(|target| {
                json!({
                    "title": target.title(),
                    "processName": target.process_name(),
                })
            });
            let plan = cached_plan.as_ref().map(|plan| {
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
        let permissions = current_agent_permissions(&state);
        capture_target_gate_for_state(&state, &permissions)?;
        let _ = apply_allowed_monitor(
            request.monitor_id.as_deref(),
            permissions.allowed_monitor.as_deref(),
        )?;
        let mut capture = WindowsCapture::new();
        // Narrow the TOCTOU window right before the actual capture.
        mcp_screenshot_gate(is_private_mode(&state), foreground_excluded(&state))
            .map_err(|err| err.to_string())?;
        let permissions_now = current_agent_permissions(&state);
        capture_target_gate_for_state(&state, &permissions_now)?;
        let monitor_id = apply_allowed_monitor(
            request.monitor_id.as_deref(),
            permissions_now.allowed_monitor.as_deref(),
        )?;
        let config = CaptureConfig {
            monitor_id: monitor_id.clone(),
            ..CaptureConfig::default()
        };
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

/// Ensure the loopback MCP server is running and return `(url, token, started)`
/// where `started` is `true` only when this call auto-started the server.
/// Reuses an existing server when already started; otherwise starts one on an
/// ephemeral loopback port with a fresh 32-byte token. The token is never
/// logged. Shared by the `start_mcp_server` command and the native OpenCode
/// runner (MCP auto-wiring).
fn ensure_mcp_server_running(
    app: &AppHandle,
    state: &AppState,
) -> Result<(String, String, bool), String> {
    let mut running = state
        .mcp
        .running
        .lock()
        .map_err(|_| "Estado do servidor MCP indisponível.".to_string())?;
    if let Some(server) = running.as_ref() {
        return Ok((server.url.clone(), server.token.clone(), false));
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
        token: token.clone(),
        port,
        url: url.clone(),
    });
    Ok((url, token, true))
}

/// Removes an MCP server that was auto-started for a single native OpenCode
/// run, leaving pre-existing servers untouched. Only removes the server if the
/// currently running server matches the URL that this run started.
struct AutoStartedMcpGuard {
    mcp: Option<Arc<McpState>>,
    expected_url: String,
}

impl AutoStartedMcpGuard {
    fn new(mcp: Arc<McpState>, auto_started: bool, url: Option<&str>) -> Self {
        Self {
            mcp: (auto_started && url.is_some()).then_some(mcp),
            expected_url: url.unwrap_or_default().to_string(),
        }
    }
}

impl Drop for AutoStartedMcpGuard {
    fn drop(&mut self) {
        let Some(mcp) = self.mcp.take() else {
            return;
        };
        let taken = mcp.running.lock().ok().and_then(|mut running| {
            let matches = running
                .as_ref()
                .is_some_and(|server| server.url == self.expected_url);
            if matches {
                running.take()
            } else {
                None
            }
        });
        if let Some(server) = taken {
            drop(server);
        }
    }
}

#[tauri::command]
fn start_mcp_server(
    webview: tauri::Webview,
    app: AppHandle,
    state: State<AppState>,
) -> Result<McpServerStatus, String> {
    ensure_main_webview(&webview)?;
    let _ = ensure_mcp_server_running(&app, &state)?;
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
    ensure_target_permitted(&state, &target)?;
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
    ensure_target_permitted(&state, &target)?;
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
    let program = resolve_opencode_program();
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

const OPENCODE_NATIVE_TIMEOUT_MS: u64 = 120_000;
const OPENCODE_NATIVE_POLL_MS: u64 = 100;
const OPENCODE_NATIVE_MAX_CAPTURE_BYTES: usize = 256 * 1024;
const OPENCODE_NATIVE_MAX_OUTPUT_CHARS: usize = 12_000;
const OPENCODE_NATIVE_CONTEXT_MAX_CHARS: usize = 1_200;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct OpenCodeNativeOutcome {
    status: String,
    command_preview: String,
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
    duration_ms: u64,
    cancelled: bool,
    timed_out: bool,
    screen_context_included: bool,
    message: String,
}

#[derive(Debug, Clone)]
struct OpenCodeNativeProcessResult {
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
    cancelled: bool,
    timed_out: bool,
}

/// Single-flight slot for native non-interactive `opencode run` executions.
#[derive(Default)]
struct OpenCodeNativeState {
    active: Mutex<Option<Arc<AtomicBool>>>,
}

struct OpenCodeNativeRegistration {
    shared: Arc<OpenCodeNativeState>,
    cancel: Arc<AtomicBool>,
}

impl OpenCodeNativeRegistration {
    fn begin(shared: Arc<OpenCodeNativeState>) -> Result<Self, String> {
        let cancel = {
            let mut active = shared
                .active
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if active.is_some() {
                return Err(
                    "Já existe uma tarefa do OpenCode em execução. Aguarde ou use a parada global."
                        .to_string(),
                );
            }
            let cancel = Arc::new(AtomicBool::new(false));
            *active = Some(cancel.clone());
            cancel
        };
        Ok(Self { shared, cancel })
    }

    fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }
}

impl Drop for OpenCodeNativeRegistration {
    fn drop(&mut self) {
        let mut active = self
            .shared
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if active
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &self.cancel))
        {
            *active = None;
        }
    }
}

fn cancel_opencode_native(state: &AppState) {
    let active = state
        .opencode_native
        .active
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(cancel) = active.as_ref() {
        cancel.store(true, Ordering::SeqCst);
    }
}

fn opencode_program_display_name(program: &Path) -> String {
    let name = program
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("opencode");
    let lower = name.to_ascii_lowercase();
    // The bundled OpenCode Desktop CLI (`opencode-cli.exe`) is presented as
    // plain `opencode` in previews; never expose the user's full path.
    if matches!(
        lower.as_str(),
        "opencode-cli.exe" | "opencode-cli.cmd" | "opencode-cli.bat" | "opencode-cli"
    ) {
        "opencode".to_string()
    } else {
        name.to_string()
    }
}

fn truncate_text_chars(input: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if input.chars().count() <= max_chars {
        return input.to_string();
    }
    let mut out: String = input.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

fn truncate_safe_text(input: &str, max_chars: usize) -> String {
    let redacted = redact_sensitive(input);
    truncate_text_chars(&redacted, max_chars)
}

fn opencode_native_command_preview(
    program: &Path,
    command_text: &str,
    has_context: bool,
) -> String {
    let program_name = opencode_program_display_name(program);
    let first_line = command_text.lines().next().unwrap_or(command_text);
    let raw = if has_context {
        format!("{program_name} run {first_line} …")
    } else {
        format!("{program_name} run {first_line}")
    };
    truncate_safe_text(&raw, 160)
}

fn build_opencode_native_prompt(command_text: &str, context: Option<&str>) -> String {
    match context.map(str::trim).filter(|ctx| !ctx.is_empty()) {
        Some(context) => {
            format!("{command_text}\n\nContexto atual da tela (MultiDive):\n{context}")
        }
        None => command_text.to_string(),
    }
}

/// Build the native prompt with an optional screen context and a separate MCP
/// note. The MCP note is appended as its own line only when no screen context
/// is included so it is never mislabeled as captured screen context.
fn build_opencode_native_prompt_with_mcp(
    command_text: &str,
    screen_context: Option<&str>,
    mcp_note: Option<&str>,
) -> String {
    let mut prompt = build_opencode_native_prompt(command_text, screen_context);
    if screen_context
        .map(str::trim)
        .filter(|context| !context.is_empty())
        .is_none()
    {
        if let Some(note) = mcp_note.map(str::trim).filter(|note| !note.is_empty()) {
            if !prompt.is_empty() {
                prompt.push_str("\n\n");
            }
            prompt.push_str(note);
        }
    }
    prompt
}

/// Merge the MultiDive MCP preset into an existing `OPENCODE_CONFIG_CONTENT`
/// JSON string (preserving existing keys and other MCP servers), or return the
/// preset when no existing content is set. Rejects invalid/existing non-object
/// JSON so the caller can fail-open without passing a corrupted config.
fn merge_mcp_config_content(existing: Option<&str>, preset_json: &str) -> Result<String, String> {
    let preset: Value =
        serde_json::from_str(preset_json).map_err(|err| format!("preset MCP inválido: {err}"))?;
    let preset_multidive = preset
        .get("mcp")
        .and_then(Value::as_object)
        .and_then(|mcp| mcp.get("multidive"))
        .cloned()
        .ok_or_else(|| "preset MCP sem `mcp.multidive`".to_string())?;
    let Some(existing_text) = existing.map(str::trim).filter(|text| !text.is_empty()) else {
        return serde_json::to_string(&preset)
            .map_err(|err| format!("Falha ao serializar config MCP: {err}"));
    };
    let mut existing_value: Value = serde_json::from_str(existing_text)
        .map_err(|err| format!("OPENCODE_CONFIG_CONTENT existente não é JSON válido: {err}"))?;
    let root = existing_value
        .as_object_mut()
        .ok_or_else(|| "OPENCODE_CONFIG_CONTENT existente deve ser um objeto JSON".to_string())?;
    let mcp_entry = root
        .entry("mcp".to_string())
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    let mcp_object = mcp_entry.as_object_mut().ok_or_else(|| {
        "`mcp` existente em OPENCODE_CONFIG_CONTENT deve ser um objeto".to_string()
    })?;
    mcp_object.insert("multidive".to_string(), preset_multidive);
    serde_json::to_string(&existing_value)
        .map_err(|err| format!("Falha ao serializar config MCP: {err}"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ScreenContextPlan {
    plan_id: u64,
    goal: String,
    total_steps: usize,
    executed_steps: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ScreenContextInput {
    private_mode: bool,
    excluded_foreground: bool,
    mode: String,
    foreground_title: Option<String>,
    foreground_process: Option<String>,
    plan: Option<ScreenContextPlan>,
    perception_running: bool,
    perception_monitor_id: Option<String>,
    mcp_url: Option<String>,
    mcp_available: Option<bool>,
}

/// Pure target filter for `run_opencode_native` screen context. When agent
/// permissions restrict targets or monitors, a target must be verified by
/// `permitted`; if no candidate reconciles with the restrictions, the caller
/// omits all target/plan/perception screen context (fail closed).
fn select_screen_context_target<F>(
    permissions: &AgentPermissions,
    live_target: Option<ExternalTarget>,
    cached_target: Option<ExternalTarget>,
    mut permitted: F,
) -> (Option<ExternalTarget>, bool)
where
    F: FnMut(&AgentPermissions, &ExternalTarget) -> bool,
{
    let restricted = permissions_restrict_observation(permissions);
    let mut filter = |candidate: Option<ExternalTarget>| -> Option<ExternalTarget> {
        let target = candidate?;
        if restricted && !permitted(permissions, &target) {
            return None;
        }
        Some(target)
    };
    let live = filter(live_target);
    let target = live.or_else(|| filter(cached_target));
    let omitted = restricted && target.is_none();
    (target, omitted)
}

fn build_screen_context(input: &ScreenContextInput) -> Option<String> {
    if input.private_mode || input.excluded_foreground {
        return None;
    }
    let mut lines = Vec::new();
    let mode = input.mode.trim();
    let mode = if mode.is_empty() { "preview" } else { mode };
    lines.push(format!("Modo de execução: {mode}."));
    let title = input
        .foreground_title
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(title) = title {
        let safe_title = truncate_safe_text(title, 120);
        let process = input
            .foreground_process
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        match process {
            Some(process) => lines.push(format!(
                "Janela em foco: \"{safe_title}\" ({}).",
                truncate_safe_text(process, 60)
            )),
            None => lines.push(format!("Janela em foco: \"{safe_title}\".")),
        }
    }
    if let Some(plan) = input.plan.as_ref() {
        let goal = truncate_safe_text(plan.goal.trim(), 160);
        lines.push(format!(
            "Último plano: id {} — objetivo \"{}\" ({} passos, {} executados).",
            plan.plan_id, goal, plan.total_steps, plan.executed_steps
        ));
    }
    if input.perception_running {
        let monitor = input
            .perception_monitor_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        match monitor {
            Some(monitor_id) => lines.push(format!(
                "Percepção contínua ativa (monitor {}).",
                truncate_safe_text(monitor_id, 60)
            )),
            None => lines.push("Percepção contínua ativa.".to_string()),
        }
    }
    if let Some(url) = input
        .mcp_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        lines.push(format!(
            "Servidor MCP local: {}.",
            truncate_safe_text(url, 100)
        ));
    }
    match input.mcp_available {
        Some(true) => lines.push(
            "Ferramentas MCP locais do MultiDive disponíveis para observar/agir na tela."
                .to_string(),
        ),
        Some(false) => lines.push("MCP indisponível nesta execução.".to_string()),
        None => {}
    }
    lines.push(
        "Para observar ou agir na tela, use as ferramentas MCP locais do MultiDive quando configuradas."
            .to_string(),
    );
    // Each dynamic field above passed through `truncate_safe_text` (redaction
    // before truncation); only the final length bound is applied here so the
    // redacted values are not re-processed.
    let joined = lines.join("\n");
    let context = truncate_text_chars(&joined, OPENCODE_NATIVE_CONTEXT_MAX_CHARS);
    if context.trim().is_empty() {
        None
    } else {
        Some(context)
    }
}

struct BoundedCapture {
    bytes: Vec<u8>,
    limit: usize,
}

impl BoundedCapture {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(limit.min(8192)),
            limit,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        let remaining = self.limit.saturating_sub(self.bytes.len());
        if remaining == 0 {
            return;
        }
        let take = remaining.min(chunk.len());
        self.bytes.extend_from_slice(&chunk[..take]);
    }

    fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

fn drain_bounded_reader<R: std::io::Read>(mut reader: R, limit: usize) -> Vec<u8> {
    let mut capture = BoundedCapture::new(limit);
    let mut buffer = [0u8; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => capture.push(&buffer[..read]),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    capture.into_bytes()
}

const BOUNDED_OUTPUT_JOIN_MS: u64 = 500;

/// Drain a child pipe on a detached thread and send the bounded bytes back
/// over a channel. Using a bounded receive after process exit prevents a
/// killed `.cmd` shim whose grandchild still holds the pipe from blocking the
/// command past its timeout/cancel bound.
fn drain_bounded_channel<R: std::io::Read + Send + 'static>(
    mut reader: R,
    limit: usize,
) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let bytes = drain_bounded_reader(&mut reader, limit);
        let _ = tx.send(bytes);
    });
    rx
}

fn collect_bounded_channel(receiver: Option<mpsc::Receiver<Vec<u8>>>) -> Vec<u8> {
    match receiver {
        Some(receiver) => receiver
            .recv_timeout(Duration::from_millis(BOUNDED_OUTPUT_JOIN_MS))
            .unwrap_or_default(),
        None => Vec::new(),
    }
}

fn format_opencode_native_output(raw: &str) -> String {
    truncate_safe_text(raw, OPENCODE_NATIVE_MAX_OUTPUT_CHARS)
}

fn opencode_native_status(
    cancelled: bool,
    timed_out: bool,
    exit_code: Option<i32>,
) -> &'static str {
    if cancelled {
        "cancelled"
    } else if timed_out {
        "timed_out"
    } else if exit_code == Some(0) {
        "executed"
    } else {
        "failed"
    }
}

fn opencode_native_message(status: &str, exit_code: Option<i32>) -> String {
    match status {
        "executed" => "OpenCode concluiu a execução (código 0).".to_string(),
        "timed_out" => format!(
            "OpenCode excedeu o tempo limite ({} s) e foi encerrado.",
            OPENCODE_NATIVE_TIMEOUT_MS / 1000
        ),
        "cancelled" => "Execução do OpenCode cancelada.".to_string(),
        _ => match exit_code {
            Some(code) => format!("OpenCode retornou código {code}."),
            None => "OpenCode foi encerrado sem código de saída.".to_string(),
        },
    }
}

fn opencode_native_spawn_error(err: &str) -> String {
    format!("Falha ao iniciar o OpenCode (instale o CLI ou defina MDA_OPENCODE_BIN): {err}")
}

fn build_opencode_native_outcome(
    command_preview: &str,
    duration_ms: u64,
    screen_context_included: bool,
    message_suffix: Option<&str>,
    result: OpenCodeNativeProcessResult,
) -> OpenCodeNativeOutcome {
    let status = opencode_native_status(result.cancelled, result.timed_out, result.exit_code);
    let base_message = opencode_native_message(status, result.exit_code);
    let message = match message_suffix
        .map(str::trim)
        .filter(|suffix| !suffix.is_empty())
    {
        Some(suffix) => format!("{base_message} {suffix}"),
        None => base_message,
    };
    OpenCodeNativeOutcome {
        status: status.to_string(),
        command_preview: truncate_safe_text(command_preview, 160),
        exit_code: result.exit_code,
        stdout: format_opencode_native_output(&result.stdout),
        stderr: format_opencode_native_output(&result.stderr),
        duration_ms,
        cancelled: result.cancelled,
        timed_out: result.timed_out,
        screen_context_included,
        message,
    }
}

/// Build the shell-free `opencode run <prompt>` command. When `mcp_config` is
/// provided it is passed via `OPENCODE_CONFIG_CONTENT` (never in argv/logs).
fn build_opencode_native_command(
    program: &Path,
    dir: &Path,
    prompt: &str,
    mcp_config: Option<&str>,
) -> Command {
    let mut command = Command::new(program);
    command
        .arg("run")
        .arg(prompt)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(config) = mcp_config {
        command.env("OPENCODE_CONFIG_CONTENT", config);
    }
    command
}

fn spawn_opencode_native_process(
    program: &Path,
    dir: &Path,
    prompt: &str,
    cancel: &Arc<AtomicBool>,
    mcp_config: Option<&str>,
) -> Result<OpenCodeNativeProcessResult, String> {
    if cancel.load(Ordering::SeqCst) {
        return Ok(OpenCodeNativeProcessResult {
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            cancelled: true,
            timed_out: false,
        });
    }
    let mut child = build_opencode_native_command(program, dir, prompt, mcp_config)
        .spawn()
        .map_err(|err| truncate_safe_text(&err.to_string(), 300))?;
    let tree = ProcessTreeGuard::attach(&child);
    let stdout_rx = child
        .stdout
        .take()
        .map(|pipe| drain_bounded_channel(pipe, OPENCODE_NATIVE_MAX_CAPTURE_BYTES));
    let stderr_rx = child
        .stderr
        .take()
        .map(|pipe| drain_bounded_channel(pipe, OPENCODE_NATIVE_MAX_CAPTURE_BYTES));
    let started = Instant::now();
    let mut cancelled = false;
    let mut timed_out = false;
    let exit_status = loop {
        if cancel.load(Ordering::SeqCst) {
            cancelled = true;
            tree.terminate();
            let _ = child.kill();
            break child.wait().ok();
        }
        if started.elapsed() >= Duration::from_millis(OPENCODE_NATIVE_TIMEOUT_MS) {
            timed_out = true;
            tree.terminate();
            let _ = child.kill();
            break child.wait().ok();
        }
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => std::thread::sleep(Duration::from_millis(OPENCODE_NATIVE_POLL_MS)),
            Err(_) => {
                tree.terminate();
                let _ = child.kill();
                break child.wait().ok();
            }
        }
    };
    let stdout_bytes = collect_bounded_channel(stdout_rx);
    let stderr_bytes = collect_bounded_channel(stderr_rx);
    drop(tree);
    Ok(OpenCodeNativeProcessResult {
        exit_code: exit_status.and_then(|status| status.code()),
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        cancelled,
        timed_out,
    })
}

/// Native, non-interactive OpenCode CLI execution (`opencode run <prompt>`).
/// Only the main window may call it; private mode refuses before spawning and
/// concurrent runs are rejected by the single-flight registration. The prompt
/// is passed as one argument (no shell) and optional screen context is omitted
/// for excluded foreground apps.
#[tauri::command]
async fn run_opencode_native(
    project_dir: String,
    profile: String,
    task: Option<String>,
    include_screen_context: bool,
    webview: tauri::Webview,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<OpenCodeNativeOutcome, String> {
    ensure_main_webview(&webview)?;
    if is_private_mode(&state) {
        return Err(PRIVATE_OPENCODE_ERROR.to_string());
    }
    let dir = resolve_project_dir(&project_dir)
        .map_err(|err| format!("Diretório de projeto inválido: {err}"))?;
    let command_text = build_ocm_slash_command(&profile, task.as_deref())?;
    // Auto-wire the local MultiDive MCP server so OpenCode/OCM gets the
    // observe/screenshot/act/run_goal/status/stop tools without manual copy.
    // MCP failure is fail-open for the rest of the native run; the token is
    // never logged or included in the prompt/preview. If this run auto-started
    // the server, the guard stops it again when the run ends or fails.
    let mut mcp_server_url: Option<String> = None;
    let mut mcp_config_json: Option<String> = None;
    let mut mcp_auto_started = false;
    if let Ok((url, token, started)) = ensure_mcp_server_running(&app, &state) {
        mcp_server_url = Some(url.clone());
        mcp_auto_started = started;
        if let Ok(preset) = build_ocm_mcp_preset(&url, &token) {
            let existing = std::env::var("OPENCODE_CONFIG_CONTENT").ok();
            if let Ok(config_json) =
                merge_mcp_config_content(existing.as_deref(), &preset.config_json)
            {
                mcp_config_json = Some(config_json);
            }
        }
    }
    let mcp_guard = AutoStartedMcpGuard::new(
        state.mcp.clone(),
        mcp_auto_started,
        mcp_server_url.as_deref(),
    );
    let mcp_url = mcp_server_url;
    let mcp_available = mcp_config_json.is_some();
    let mut excluded_foreground = false;
    let mut permissions_omitted_screen_context = false;
    let mut screen_context: Option<String> = None;
    if include_screen_context {
        excluded_foreground = foreground_excluded(&state);
        if !excluded_foreground {
            let excluded_now = state
                .privacy
                .excluded_processes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            let live_target = external_foreground_target()
                .filter(|target| !target_is_excluded(target, &excluded_now));
            let cached_target = state
                .execution
                .last_target
                .lock()
                .ok()
                .and_then(|guard| guard.clone())
                .filter(|target| {
                    target.handle_is_valid() && !target_is_excluded(target, &excluded_now)
                });
            let permissions = current_agent_permissions(&state);
            let (target, permissions_omitted) = select_screen_context_target(
                &permissions,
                live_target,
                cached_target,
                |permissions, target| ensure_target_permitted_with(permissions, target).is_ok(),
            );
            permissions_omitted_screen_context = permissions_omitted;
            if !permissions_omitted {
                let mode = *state
                    .execution_mode
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let plan = state.execution.last_plan.lock().ok().and_then(|guard| {
                    guard.as_ref().map(|plan| ScreenContextPlan {
                        plan_id: plan.plan_id,
                        goal: plan.goal.clone(),
                        total_steps: plan.steps.len(),
                        executed_steps: plan.steps.iter().filter(|step| step.executed).count(),
                    })
                });
                let (perception_running, perception_monitor_id) = {
                    let status = state
                        .perception
                        .status
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    (status.running, status.monitor_id.clone())
                };
                let input = ScreenContextInput {
                    private_mode: is_private_mode(&state),
                    excluded_foreground: false,
                    mode: mode.as_str().to_string(),
                    foreground_title: target.as_ref().map(|target| target.title().to_string()),
                    foreground_process: target
                        .as_ref()
                        .and_then(|target| target.process_name().map(str::to_string)),
                    plan,
                    perception_running,
                    perception_monitor_id,
                    mcp_url: mcp_url.clone(),
                    mcp_available: Some(mcp_available),
                };
                screen_context = build_screen_context(&input);
            }
        }
    }
    let screen_context_included = screen_context.is_some();
    let mcp_note = mcp_available
        .then_some("Ferramentas MCP locais do MultiDive disponíveis para observar/agir na tela.");
    let prompt =
        build_opencode_native_prompt_with_mcp(&command_text, screen_context.as_deref(), mcp_note);
    let program = resolve_opencode_program();
    let command_preview =
        opencode_native_command_preview(&program, &command_text, screen_context_included);
    let message_suffix = if include_screen_context && !screen_context_included {
        if excluded_foreground {
            Some("Contexto da tela omitido: o app em foco está na lista de exclusões.")
        } else if permissions_omitted_screen_context {
            Some(
                "Contexto da tela omitido: as permissões do agente não permitem o alvo/tela atual.",
            )
        } else {
            None
        }
    } else {
        None
    };
    if is_private_mode(&state) {
        return Err(PRIVATE_OPENCODE_ERROR.to_string());
    }
    let registration = OpenCodeNativeRegistration::begin(state.opencode_native.clone())?;
    let cancel = registration.cancel_flag();
    let privacy = state.privacy.clone();
    let started = Instant::now();
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        let _registration = registration;
        let _mcp_guard = mcp_guard;
        if privacy_private_mode(&privacy) {
            return Err(PRIVATE_OPENCODE_ERROR.to_string());
        }
        let result = spawn_opencode_native_process(
            &program,
            &dir,
            &prompt,
            &cancel,
            mcp_config_json.as_deref(),
        );
        let duration_ms = started.elapsed().as_millis() as u64;
        result
            .map(|result| {
                build_opencode_native_outcome(
                    &command_preview,
                    duration_ms,
                    screen_context_included,
                    message_suffix,
                    result,
                )
            })
            .map_err(|err| opencode_native_spawn_error(&err))
    })
    .await
    .map_err(|err| format!("Tarefa do OpenCode falhou: {err}"))??;
    Ok(outcome)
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
            get_voice_settings,
            set_voice_settings,
            download_voice_model,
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
            get_opencode_runtime_status,
            install_opencode_runtime,
            list_agent_targets,
            set_agent_permissions,
            run_ocm_window_profile,
            launch_ocm_project,
            run_opencode_native,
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
                cancel_opencode_native(&state);
                shutdown_voice_capture(&state);
                cancel_voice_download(&state.voice);
                stop_offline_engine(&state.voice);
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
const VOICE_PARTIAL_INTERVAL_MS: u64 = 900;
const VOICE_PARTIAL_MIN_NEW_MS: u64 = 700;
const VOICE_PARTIAL_MIN_NEW_SAMPLES: usize =
    (VOICE_TARGET_RATE as usize / 1000) * (VOICE_PARTIAL_MIN_NEW_MS as usize);
const VOICE_PARTIAL_MAX_SAMPLES: usize = (VOICE_TARGET_RATE as usize / 1000) * 15_000;
const VOICE_MODEL_PROGRESS_INTERVAL_MS: u64 = 200;
const VOICE_ENGINE_READY_TIMEOUT_MS: u64 = 20_000;
const VOICE_ENGINE_READY_POLL_MS: u64 = 100;
const VOICE_ENGINE_STDERR_TAIL_BYTES: usize = 4 * 1024;
const WHISPER_ENGINE_EXTRACT_TIMEOUT_MS: u64 = 90_000;
const WHISPER_ENGINE_EXTRACT_POLL_MS: u64 = 50;
const WHISPER_ENGINE_EXTRACT_STDERR_LIMIT: usize = 4 * 1024;
const WHISPER_ENGINE_PROBE_TIMEOUT_MS: u64 = 750;
const WHISPER_SERVER_EXE: &str = "whisper-server.exe";

const VOICE_PRIVATE_ERROR: &str = "Modo privado ativo: captura de voz bloqueada.";
const VOICE_EXCLUDED_ERROR: &str =
    "Captura de voz bloqueada: o app em foco está na lista de exclusões.";
const VOICE_ALREADY_ERROR: &str = "Já existe uma captura de voz em andamento.";
const VOICE_STT_MISSING_ERROR: &str = "STT não configurado: defina STT_API_KEY ou salve a chave do provedor de voz no cofre do Windows.";
const VOICE_NO_SPEECH_ERROR: &str = "Nenhuma fala detectada.";
const VOICE_CANCELLED_DETAIL: &str = "Captura de voz interrompida.";
const VOICE_CAPTURE_CANCELLED_ERROR: &str = "Captura de voz cancelada.";
const VOICE_SETTINGS_CHANGED_CANCEL_DETAIL: &str =
    "Captura de voz interrompida: configuração alterada.";
const VOICE_EXCLUDED_CANCELLED_DETAIL: &str =
    "Captura de voz interrompida: app excluído em primeiro plano.";
const VOICE_TRANSCRIPT_DONE_DETAIL: &str = "Transcrição concluída.";
const VOICE_IDLE_DETAIL: &str = "Pronto para capturar voz (máx. 30 s).";
const VOICE_LISTENING_DETAIL: &str = "Ouvindo...";
const VOICE_PROCESSING_DETAIL: &str = "Transcrevendo áudio...";
const VOICE_OFFLINE_UNAVAILABLE_ERROR: &str = "Modo offline disponível apenas no Windows.";
const VOICE_OFFLINE_MODEL_MISSING_ERROR: &str = "Modelo offline não baixado — abra Configuração › Voz e clique em Baixar modelo (grátis), ou use o modo API.";
const VOICE_OFFLINE_ENGINE_MISSING_ERROR: &str =
    "Motor offline ausente — baixe em Configuração › Voz.";
const VOICE_OFFLINE_ENGINE_NOT_FOUND_ERROR: &str = "Motor/modelo offline não encontrado. Abra Configuração › Voz e clique em Baixar modelo (grátis).";
const VOICE_DOWNLOAD_IN_PROGRESS_ERROR: &str = "Já existe um download em andamento.";
const VOICE_OFFLINE_SETTINGS_CHANGED_ERROR: &str =
    "Configurações de voz alteradas durante a inicialização. Tente novamente.";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct VoiceModelView {
    id: String,
    label: String,
    size_mb: u32,
    downloaded: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct VoiceSettingsView {
    mode: String,
    offline_model: String,
    partial_enabled: bool,
    engine_ready: bool,
    models: Vec<VoiceModelView>,
    detail: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct VoiceModelOutcome {
    status: String,
    model: String,
    message: String,
    downloaded_bytes: u64,
    duration_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct VoiceModelProgress {
    model: String,
    stage: String,
    downloaded_bytes: u64,
    total_bytes: u64,
    percent: u8,
    message: String,
    error: Option<String>,
}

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
    engine: Mutex<Option<OfflineEngine>>,
    engine_start: Mutex<()>,
    download: Mutex<Option<Arc<AtomicBool>>>,
    cancel_epoch: AtomicU64,
}

impl Default for VoiceState {
    fn default() -> Self {
        Self {
            inner: Mutex::new(VoiceInner::default()),
            engine: Mutex::new(None),
            engine_start: Mutex::new(()),
            download: Mutex::new(None),
            cancel_epoch: AtomicU64::new(0),
        }
    }
}

fn offline_model_spec_or_default(raw: &str) -> &'static OfflineModelSpec {
    find_offline_model(raw).unwrap_or(&OFFLINE_MODELS[0])
}

fn voice_data_dir() -> PathBuf {
    if cfg!(windows) {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|value| !value.is_empty()) {
            return PathBuf::from(local).join("MultiDiveAI").join("voice");
        }
    }
    if let Some(appdata) = std::env::var_os("APPDATA").filter(|value| !value.is_empty()) {
        return PathBuf::from(appdata).join("MultiDiveAI").join("voice");
    }
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        return PathBuf::from(home).join(".multidive").join("voice");
    }
    PathBuf::from("multidive-voice")
}

fn voice_models_dir_in(base: &Path) -> PathBuf {
    base.join("models")
}

fn voice_model_path_in(base: &Path, spec: &OfflineModelSpec) -> PathBuf {
    voice_models_dir_in(base).join(spec.file_name)
}

fn whisper_server_in_engine_dir(engine_dir: &Path) -> Option<PathBuf> {
    let preferred = engine_dir.join("Release").join(WHISPER_SERVER_EXE);
    if preferred.is_file() {
        return Some(preferred);
    }
    let flat = engine_dir.join(WHISPER_SERVER_EXE);
    if flat.is_file() {
        return Some(flat);
    }
    let entries = std::fs::read_dir(engine_dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let candidate = path.join(WHISPER_SERVER_EXE);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Locate `whisper-server.exe` at `engine/Release/whisper-server.exe`, flat in
/// `engine/`, or one directory level below `engine/`.
fn find_whisper_server_exe_in(base: &Path) -> Option<PathBuf> {
    whisper_server_in_engine_dir(&base.join("engine"))
}

fn voice_engine_ready_in(base: &Path) -> bool {
    find_whisper_server_exe_in(base).is_some()
}

fn voice_model_downloaded_in(base: &Path, spec: &OfflineModelSpec) -> bool {
    std::fs::metadata(voice_model_path_in(base, spec))
        .map(|meta| meta.is_file() && meta.len() == spec.expected_bytes)
        .unwrap_or(false)
}

struct VoiceOfflineReadiness {
    configured: bool,
    config_error: Option<String>,
    idle_detail: String,
}

fn voice_offline_readiness(
    spec: &OfflineModelSpec,
    engine_ready: bool,
    model_downloaded: bool,
) -> VoiceOfflineReadiness {
    let idle_detail = format!("Voz offline pronta (modelo {}).", spec.label);
    if !cfg!(windows) {
        return VoiceOfflineReadiness {
            configured: false,
            config_error: Some(VOICE_OFFLINE_UNAVAILABLE_ERROR.to_string()),
            idle_detail,
        };
    }
    if !model_downloaded {
        return VoiceOfflineReadiness {
            configured: false,
            config_error: Some(VOICE_OFFLINE_MODEL_MISSING_ERROR.to_string()),
            idle_detail,
        };
    }
    if !engine_ready {
        return VoiceOfflineReadiness {
            configured: false,
            config_error: Some(VOICE_OFFLINE_ENGINE_MISSING_ERROR.to_string()),
            idle_detail,
        };
    }
    VoiceOfflineReadiness {
        configured: true,
        config_error: None,
        idle_detail,
    }
}

fn voice_offline_ready_check(base: &Path, spec: &OfflineModelSpec) -> Result<(), String> {
    let readiness = voice_offline_readiness(
        spec,
        voice_engine_ready_in(base),
        voice_model_downloaded_in(base, spec),
    );
    match readiness.config_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

fn voice_settings_detail(
    settings: &VoiceSettings,
    spec: &OfflineModelSpec,
    engine_ready: bool,
    model_downloaded: bool,
) -> String {
    if settings.mode != VOICE_MODE_OFFLINE {
        return "Modo API: usa o provedor STT online configurado (chave em Configuração › Voz)."
            .to_string();
    }
    if !cfg!(windows) {
        return VOICE_OFFLINE_UNAVAILABLE_ERROR.to_string();
    }
    if !model_downloaded {
        return VOICE_OFFLINE_MODEL_MISSING_ERROR.to_string();
    }
    if !engine_ready {
        return VOICE_OFFLINE_ENGINE_MISSING_ERROR.to_string();
    }
    format!("Voz offline pronta (modelo {}).", spec.label)
}

fn build_voice_settings_view(
    settings: &VoiceSettings,
    engine_ready: bool,
    mut downloaded: impl FnMut(&OfflineModelSpec) -> bool,
) -> VoiceSettingsView {
    let spec = offline_model_spec_or_default(&settings.offline_model);
    let model_downloaded = downloaded(spec);
    let models = OFFLINE_MODELS
        .iter()
        .map(|model| VoiceModelView {
            id: model.id.to_string(),
            label: model.label.to_string(),
            size_mb: model.size_mb,
            downloaded: downloaded(model),
        })
        .collect();
    VoiceSettingsView {
        mode: if settings.mode == VOICE_MODE_OFFLINE {
            VOICE_MODE_OFFLINE.to_string()
        } else {
            VOICE_MODE_API.to_string()
        },
        offline_model: spec.id.to_string(),
        partial_enabled: settings.partial_enabled,
        engine_ready,
        models,
        detail: voice_settings_detail(settings, spec, engine_ready, model_downloaded),
    }
}

fn voice_settings_view(state: &AppState) -> VoiceSettingsView {
    let settings = read_voice_settings(&state.privacy);
    let base = voice_data_dir();
    let engine_ready = voice_engine_ready_in(&base);
    build_voice_settings_view(&settings, engine_ready, |spec| {
        voice_model_downloaded_in(&base, spec)
    })
}

#[tauri::command]
fn get_voice_settings(
    state: State<AppState>,
    webview: tauri::Webview,
) -> Result<VoiceSettingsView, String> {
    ensure_main_webview(&webview)?;
    Ok(voice_settings_view(&state))
}

fn voice_settings_interrupts_capture(previous: &VoiceSettings, next: &VoiceSettings) -> bool {
    previous.mode != next.mode || previous.offline_model != next.offline_model
}

fn voice_settings_stops_engine(previous: &VoiceSettings, next: &VoiceSettings) -> bool {
    next.mode == VOICE_MODE_API || previous.offline_model != next.offline_model
}

#[tauri::command]
fn set_voice_settings(
    mode: String,
    offline_model: String,
    partial_enabled: bool,
    app: AppHandle,
    state: State<AppState>,
    webview: tauri::Webview,
) -> Result<VoiceSettingsView, String> {
    ensure_main_webview(&webview)?;
    let normalized = normalize_voice_settings_strict(&mode, &offline_model, partial_enabled)?;
    let previous = {
        let mut guard = state
            .privacy
            .voice
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = guard.clone();
        *guard = normalized.clone();
        previous
    };
    if let Err(err) = state.privacy.persist() {
        let mut guard = state
            .privacy
            .voice
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = previous;
        return Err(err);
    }
    // Changing mode/model invalidates any active capture/partial worker before
    // the engine is replaced, so no listener/processing state or stale
    // transcript survives the configuration change.
    if voice_settings_interrupts_capture(&previous, &normalized) {
        cancel_voice_capture_hard(&app, &state, VOICE_SETTINGS_CHANGED_CANCEL_DETAIL);
        clear_voice_transcript(&state);
    }
    if voice_settings_stops_engine(&previous, &normalized) {
        stop_offline_engine(&state.voice);
    }
    Ok(voice_settings_view(&state))
}

// ---------------------------------------------------------------------------
// Offline Whisper engine (whisper.cpp `whisper-server.exe`)
// ---------------------------------------------------------------------------

fn voice_engine_thread_count(available: usize) -> u32 {
    (available.max(1) as u32).min(4)
}

fn whisper_server_args(
    model_path: &Path,
    port: u16,
    threads: u32,
    inference_path: &str,
) -> Vec<String> {
    vec![
        "-m".to_string(),
        model_path.display().to_string(),
        "--host".to_string(),
        "127.0.0.1".to_string(),
        "--port".to_string(),
        port.to_string(),
        "--inference-path".to_string(),
        inference_path.to_string(),
        "-l".to_string(),
        "pt".to_string(),
        "-nt".to_string(),
        "-t".to_string(),
        threads.to_string(),
    ]
}

fn whisper_inference_path_from_bytes(bytes: &[u8; 8]) -> String {
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("/inference-{hex}")
}

fn random_hex_16() -> Result<String, String> {
    let mut random = [0u8; 8];
    getrandom::fill(&mut random)
        .map_err(|_| "Falha ao gerar valor aleatório local.".to_string())?;
    Ok(random.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn random_whisper_inference_path() -> Result<String, String> {
    let mut random = [0u8; 8];
    getrandom::fill(&mut random)
        .map_err(|_| "Falha ao gerar caminho local do motor offline.".to_string())?;
    Ok(whisper_inference_path_from_bytes(&random))
}

fn whisper_engine_tmp_dir_in(base: &Path, token: &str) -> PathBuf {
    base.join(format!("engine.tmp-{token}"))
}

/// Parse the 64-hex SHA-256 line printed by `certutil.exe -hashfile <path>
/// SHA256`, ignoring header/footer lines, whitespace and optional byte spaces.
fn parse_certutil_sha256(output: &str) -> Option<String> {
    for line in output.lines() {
        let cleaned: String = line.chars().filter(|ch| ch.is_ascii_hexdigit()).collect();
        if cleaned.len() != 64 {
            continue;
        }
        let other_chars = line
            .chars()
            .any(|ch| !ch.is_ascii_hexdigit() && !ch.is_whitespace());
        if !other_chars {
            return Some(cleaned.to_ascii_lowercase());
        }
    }
    None
}

fn push_bounded_tail(buffer: &mut Vec<u8>, chunk: &[u8], limit: usize) {
    if limit == 0 {
        return;
    }
    if chunk.len() >= limit {
        buffer.clear();
        buffer.extend_from_slice(&chunk[chunk.len() - limit..]);
        return;
    }
    let overflow = buffer
        .len()
        .saturating_add(chunk.len())
        .saturating_sub(limit);
    if overflow > 0 {
        let drain = overflow.min(buffer.len());
        buffer.drain(..drain);
    }
    buffer.extend_from_slice(chunk);
}

struct OfflineEngine {
    model: String,
    port: u16,
    inference_path: String,
    child: std::process::Child,
    tree: ProcessTreeGuard,
}

// `ProcessTreeGuard` wraps a Win32 job handle that is safe to terminate/close
// from any thread; the engine is only mutated while holding `VoiceState.engine`.
unsafe impl Send for OfflineEngine {}

fn cached_offline_engine_endpoint(voice: &VoiceState, model_id: &str) -> Option<(u16, String)> {
    let mut guard = voice
        .engine
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let engine = guard.as_mut()?;
    if engine.model != model_id {
        return None;
    }
    match engine.child.try_wait() {
        Ok(None) => Some((engine.port, engine.inference_path.clone())),
        _ => None,
    }
}

fn stop_offline_engine(voice: &VoiceState) {
    let engine = {
        let mut guard = voice
            .engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.take()
    };
    let Some(mut engine) = engine else {
        return;
    };
    engine.tree.terminate();
    let _ = engine.child.kill();
    let started = Instant::now();
    loop {
        match engine.child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < Duration::from_millis(1_000) => {
                std::thread::sleep(Duration::from_millis(25));
            }
            _ => break,
        }
    }
    drop(engine);
}

fn resolve_system32_program(program: &str) -> Option<PathBuf> {
    let system_root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let candidate = system_root.join("System32").join(program);
    candidate.is_file().then_some(candidate)
}

fn resolve_tar_program() -> Option<PathBuf> {
    resolve_system32_program("tar.exe")
}

fn compute_file_sha256(path: &Path) -> Result<String, String> {
    let certutil = resolve_system32_program("certutil.exe").ok_or_else(|| {
        "certutil.exe não encontrado em System32 (necessário para verificar o motor offline)."
            .to_string()
    })?;
    let output = Command::new(&certutil)
        .arg("-hashfile")
        .arg(path)
        .arg("SHA256")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|err| {
            sanitize_voice_error(&format!("Falha ao executar certutil.exe: {err}"), None)
        })?;
    if !output.status.success() {
        return Err(
            "Falha ao calcular o SHA-256 do motor offline (certutil retornou erro).".to_string(),
        );
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_certutil_sha256(&stdout).ok_or_else(|| {
        "Saída inválida do certutil ao calcular o SHA-256 do motor offline.".to_string()
    })
}

fn install_whisper_engine_dir(base: &Path, tmp: &Path) -> Result<(), String> {
    let engine_dir = base.join("engine");
    if engine_dir.exists() {
        std::fs::remove_dir_all(&engine_dir).map_err(|err| {
            sanitize_voice_error(
                &format!("Falha ao remover o motor offline anterior: {err}"),
                None,
            )
        })?;
    }
    std::fs::rename(tmp, &engine_dir).map_err(|err| {
        sanitize_voice_error(&format!("Falha ao instalar o motor offline: {err}"), None)
    })
}

fn whisper_engine_exited_message(status: &std::process::ExitStatus, detail: &str) -> String {
    let code = status
        .code()
        .map(|code| code.to_string())
        .unwrap_or_else(|| "desconhecido".to_string());
    if detail.is_empty() {
        format!("Motor offline encerrou durante a inicialização (código {code}).")
    } else {
        format!("Motor offline encerrou durante a inicialização (código {code}): {detail}")
    }
}

/// Extract the whisper.cpp release zip with the built-in System32 `tar.exe`
/// (no PATH fallback, no shell) into a fresh `engine.tmp-<random>` directory
/// under the voice directory, verify `whisper-server.exe`, then swap it into
/// `engine/` only after a successful extraction.
fn extract_whisper_engine(zip: &Path, base: &Path) -> Result<(), String> {
    let tar =
        resolve_tar_program().ok_or_else(|| "tar.exe não encontrado em System32.".to_string())?;
    let token = random_hex_16()?;
    let tmp = whisper_engine_tmp_dir_in(base, &token);
    if tmp.exists() {
        let _ = std::fs::remove_dir_all(&tmp);
    }
    std::fs::create_dir_all(&tmp)
        .map_err(|err| format!("Falha ao criar diretório temporário do motor offline: {err}"))?;
    let extract_result = (|| -> Result<(), String> {
        let mut child = Command::new(&tar)
            .arg("-xf")
            .arg(zip)
            .arg("-C")
            .arg(&tmp)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| {
                sanitize_voice_error(&format!("Falha ao executar tar.exe: {err}"), None)
            })?;
        let tree = ProcessTreeGuard::attach(&child);
        let stderr_rx = child
            .stderr
            .take()
            .map(|pipe| drain_bounded_channel(pipe, WHISPER_ENGINE_EXTRACT_STDERR_LIMIT));
        let started = Instant::now();
        let mut timed_out = false;
        let status = loop {
            if started.elapsed() >= Duration::from_millis(WHISPER_ENGINE_EXTRACT_TIMEOUT_MS) {
                timed_out = true;
                tree.terminate();
                let _ = child.kill();
                break child.wait().ok();
            }
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) => {
                    std::thread::sleep(Duration::from_millis(WHISPER_ENGINE_EXTRACT_POLL_MS))
                }
                Err(_) => {
                    tree.terminate();
                    let _ = child.kill();
                    break child.wait().ok();
                }
            }
        };
        let stderr_bytes = collect_bounded_channel(stderr_rx);
        drop(tree);
        if timed_out {
            return Err(format!(
                "Tempo esgotado ao extrair o motor offline ({} s).",
                WHISPER_ENGINE_EXTRACT_TIMEOUT_MS / 1000
            ));
        }
        let Some(status) = status else {
            return Err("Falha ao aguardar a extração do motor offline.".to_string());
        };
        if !status.success() {
            let stderr = String::from_utf8_lossy(&stderr_bytes);
            let snippet = truncate_voice_error(stderr.trim(), VOICE_ERROR_MAX_CHARS);
            let detail = if snippet.is_empty() {
                String::new()
            } else {
                format!(": {snippet}")
            };
            let code = status
                .code()
                .map(|code| code.to_string())
                .unwrap_or_else(|| "desconhecido".to_string());
            return Err(sanitize_voice_error(
                &format!("Falha ao extrair o motor offline (código {code}){detail}"),
                None,
            ));
        }
        Ok(())
    })();
    if let Err(err) = extract_result {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(err);
    }
    if whisper_server_in_engine_dir(&tmp).is_none() {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(
            "Motor offline inválido: whisper-server.exe não encontrado após a extração."
                .to_string(),
        );
    }
    if let Err(err) = install_whisper_engine_dir(base, &tmp) {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(err);
    }
    Ok(())
}

fn whisper_http_probe_ok(response: &[u8]) -> bool {
    let text = String::from_utf8_lossy(response);
    let Some(line) = text.lines().next() else {
        return false;
    };
    let mut parts = line.split_whitespace();
    let Some(version) = parts.next() else {
        return false;
    };
    if !(version.starts_with("HTTP/1.0") || version.starts_with("HTTP/1.1")) {
        return false;
    }
    let Some(status) = parts.next() else {
        return false;
    };
    status.len() == 3
        && status.as_bytes()[0].is_ascii_digit()
        && matches!(status.as_bytes()[0], b'1'..=b'5')
        && status.bytes().all(|b| b.is_ascii_digit())
}

fn probe_whisper_server(address: SocketAddr, port: u16, inference_path: &str) -> bool {
    let Ok(mut stream) = TcpStream::connect_timeout(&address, Duration::from_millis(200)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(WHISPER_ENGINE_PROBE_TIMEOUT_MS)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let request = format!(
        "GET {inference_path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut buffer = [0_u8; 256];
    let read = stream.read(&mut buffer).unwrap_or(0);
    read > 0 && whisper_http_probe_ok(&buffer[..read])
}

fn ensure_offline_engine(
    voice: &VoiceState,
    model_id: &str,
    abort_epoch: Option<u64>,
) -> Result<(u16, String), String> {
    if !cfg!(windows) {
        return Err(VOICE_OFFLINE_UNAVAILABLE_ERROR.to_string());
    }
    let spec = find_offline_model(model_id)
        .ok_or_else(|| "Modelo offline inválido (use base, small ou turbo).".to_string())?;
    if voice_engine_start_should_abort(voice, abort_epoch, false) {
        return Err(VOICE_CAPTURE_CANCELLED_ERROR.to_string());
    }
    if let Some(endpoint) = cached_offline_engine_endpoint(voice, spec.id) {
        return Ok(endpoint);
    }
    let _start_guard = voice
        .engine_start
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if voice_engine_start_should_abort(voice, abort_epoch, false) {
        return Err(VOICE_CAPTURE_CANCELLED_ERROR.to_string());
    }
    if let Some(endpoint) = cached_offline_engine_endpoint(voice, spec.id) {
        return Ok(endpoint);
    }
    let base = voice_data_dir();
    let exe = find_whisper_server_exe_in(&base)
        .ok_or_else(|| VOICE_OFFLINE_ENGINE_NOT_FOUND_ERROR.to_string())?;
    let model_path = voice_model_path_in(&base, spec);
    if !voice_model_downloaded_in(&base, spec) {
        return Err(VOICE_OFFLINE_ENGINE_NOT_FOUND_ERROR.to_string());
    }
    stop_offline_engine(voice);
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|err| format!("Falha ao reservar porta local para o motor offline: {err}"))?;
    let port = listener
        .local_addr()
        .map_err(|err| format!("Falha ao obter porta local do motor offline: {err}"))?
        .port();
    drop(listener);
    let threads = voice_engine_thread_count(
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1),
    );
    let engine_dir = base.join("engine");
    let working_dir = exe
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| engine_dir.clone());
    let inference_path = random_whisper_inference_path()?;
    let mut command = Command::new(&exe);
    command
        .args(whisper_server_args(
            &model_path,
            port,
            threads,
            &inference_path,
        ))
        .current_dir(&working_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|err| {
        sanitize_voice_error(&format!("Falha ao iniciar o motor offline: {err}"), None)
    })?;
    let tree = ProcessTreeGuard::attach(&child);
    if let Some(mut stdout) = child.stdout.take() {
        let _ = std::thread::Builder::new()
            .name("mda-whisper-stdout".to_string())
            .spawn(move || {
                let mut buffer = [0_u8; 4096];
                loop {
                    match stdout.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(_) => {}
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
            });
    }
    let stderr_tail = Arc::new(Mutex::new(Vec::new()));
    if let Some(mut stderr) = child.stderr.take() {
        let tail = stderr_tail.clone();
        let _ = std::thread::Builder::new()
            .name("mda-whisper-stderr".to_string())
            .spawn(move || {
                let mut buffer = [0_u8; 4096];
                loop {
                    match stderr.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(read) => {
                            if let Ok(mut guard) = tail.lock() {
                                push_bounded_tail(
                                    &mut guard,
                                    &buffer[..read],
                                    VOICE_ENGINE_STDERR_TAIL_BYTES,
                                );
                            }
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
            });
    }
    let stderr_snippet = |tail: &Arc<Mutex<Vec<u8>>>| -> String {
        let bytes = tail
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let text = String::from_utf8_lossy(&bytes);
        sanitize_voice_error(text.trim(), None)
    };
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let started = Instant::now();
    let ready = loop {
        if voice_engine_start_should_abort(voice, abort_epoch, false) {
            tree.terminate();
            let _ = child.kill();
            let _ = child.wait();
            return Err(VOICE_CAPTURE_CANCELLED_ERROR.to_string());
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let detail = stderr_snippet(&stderr_tail);
                tree.terminate();
                let _ = child.kill();
                let message = whisper_engine_exited_message(&status, &detail);
                return Err(sanitize_voice_error(&message, None));
            }
            Ok(None) => {}
            Err(_) => {}
        }
        if probe_whisper_server(address, port, &inference_path) {
            // Confirm the child is still running after the HTTP probe before
            // accepting the endpoint.
            if matches!(child.try_wait(), Ok(None)) {
                break true;
            }
            continue;
        }
        if started.elapsed() >= Duration::from_millis(VOICE_ENGINE_READY_TIMEOUT_MS) {
            break false;
        }
        std::thread::sleep(Duration::from_millis(VOICE_ENGINE_READY_POLL_MS));
    };
    if !ready {
        tree.terminate();
        let _ = child.kill();
        let _ = child.wait();
        let detail = stderr_snippet(&stderr_tail);
        let message = if detail.is_empty() {
            format!(
                "Motor offline não respondeu em {} s.",
                VOICE_ENGINE_READY_TIMEOUT_MS / 1000
            )
        } else {
            format!(
                "Motor offline não respondeu em {} s: {detail}",
                VOICE_ENGINE_READY_TIMEOUT_MS / 1000
            )
        };
        return Err(sanitize_voice_error(&message, None));
    }
    let engine = OfflineEngine {
        model: spec.id.to_string(),
        port,
        inference_path: inference_path.clone(),
        child,
        tree,
    };
    {
        let mut guard = voice
            .engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some(engine);
    }
    Ok((port, inference_path))
}

// ---------------------------------------------------------------------------
// Offline model/engine download (single-flight, cancellable, throttled events)
// ---------------------------------------------------------------------------

fn emit_voice_model_progress(app: &AppHandle, payload: &VoiceModelProgress) {
    let _ = app.emit_to("main", "voice://model-progress", payload);
}

fn voice_model_progress_due(elapsed_ms: u64, last_emit_ms: Option<u64>) -> bool {
    match last_emit_ms {
        None => true,
        Some(last) => elapsed_ms.saturating_sub(last) >= VOICE_MODEL_PROGRESS_INTERVAL_MS,
    }
}

struct VoiceDownloadRegistration {
    voice: Arc<VoiceState>,
    cancel: Arc<AtomicBool>,
}

impl VoiceDownloadRegistration {
    fn begin(voice: Arc<VoiceState>) -> Result<Self, String> {
        let cancel = {
            let mut slot = voice
                .download
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if slot.is_some() {
                return Err(VOICE_DOWNLOAD_IN_PROGRESS_ERROR.to_string());
            }
            let cancel = Arc::new(AtomicBool::new(false));
            *slot = Some(cancel.clone());
            cancel
        };
        Ok(Self { voice, cancel })
    }

    fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }
}

impl Drop for VoiceDownloadRegistration {
    fn drop(&mut self) {
        let mut slot = self
            .voice
            .download
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if slot
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &self.cancel))
        {
            *slot = None;
        }
    }
}

fn cancel_voice_download(voice: &VoiceState) {
    let slot = voice
        .download
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(cancel) = slot.as_ref() {
        cancel.store(true, Ordering::SeqCst);
    }
}

fn voice_cancel_progress(downloaded: u64, total: u64) -> (u64, u64, u8, &'static str) {
    let percent = if total == 0 {
        0
    } else {
        download_percent(downloaded, total).min(99)
    };
    (downloaded, total, percent, "Download cancelado.")
}

struct VoiceModelProgressEmitter<'a> {
    app: &'a AppHandle,
    model: String,
    started: Instant,
    last_emit_ms: Option<u64>,
    last_downloaded: u64,
    last_total: u64,
}

impl<'a> VoiceModelProgressEmitter<'a> {
    fn new(app: &'a AppHandle, model: &str) -> Self {
        Self {
            app,
            model: model.to_string(),
            started: Instant::now(),
            last_emit_ms: None,
            last_downloaded: 0,
            last_total: 0,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_now(
        &mut self,
        stage: &str,
        downloaded: u64,
        total: u64,
        percent: u8,
        message: &str,
        error: Option<&str>,
    ) {
        let elapsed_ms = self.started.elapsed().as_millis() as u64;
        self.last_emit_ms = Some(elapsed_ms);
        self.last_downloaded = downloaded;
        self.last_total = total;
        let payload = VoiceModelProgress {
            model: self.model.clone(),
            stage: stage.to_string(),
            downloaded_bytes: downloaded,
            total_bytes: total,
            percent,
            message: message.to_string(),
            error: error.map(str::to_string),
        };
        emit_voice_model_progress(self.app, &payload);
    }

    fn on_progress(&mut self, stage: &str, downloaded: u64, total: u64) {
        let elapsed_ms = self.started.elapsed().as_millis() as u64;
        self.last_downloaded = downloaded;
        self.last_total = total;
        if !voice_model_progress_due(elapsed_ms, self.last_emit_ms) {
            return;
        }
        let percent = download_percent(downloaded, total);
        let message = match stage {
            "engine" => "Baixando motor offline...",
            _ => "Baixando modelo offline...",
        };
        self.emit_now(stage, downloaded, total, percent, message, None);
    }

    fn emit_error(&mut self, downloaded: u64, total: u64, message: &str) {
        let percent = download_percent(downloaded, total);
        self.emit_now("error", downloaded, total, percent, message, Some(message));
    }

    fn emit_cancelled(&mut self, downloaded: u64, total: u64) {
        let (downloaded, total, percent, message) = voice_cancel_progress(downloaded, total);
        self.emit_now("error", downloaded, total, percent, message, Some(message));
    }
}

fn voice_download_cancelled_outcome(
    model: &str,
    downloaded_bytes: u64,
    started: Instant,
) -> VoiceModelOutcome {
    VoiceModelOutcome {
        status: "cancelled".to_string(),
        model: model.to_string(),
        message: "Download cancelado.".to_string(),
        downloaded_bytes,
        duration_ms: started.elapsed().as_millis() as u64,
    }
}

fn run_voice_model_download(
    app: &AppHandle,
    voice: &VoiceState,
    model_id: &str,
    cancel: &AtomicBool,
) -> Result<VoiceModelOutcome, String> {
    let started = Instant::now();
    let spec = find_offline_model(model_id)
        .ok_or_else(|| "Modelo offline inválido (use base, small ou turbo).".to_string())?;
    let base = voice_data_dir();
    let model_path = voice_model_path_in(&base, spec);
    let engine_ready = voice_engine_ready_in(&base);
    let model_downloaded = voice_model_downloaded_in(&base, spec);
    if engine_ready && model_downloaded {
        return Ok(VoiceModelOutcome {
            status: "already_downloaded".to_string(),
            model: spec.id.to_string(),
            message: format!("Modelo offline {} já baixado.", spec.label),
            downloaded_bytes: spec.expected_bytes,
            duration_ms: started.elapsed().as_millis() as u64,
        });
    }
    // Stop the local engine before replacing engine/model files on disk.
    stop_offline_engine(voice);
    let models_dir = voice_models_dir_in(&base);
    std::fs::create_dir_all(&models_dir)
        .map_err(|err| format!("Falha ao criar diretório de modelos offline: {err}"))?;
    let mut progress = VoiceModelProgressEmitter::new(app, spec.id);

    if !engine_ready {
        if cancel.load(Ordering::SeqCst) {
            progress.emit_cancelled(0, 0);
            return Ok(voice_download_cancelled_outcome(spec.id, 0, started));
        }
        progress.emit_now(
            "engine",
            0,
            WHISPER_ENGINE_EXPECTED_BYTES,
            0,
            "Baixando motor offline...",
            None,
        );
        let zip_path = base.join("whisper-engine.zip");
        let download = download_to_file(
            WHISPER_ENGINE_URL,
            &zip_path,
            ExpectedSize::Exact(WHISPER_ENGINE_EXPECTED_BYTES),
            |downloaded, total| {
                if cancel.load(Ordering::SeqCst) {
                    return false;
                }
                progress.on_progress("engine", downloaded, total);
                true
            },
        );
        let bytes = match download {
            Ok(DownloadOutcome::Complete { bytes }) => bytes,
            Ok(DownloadOutcome::Cancelled { bytes }) => {
                let _ = std::fs::remove_file(&zip_path);
                progress.emit_cancelled(bytes, WHISPER_ENGINE_EXPECTED_BYTES);
                return Ok(voice_download_cancelled_outcome(spec.id, bytes, started));
            }
            Err(err) => {
                let _ = std::fs::remove_file(&zip_path);
                let message = format!(
                    "Falha ao baixar o motor offline: {}",
                    sanitize_voice_error(&err.to_string(), None)
                );
                progress.emit_error(progress.last_downloaded, progress.last_total, &message);
                return Err(message);
            }
        };
        if bytes != WHISPER_ENGINE_EXPECTED_BYTES {
            let _ = std::fs::remove_file(&zip_path);
            let message = format!(
                "Motor offline inválido: tamanho inesperado ({bytes} bytes; esperado {WHISPER_ENGINE_EXPECTED_BYTES})."
            );
            progress.emit_error(bytes, WHISPER_ENGINE_EXPECTED_BYTES, &message);
            return Err(message);
        }
        let digest = match compute_file_sha256(&zip_path) {
            Ok(digest) => digest,
            Err(message) => {
                let _ = std::fs::remove_file(&zip_path);
                progress.emit_error(bytes, bytes, &message);
                return Err(message);
            }
        };
        if digest != WHISPER_ENGINE_SHA256 {
            let _ = std::fs::remove_file(&zip_path);
            let message = format!(
                "Motor offline inválido: SHA-256 inesperado (esperado {}, obtido {digest}). Download removido sem extração.",
                WHISPER_ENGINE_SHA256
            );
            progress.emit_error(bytes, bytes, &message);
            return Err(message);
        }
        progress.emit_now(
            "extract",
            bytes,
            bytes,
            100,
            "Extraindo motor offline...",
            None,
        );
        if let Err(message) = extract_whisper_engine(&zip_path, &base) {
            let _ = std::fs::remove_file(&zip_path);
            progress.emit_error(bytes, bytes, &message);
            return Err(message);
        }
        let _ = std::fs::remove_file(&zip_path);
        if !voice_engine_ready_in(&base) {
            let message =
                "Motor offline inválido: whisper-server.exe não encontrado após a extração."
                    .to_string();
            progress.emit_error(bytes, bytes, &message);
            return Err(message);
        }
    }

    if !model_downloaded {
        if cancel.load(Ordering::SeqCst) {
            progress.emit_cancelled(0, spec.expected_bytes);
            return Ok(voice_download_cancelled_outcome(spec.id, 0, started));
        }
        progress.emit_now(
            "model",
            0,
            spec.expected_bytes,
            0,
            "Baixando modelo offline...",
            None,
        );
        let download = download_to_file(
            spec.url,
            &model_path,
            ExpectedSize::Exact(spec.expected_bytes),
            |downloaded, total| {
                if cancel.load(Ordering::SeqCst) {
                    return false;
                }
                progress.on_progress("model", downloaded, total);
                true
            },
        );
        match download {
            Ok(DownloadOutcome::Complete { .. }) => {}
            Ok(DownloadOutcome::Cancelled { bytes }) => {
                progress.emit_cancelled(bytes, spec.expected_bytes);
                return Ok(voice_download_cancelled_outcome(spec.id, bytes, started));
            }
            Err(err) => {
                let message = format!(
                    "Falha ao baixar o modelo offline: {}",
                    sanitize_voice_error(&err.to_string(), None)
                );
                progress.emit_error(progress.last_downloaded, spec.expected_bytes, &message);
                return Err(message);
            }
        }
        if !voice_model_downloaded_in(&base, spec) {
            let message =
                "Modelo offline inválido após o download (tamanho inesperado).".to_string();
            progress.emit_error(spec.expected_bytes, spec.expected_bytes, &message);
            return Err(message);
        }
    }

    progress.emit_now(
        "done",
        spec.expected_bytes,
        spec.expected_bytes,
        100,
        &format!("Modelo offline {} pronto.", spec.label),
        None,
    );
    Ok(VoiceModelOutcome {
        status: "downloaded".to_string(),
        model: spec.id.to_string(),
        message: format!("Modelo offline {} baixado com sucesso.", spec.label),
        downloaded_bytes: spec.expected_bytes,
        duration_ms: started.elapsed().as_millis() as u64,
    })
}

#[tauri::command]
async fn download_voice_model(
    model: String,
    app: AppHandle,
    state: State<'_, AppState>,
    webview: tauri::Webview,
) -> Result<VoiceModelOutcome, String> {
    ensure_main_webview(&webview)?;
    if !cfg!(windows) {
        return Err(VOICE_OFFLINE_UNAVAILABLE_ERROR.to_string());
    }
    let spec = find_offline_model(&model)
        .ok_or_else(|| "Modelo offline inválido (use base, small ou turbo).".to_string())?;
    let voice = state.voice.clone();
    let registration = VoiceDownloadRegistration::begin(voice.clone())?;
    let cancel = registration.cancel_flag();
    let app_for_task = app.clone();
    let model_id = spec.id.to_string();
    tauri::async_runtime::spawn_blocking(move || {
        let _registration = registration;
        run_voice_model_download(&app_for_task, &voice, &model_id, &cancel)
    })
    .await
    .map_err(|err| format!("Tarefa de download do modelo falhou: {err}"))?
}

// ---------------------------------------------------------------------------
// Partial live transcription (latest-wins single worker per capture)
// ---------------------------------------------------------------------------

fn voice_partial_due(
    captured_ms: u64,
    last_partial_ms: Option<u64>,
    samples_len: usize,
    last_partial_samples: usize,
) -> bool {
    let interval_due = match last_partial_ms {
        None => captured_ms >= VOICE_PARTIAL_INTERVAL_MS,
        Some(last) => captured_ms.saturating_sub(last) >= VOICE_PARTIAL_INTERVAL_MS,
    };
    let new_samples = samples_len.saturating_sub(last_partial_samples);
    interval_due && new_samples >= VOICE_PARTIAL_MIN_NEW_SAMPLES
}

fn voice_partial_snapshot(samples: &[i16]) -> Vec<i16> {
    samples[..samples.len().min(VOICE_PARTIAL_MAX_SAMPLES)].to_vec()
}

fn voice_partial_text_is_new(text: &str, last_partial_text: &str) -> bool {
    let trimmed = text.trim();
    !trimmed.is_empty() && trimmed != last_partial_text.trim()
}

fn voice_partial_should_abort(
    stopped: bool,
    cancelled: bool,
    private_mode: bool,
    is_owner: bool,
) -> bool {
    stopped || cancelled || private_mode || !is_owner
}

fn voice_partial_emit_allowed(
    partial: &VoicePartialShared,
    cancelled: bool,
    private_mode: bool,
    is_owner: bool,
    epoch_unchanged: bool,
) -> bool {
    let slot = partial
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    !voice_partial_should_abort(slot.stop, cancelled, private_mode, is_owner) && epoch_unchanged
}

struct VoicePartialSlot {
    pending: Option<Vec<i16>>,
    stop: bool,
}

struct VoicePartialShared {
    state: Mutex<VoicePartialSlot>,
    condvar: Condvar,
}

impl VoicePartialShared {
    fn new() -> Self {
        Self {
            state: Mutex::new(VoicePartialSlot {
                pending: None,
                stop: false,
            }),
            condvar: Condvar::new(),
        }
    }
}

fn voice_partial_submit(shared: &VoicePartialShared, samples: Vec<i16>) {
    let mut slot = shared
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if slot.stop {
        let mut samples = samples;
        samples.fill(0);
        return;
    }
    if let Some(mut previous) = slot.pending.take() {
        previous.fill(0);
    }
    slot.pending = Some(samples);
    shared.condvar.notify_one();
}

fn voice_partial_stop(shared: &VoicePartialShared) {
    let mut slot = shared
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    slot.stop = true;
    if let Some(mut pending) = slot.pending.take() {
        pending.fill(0);
    }
    shared.condvar.notify_all();
}

/// Block until a snapshot is available or the partial worker is stopped
/// (`None`). Only the newest pending snapshot is kept.
fn voice_partial_take(shared: &VoicePartialShared) -> Option<Vec<i16>> {
    let mut slot = shared
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    loop {
        if slot.stop {
            return None;
        }
        if let Some(samples) = slot.pending.take() {
            return Some(samples);
        }
        slot = shared
            .condvar
            .wait(slot)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
    }
}

fn voice_partial_is_stopped(shared: &VoicePartialShared) -> bool {
    shared
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .stop
}

fn voice_owner_now(voice: &VoiceState, id: u64) -> bool {
    let inner = voice
        .inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    voice_is_owner(&inner, id)
}

struct VoicePartialHandle {
    shared: Arc<VoicePartialShared>,
}

impl VoicePartialHandle {
    fn submit(&self, samples: Vec<i16>) {
        voice_partial_submit(&self.shared, samples);
    }

    fn stop(&mut self) {
        voice_partial_stop(&self.shared);
    }
}

impl Drop for VoicePartialHandle {
    fn drop(&mut self) {
        voice_partial_stop(&self.shared);
    }
}

#[derive(Clone)]
enum VoiceBackend {
    Api(SttConfig),
    Offline { port: u16, inference_path: String },
}

impl VoiceBackend {
    fn transcribe(&self, wav: &[u8]) -> Result<String, ProviderError> {
        match self {
            VoiceBackend::Api(config) => transcribe_audio(config, wav),
            VoiceBackend::Offline {
                port,
                inference_path,
            } => transcribe_local_whisper(*port, inference_path, wav),
        }
    }

    fn api_key(&self) -> Option<&str> {
        match self {
            VoiceBackend::Api(config) => config.key(),
            VoiceBackend::Offline { .. } => None,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_voice_partial_worker(
    app: AppHandle,
    shared: Arc<VoiceState>,
    privacy: Arc<PrivacyState>,
    backend: VoiceBackend,
    id: u64,
    cancel: Arc<AtomicBool>,
) -> Option<VoicePartialHandle> {
    let partial = Arc::new(VoicePartialShared::new());
    let worker_partial = partial.clone();
    let spawned = std::thread::Builder::new()
        .name("mda-voice-partial".to_string())
        .spawn(move || {
            run_voice_partial_worker(app, worker_partial, shared, privacy, backend, id, cancel);
        });
    match spawned {
        Ok(_detached) => Some(VoicePartialHandle { shared: partial }),
        Err(_) => None,
    }
}

fn run_voice_partial_worker(
    app: AppHandle,
    partial: Arc<VoicePartialShared>,
    voice: Arc<VoiceState>,
    privacy: Arc<PrivacyState>,
    backend: VoiceBackend,
    id: u64,
    cancel: Arc<AtomicBool>,
) {
    let mut last_partial_text = String::new();
    let start_epoch = voice_capture_cancel_epoch(&voice);
    let should_abort = || {
        voice_partial_should_abort(
            voice_partial_is_stopped(&partial),
            cancel.load(Ordering::SeqCst),
            voice_private_mode_active(&privacy),
            voice_owner_now(&voice, id),
        ) || voice.capture_epoch_changed(start_epoch)
    };
    loop {
        let Some(mut samples) = voice_partial_take(&partial) else {
            return;
        };
        if should_abort() {
            samples.fill(0);
            return;
        }
        if samples.is_empty() {
            continue;
        }
        let mut wav = encode_wav_pcm16(&samples, VOICE_TARGET_RATE);
        samples.fill(0);
        drop(samples);
        if should_abort() {
            wav.fill(0);
            return;
        }
        let result = backend.transcribe(&wav);
        wav.fill(0);
        drop(wav);
        if should_abort() {
            return;
        }
        // Partial errors are intentionally ignored (no error spam).
        if let Ok(text) = result {
            let trimmed = text.trim();
            if voice_partial_text_is_new(trimmed, &last_partial_text) {
                // Re-check stop/cancel/private/ownership/epoch immediately
                // before emitting so no stale partial survives final/cancel.
                let allowed = voice_partial_emit_allowed(
                    &partial,
                    cancel.load(Ordering::SeqCst),
                    voice_private_mode_active(&privacy),
                    voice_owner_now(&voice, id),
                    !voice.capture_epoch_changed(start_epoch),
                );
                if !allowed {
                    return;
                }
                last_partial_text = trimmed.to_string();
                emit_voice_transcript(&app, trimmed, false, None);
            }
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
    idle_detail: &str,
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
    idle_detail.to_string()
}

fn voice_status_snapshot(state: &AppState, config: &SttConfig) -> VoiceStatus {
    let private_mode = is_private_mode(state);
    let voice_settings = read_voice_settings(&state.privacy);
    let (configured, provider, source, config_error, idle_detail) =
        if voice_settings.mode == VOICE_MODE_OFFLINE {
            let spec = offline_model_spec_or_default(&voice_settings.offline_model);
            let base = voice_data_dir();
            let readiness = voice_offline_readiness(
                spec,
                voice_engine_ready_in(&base),
                voice_model_downloaded_in(&base, spec),
            );
            (
                readiness.configured,
                "offline".to_string(),
                "local".to_string(),
                readiness.config_error,
                readiness.idle_detail,
            )
        } else {
            let (configured, provider, source) = voice_stt_status(config);
            (
                configured,
                provider,
                source,
                voice_stt_config_error(config),
                VOICE_IDLE_DETAIL.to_string(),
            )
        };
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
        &idle_detail,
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
fn voice_capture_cancel_epoch(voice: &VoiceState) -> u64 {
    voice.cancel_epoch.load(Ordering::SeqCst)
}

fn bump_voice_capture_cancel_epoch(voice: &VoiceState) -> u64 {
    voice
        .cancel_epoch
        .fetch_add(1, Ordering::SeqCst)
        .wrapping_add(1)
}

fn voice_engine_start_should_abort(
    voice: &VoiceState,
    expected_epoch: Option<u64>,
    extra_abort: bool,
) -> bool {
    extra_abort || expected_epoch.is_some_and(|epoch| voice.capture_epoch_changed(epoch))
}

impl VoiceState {
    fn capture_epoch_changed(&self, expected: u64) -> bool {
        self.cancel_epoch.load(Ordering::SeqCst) != expected
    }
}

fn cancel_voice_capture_hard_inner(
    app: &AppHandle,
    voice: &VoiceState,
    privacy: &PrivacyState,
    detail: &str,
) {
    // Every hard cancel (global stop, private mode, settings change) bumps the
    // capture epoch, even with no active capture, so an offline engine startup
    // awaiting `ensure_offline_engine` aborts promptly.
    bump_voice_capture_cancel_epoch(voice);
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
    backend: VoiceBackend,
    partial_enabled: bool,
    id: u64,
    cancel: Arc<AtomicBool>,
    stop_requested: Arc<AtomicBool>,
) {
    let _cleanup = VoiceWorkerCleanup {
        shared: &shared,
        id,
    };
    let api_key = backend.api_key().map(str::to_string);
    let mut capture = WasapiCapture::new();
    if cancel.load(Ordering::SeqCst) || voice_private_mode_active(&privacy) {
        // Cancelled/private before start: never touch the microphone.
        finish_voice_cancelled(&app, &shared, &privacy, id, VOICE_CANCELLED_DETAIL);
        return;
    }
    if let Err(err) = capture.start() {
        let message = sanitize_voice_error(
            &format!("Falha ao iniciar a captura de voz: {err}"),
            api_key.as_deref(),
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
    let mut partial = if partial_enabled {
        spawn_voice_partial_worker(
            app.clone(),
            shared.clone(),
            privacy.clone(),
            backend.clone(),
            id,
            cancel.clone(),
        )
    } else {
        None
    };
    let max_samples = (MAX_VOICE_DURATION_MS as usize) * (VOICE_TARGET_RATE as usize) / 1000;
    let mut samples: Vec<i16> = Vec::new();
    let mut captured_ms: u64 = 0;
    let mut last_level_emit_ms: Option<u64> = None;
    let mut last_privacy_recheck_ms: Option<u64> = None;
    let mut last_partial_ms: Option<u64> = None;
    let mut last_partial_samples: usize = 0;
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
                    VoiceVadDecision::Continue => {
                        if let Some(handle) = partial.as_ref() {
                            if vad.speech_detected()
                                && voice_partial_due(
                                    captured_ms,
                                    last_partial_ms,
                                    samples.len(),
                                    last_partial_samples,
                                )
                            {
                                last_partial_ms = Some(captured_ms);
                                last_partial_samples = samples.len();
                                handle.submit(voice_partial_snapshot(&samples));
                            }
                        }
                    }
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
                let message = sanitize_voice_error(
                    &format!("Falha na captura de voz: {err}"),
                    api_key.as_deref(),
                );
                finish_voice_error(&app, &shared, &privacy, id, &message, false);
                return;
            }
        }
    }

    if let Some(mut handle) = partial.take() {
        handle.stop();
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
    let result = backend.transcribe(&wav);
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
                sanitize_voice_error(&format!("Falha na transcrição: {err}"), api_key.as_deref());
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

fn voice_capture_active(state: &AppState) -> bool {
    let inner = state
        .voice
        .inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    inner.active.is_some()
}

/// Pure registration decision for a new voice capture. Checks the capture
/// epoch and private mode in a fixed order so a global stop or private-mode
/// transition that raced the preflight fails closed before any worker starts.
fn voice_capture_registration_decision(
    expected_epoch: Option<u64>,
    current_epoch: u64,
    private_mode: bool,
) -> Result<(), &'static str> {
    if expected_epoch.is_some_and(|expected| expected != current_epoch) {
        return Err(VOICE_CAPTURE_CANCELLED_ERROR);
    }
    if private_mode {
        return Err(VOICE_PRIVATE_ERROR);
    }
    Ok(())
}

fn start_voice_capture_with_backend(
    app: &AppHandle,
    state: &AppState,
    backend: VoiceBackend,
    partial_enabled: bool,
    expected_epoch: Option<u64>,
) -> Result<VoiceStatus, String> {
    if !WasapiCapture::is_supported() {
        return Err("Captura de voz indisponível nesta plataforma.".to_string());
    }
    let api_key = backend.api_key().map(str::to_string);
    let (id, cancel, stop_flag) = {
        let mut inner = state
            .voice
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Re-check the capture epoch while holding the voice lock before
        // registering `active`. Hard cancels bump the epoch before taking the
        // same lock, so either they observed our `active` and cancelled it or
        // we observe the changed epoch here and register nothing.
        if let Some(expected) = expected_epoch {
            if state.voice.capture_epoch_changed(expected) {
                return Err(VOICE_CAPTURE_CANCELLED_ERROR.to_string());
            }
        }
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
    if let Err(error) = voice_capture_registration_decision(
        expected_epoch,
        voice_capture_cancel_epoch(&state.voice),
        is_private_mode(state),
    ) {
        // Narrow the TOCTOU window: private mode toggled or a global stop /
        // hard cancel happened after the epoch check but before the capture
        // was registered as active. Hard-cancel the slot so no worker starts
        // and nothing is emitted as listening.
        cancel_voice_capture_hard(app, state, VOICE_CANCELLED_DETAIL);
        return Err(error.to_string());
    }
    emit_voice_state(app, "listening", VOICE_LISTENING_DETAIL, None);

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
                backend,
                partial_enabled,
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
                api_key.as_deref(),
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
                emit_voice_state(app, "error", &message, Some(&message));
            }
            return Err(message);
        }
    }
    let config_for_status = resolve_voice_stt_config();
    Ok(voice_status_snapshot(state, &config_for_status))
}

#[tauri::command]
async fn start_voice_capture(
    app: AppHandle,
    state: State<'_, AppState>,
    webview: tauri::Webview,
) -> Result<VoiceStatus, String> {
    ensure_main_webview(&webview)?;
    let start_epoch = voice_capture_cancel_epoch(&state.voice);
    let private_mode = is_private_mode(&state);
    let excluded_foreground = if private_mode {
        false
    } else {
        foreground_excluded(&state)
    };
    voice_capture_preflight(
        private_mode,
        excluded_foreground,
        voice_capture_active(&state),
    )
    .map_err(str::to_string)?;
    let voice_settings = read_voice_settings(&state.privacy);
    if voice_settings.mode != VOICE_MODE_OFFLINE {
        let config = resolve_voice_stt_config();
        if let Some(error) = voice_stt_config_error(&config) {
            return Err(error);
        }
        return start_voice_capture_with_backend(
            &app,
            &state,
            VoiceBackend::Api(config),
            voice_settings.partial_enabled,
            Some(start_epoch),
        );
    }
    if !cfg!(windows) {
        return Err(VOICE_OFFLINE_UNAVAILABLE_ERROR.to_string());
    }
    let spec = offline_model_spec_or_default(&voice_settings.offline_model);
    let base = voice_data_dir();
    voice_offline_ready_check(&base, spec)?;
    if !WasapiCapture::is_supported() {
        return Err("Captura de voz indisponível nesta plataforma.".to_string());
    }
    let voice_for_engine = state.voice.clone();
    let model_id = spec.id.to_string();
    // `start_epoch` was captured at command entry so a global stop during the
    // offline engine startup or after it still fails closed.
    let engine_result = tauri::async_runtime::spawn_blocking(move || {
        ensure_offline_engine(&voice_for_engine, &model_id, Some(start_epoch))
    })
    .await
    .map_err(|err| format!("Falha ao iniciar o motor offline: {err}"));
    let endpoint = match engine_result {
        Ok(Ok(endpoint)) => endpoint,
        Ok(Err(err)) => {
            if state.voice.capture_epoch_changed(start_epoch)
                || is_private_mode(&state)
                || foreground_excluded(&state)
            {
                stop_offline_engine(&state.voice);
            }
            return Err(err);
        }
        Err(err) => return Err(err),
    };
    // Re-check privacy/global-stop/excluded/settings after the engine start
    // await so a private-mode toggle, global stop or settings change while
    // starting fails closed and stops any engine that was just started.
    if is_private_mode(&state) {
        stop_offline_engine(&state.voice);
        return Err(VOICE_PRIVATE_ERROR.to_string());
    }
    if state.voice.capture_epoch_changed(start_epoch) {
        stop_offline_engine(&state.voice);
        return Err(VOICE_CAPTURE_CANCELLED_ERROR.to_string());
    }
    if foreground_excluded(&state) {
        stop_offline_engine(&state.voice);
        return Err(VOICE_EXCLUDED_ERROR.to_string());
    }
    let current = read_voice_settings(&state.privacy);
    if current.mode != VOICE_MODE_OFFLINE || current.offline_model != spec.id {
        stop_offline_engine(&state.voice);
        return Err(VOICE_OFFLINE_SETTINGS_CHANGED_ERROR.to_string());
    }
    let (port, inference_path) = endpoint;
    start_voice_capture_with_backend(
        &app,
        &state,
        VoiceBackend::Offline {
            port,
            inference_path,
        },
        current.partial_enabled,
        Some(start_epoch),
    )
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
            permissions: AgentPermissions {
                allowed_monitor: Some("primary".to_string()),
                allowed_targets: vec![AllowedTarget {
                    process_name: "Code.EXE".to_string(),
                    title: Some("Projeto".to_string()),
                }],
                allow_all_apps: false,
            },
            voice: VoiceSettings {
                mode: "offline".to_string(),
                offline_model: "turbo".to_string(),
                partial_enabled: true,
            },
        };
        save_settings_to_path(&path, &settings).unwrap();
        let loaded = load_settings_from_path(&path);
        assert_eq!(loaded.excluded_processes, vec!["notepad.exe"]);
        assert!(loaded.auto_replan);
        assert!(loaded.onboarding_completed);
        assert_eq!(
            loaded.voice,
            VoiceSettings {
                mode: "offline".to_string(),
                offline_model: "turbo".to_string(),
                partial_enabled: true,
            }
        );
        assert_eq!(
            loaded.permissions.allowed_monitor.as_deref(),
            Some("primary")
        );
        assert_eq!(
            loaded.permissions.allowed_targets,
            vec![AllowedTarget {
                process_name: "code.exe".to_string(),
                title: Some("Projeto".to_string()),
            }]
        );
        assert!(!loaded.permissions.allow_all_apps);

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
        assert_eq!(loaded.permissions, AgentPermissions::default());
        assert_eq!(loaded.voice, VoiceSettings::default());

        std::fs::write(
            &path,
            r#"{"voice":{"mode":"bogus","offlineModel":"giant","partialEnabled":true}}"#,
        )
        .unwrap();
        let loaded = load_settings_from_path(&path);
        assert_eq!(loaded.voice.mode, "api");
        assert_eq!(loaded.voice.offline_model, "base");
        assert!(loaded.voice.partial_enabled);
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
            permissions: Mutex::new(AgentPermissions::default()),
            voice: Mutex::new(VoiceSettings::default()),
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
        // Force API mode so the test does not depend on the local settings file
        // or downloaded offline assets.
        *state.privacy.voice.lock().unwrap() = VoiceSettings::default();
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

    #[test]
    fn voice_settings_normalize_lenient_and_strict() {
        let lenient = normalize_voice_settings_lenient(&VoiceSettings {
            mode: " OFFLINE ".to_string(),
            offline_model: "TURBO".to_string(),
            partial_enabled: true,
        });
        assert_eq!(lenient.mode, "offline");
        assert_eq!(lenient.offline_model, "turbo");
        assert!(lenient.partial_enabled);

        let fallback = normalize_voice_settings_lenient(&VoiceSettings {
            mode: "weird".to_string(),
            offline_model: "giant".to_string(),
            partial_enabled: false,
        });
        assert_eq!(fallback, VoiceSettings::default());

        let strict =
            normalize_voice_settings_strict(" Offline ", " SMALL ", true).expect("valid settings");
        assert_eq!(strict.mode, "offline");
        assert_eq!(strict.offline_model, "small");
        assert!(strict.partial_enabled);
        let api = normalize_voice_settings_strict("api", "base", false).expect("valid api");
        assert_eq!(api, VoiceSettings::default());
        assert!(normalize_voice_settings_strict("local", "base", false).is_err());
        assert!(normalize_voice_settings_strict("api", "giant", false).is_err());
        assert!(normalize_voice_settings_strict("api", "", false).is_err());
    }

    #[test]
    fn voice_settings_view_reports_models_and_offline_detail() {
        let offline = VoiceSettings {
            mode: "offline".to_string(),
            offline_model: "small".to_string(),
            partial_enabled: true,
        };
        let missing_model = build_voice_settings_view(&offline, true, |_| false);
        assert_eq!(missing_model.mode, "offline");
        assert_eq!(missing_model.offline_model, "small");
        assert!(missing_model.partial_enabled);
        assert!(missing_model.engine_ready);
        assert_eq!(missing_model.models.len(), 3);
        let ids: Vec<&str> = missing_model
            .models
            .iter()
            .map(|model| model.id.as_str())
            .collect();
        assert_eq!(ids, vec!["base", "small", "turbo"]);
        let sizes: Vec<u32> = missing_model.models.iter().map(|m| m.size_mb).collect();
        assert_eq!(sizes, vec![60, 190, 574]);
        assert!(missing_model.models.iter().all(|model| !model.downloaded));
        assert!(missing_model.detail.contains("Modelo offline não baixado"));
        assert!(missing_model.models[0].label.contains("rápido"));
        assert!(missing_model.models[2].label.contains("GPU"));

        let engine_missing = build_voice_settings_view(&offline, false, |spec| spec.id == "small");
        assert!(!engine_missing.engine_ready);
        assert!(engine_missing.models[1].downloaded);
        assert!(!engine_missing.models[0].downloaded);
        assert!(engine_missing.detail.contains("Motor offline ausente"));

        let ready = build_voice_settings_view(&offline, true, |spec| spec.id == "small");
        assert!(ready.engine_ready);
        assert!(ready.detail.contains("Voz offline pronta"));
        assert!(ready.detail.contains("Small"));

        let api = build_voice_settings_view(&VoiceSettings::default(), false, |_| false);
        assert_eq!(api.mode, "api");
        assert_eq!(api.offline_model, "base");
        assert!(!api.partial_enabled);
        assert!(api.detail.contains("Modo API"));
    }

    #[test]
    fn voice_offline_readiness_reports_missing_model_engine_and_ready() {
        let spec = offline_model_spec_or_default("base");
        let missing_model = voice_offline_readiness(spec, true, false);
        assert!(!missing_model.configured);
        assert_eq!(
            missing_model.config_error.as_deref(),
            Some(VOICE_OFFLINE_MODEL_MISSING_ERROR)
        );
        assert!(missing_model.idle_detail.contains("Voz offline pronta"));

        let missing_engine = voice_offline_readiness(spec, false, true);
        assert!(!missing_engine.configured);
        assert_eq!(
            missing_engine.config_error.as_deref(),
            Some(VOICE_OFFLINE_ENGINE_MISSING_ERROR)
        );

        let ready = voice_offline_readiness(spec, true, true);
        assert!(ready.configured);
        assert_eq!(ready.config_error, None);
        assert!(ready.idle_detail.contains("Voz offline pronta"));
        assert!(ready.idle_detail.contains("Base"));

        if !cfg!(windows) {
            let unavailable = voice_offline_readiness(spec, true, true);
            assert!(!unavailable.configured);
            assert_eq!(
                unavailable.config_error.as_deref(),
                Some(VOICE_OFFLINE_UNAVAILABLE_ERROR)
            );
        }
    }

    #[test]
    fn voice_status_snapshot_offline_reports_local_provider() {
        use mda_provider::stt::{SttKeySource, SttProvider};

        let state = AppState::default();
        *state.privacy.voice.lock().unwrap() = VoiceSettings {
            mode: "offline".to_string(),
            offline_model: "base".to_string(),
            partial_enabled: true,
        };
        let config = SttConfig {
            provider: SttProvider::OpenAI,
            url: mda_provider::stt::DEFAULT_OPENAI_STT_URL.to_string(),
            model: mda_provider::stt::DEFAULT_OPENAI_STT_MODEL.to_string(),
            api_key: None,
            key_source: SttKeySource::Missing,
        };
        let status = voice_status_snapshot(&state, &config);
        assert_eq!(status.stt_provider, "offline");
        assert_eq!(status.stt_source, "local");
        assert_eq!(status.max_duration_ms, MAX_VOICE_DURATION_MS);
        assert_eq!(status.status, "idle");
        let base = voice_data_dir();
        let spec = offline_model_spec_or_default("base");
        let readiness = voice_offline_readiness(
            spec,
            voice_engine_ready_in(&base),
            voice_model_downloaded_in(&base, spec),
        );
        assert_eq!(status.stt_configured, readiness.configured);
        if !readiness.configured {
            assert_eq!(status.detail, readiness.config_error.unwrap_or_default());
        }
    }

    #[test]
    fn voice_settings_and_model_contracts_serialize_camel_case() {
        let view = build_voice_settings_view(&VoiceSettings::default(), true, |_| false);
        let value = serde_json::to_value(&view).unwrap();
        for key in [
            "mode",
            "offlineModel",
            "partialEnabled",
            "engineReady",
            "models",
            "detail",
        ] {
            assert!(value.get(key).is_some(), "missing key {key}");
        }
        assert!(value.get("offline_model").is_none());
        assert!(value.get("engine_ready").is_none());
        assert_eq!(value["models"][0]["id"], "base");
        assert_eq!(value["models"][0]["sizeMb"], 60);
        assert_eq!(value["models"][0]["downloaded"], false);

        let outcome = VoiceModelOutcome {
            status: "downloaded".to_string(),
            model: "base".to_string(),
            message: "ok".to_string(),
            downloaded_bytes: 10,
            duration_ms: 20,
        };
        let outcome_value = serde_json::to_value(&outcome).unwrap();
        for key in [
            "status",
            "model",
            "message",
            "downloadedBytes",
            "durationMs",
        ] {
            assert!(outcome_value.get(key).is_some(), "missing key {key}");
        }
        assert!(outcome_value.get("downloaded_bytes").is_none());

        let progress = VoiceModelProgress {
            model: "turbo".to_string(),
            stage: "model".to_string(),
            downloaded_bytes: 5,
            total_bytes: 10,
            percent: 50,
            message: "Baixando".to_string(),
            error: None,
        };
        let progress_value = serde_json::to_value(&progress).unwrap();
        for key in [
            "model",
            "stage",
            "downloadedBytes",
            "totalBytes",
            "percent",
            "message",
            "error",
        ] {
            assert!(progress_value.get(key).is_some(), "missing key {key}");
        }
        assert_eq!(progress_value["percent"], 50);
        assert!(progress_value["error"].is_null());
        assert!(progress_value.get("downloaded_bytes").is_none());
    }

    #[test]
    fn voice_model_progress_percent_and_throttle_helpers() {
        assert_eq!(download_percent(0, 100), 0);
        assert_eq!(download_percent(25, 100), 25);
        assert_eq!(download_percent(100, 100), 100);
        assert_eq!(download_percent(150, 100), 100);
        assert_eq!(download_percent(10, 0), 0);

        assert!(voice_model_progress_due(0, None));
        assert!(voice_model_progress_due(200, Some(0)));
        assert!(!voice_model_progress_due(199, Some(0)));
        assert!(voice_model_progress_due(1000, Some(800)));
        assert!(!voice_model_progress_due(900, Some(800)));
    }

    #[test]
    fn voice_download_registration_is_single_flight_and_cancellable() {
        let voice = Arc::new(VoiceState::default());
        let registration = VoiceDownloadRegistration::begin(voice.clone()).expect("first begins");
        assert_eq!(
            VoiceDownloadRegistration::begin(voice.clone())
                .err()
                .as_deref(),
            Some(VOICE_DOWNLOAD_IN_PROGRESS_ERROR)
        );
        let cancel = registration.cancel_flag();
        assert!(!cancel.load(Ordering::SeqCst));
        cancel_voice_download(&voice);
        assert!(cancel.load(Ordering::SeqCst));
        drop(registration);
        assert!(voice.download.lock().unwrap().is_none());
        let second = VoiceDownloadRegistration::begin(voice.clone()).expect("slot cleared");
        assert!(!second.cancel_flag().load(Ordering::SeqCst));
    }

    #[test]
    fn voice_partial_scheduling_snapshot_and_dedupe() {
        assert!(!voice_partial_due(899, None, 20_000, 0));
        assert!(!voice_partial_due(900, None, 11_199, 0));
        assert!(voice_partial_due(900, None, 14_400, 0));
        assert!(!voice_partial_due(1_799, Some(900), 30_000, 14_400));
        assert!(voice_partial_due(1_800, Some(900), 30_000, 14_400));
        assert!(!voice_partial_due(1_800, Some(900), 25_599, 14_400));
        assert!(voice_partial_due(1_800, Some(900), 25_600, 14_400));

        let samples: Vec<i16> = (0..300_000).map(|i| (i % 1000) as i16).collect();
        let snapshot = voice_partial_snapshot(&samples);
        assert_eq!(snapshot.len(), VOICE_PARTIAL_MAX_SAMPLES);
        assert_eq!(VOICE_PARTIAL_MAX_SAMPLES, 240_000);
        assert_eq!(snapshot[0], 0);
        assert_eq!(snapshot[239_999], 999);
        let short = voice_partial_snapshot(&samples[..100]);
        assert_eq!(short.len(), 100);

        assert!(!voice_partial_text_is_new("", ""));
        assert!(!voice_partial_text_is_new("   ", ""));
        assert!(!voice_partial_text_is_new(" olá ", "olá"));
        assert!(voice_partial_text_is_new("olá mundo", "olá"));
    }

    #[test]
    fn voice_partial_slot_keeps_latest_snapshot_and_stop_clears_pending() {
        let shared = VoicePartialShared::new();
        voice_partial_submit(&shared, vec![1, 2, 3]);
        voice_partial_submit(&shared, vec![4, 5]);
        assert_eq!(voice_partial_take(&shared), Some(vec![4, 5]));

        // While stopped no snapshot is published and pending is dropped.
        voice_partial_submit(&shared, vec![6]);
        voice_partial_stop(&shared);
        assert!(voice_partial_is_stopped(&shared));
        assert!(shared.state.lock().unwrap().pending.is_none());
        assert_eq!(voice_partial_take(&shared), None);
        voice_partial_submit(&shared, vec![7]);
        assert!(shared.state.lock().unwrap().pending.is_none());

        assert!(voice_partial_should_abort(true, false, false, true));
        assert!(voice_partial_should_abort(false, true, false, true));
        assert!(voice_partial_should_abort(false, false, true, true));
        assert!(voice_partial_should_abort(false, false, false, false));
        assert!(!voice_partial_should_abort(false, false, false, true));
    }

    #[test]
    fn voice_engine_args_threads_tail_and_lookup() {
        let args = whisper_server_args(
            Path::new(r"C:\models\ggml-base-q5_1.bin"),
            9123,
            4,
            "/inference-0123456789abcdef",
        );
        assert_eq!(
            args,
            vec![
                "-m",
                r"C:\models\ggml-base-q5_1.bin",
                "--host",
                "127.0.0.1",
                "--port",
                "9123",
                "--inference-path",
                "/inference-0123456789abcdef",
                "-l",
                "pt",
                "-nt",
                "-t",
                "4",
            ]
        );
        assert_eq!(voice_engine_thread_count(0), 1);
        assert_eq!(voice_engine_thread_count(2), 2);
        assert_eq!(voice_engine_thread_count(32), 4);

        let mut buffer = Vec::new();
        push_bounded_tail(&mut buffer, b"abcdef", 4);
        assert_eq!(buffer, b"cdef");
        push_bounded_tail(&mut buffer, b"gh", 4);
        assert_eq!(buffer, b"efgh");
        push_bounded_tail(&mut buffer, b"0123456789", 4);
        assert_eq!(buffer, b"6789");

        let dir = std::env::temp_dir().join(format!(
            "mda-voice-engine-lookup-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let base = dir.join("voice");
        assert!(find_whisper_server_exe_in(&base).is_none());
        assert!(!voice_engine_ready_in(&base));
        let spec = offline_model_spec_or_default("base");
        assert!(!voice_model_downloaded_in(&base, spec));
        let release = base.join("engine").join("Release");
        std::fs::create_dir_all(&release).unwrap();
        std::fs::write(release.join(WHISPER_SERVER_EXE), b"stub").unwrap();
        assert_eq!(
            find_whisper_server_exe_in(&base),
            Some(release.join(WHISPER_SERVER_EXE))
        );
        assert!(voice_engine_ready_in(&base));
        let nested_base = dir.join("voice2");
        let nested = nested_base.join("engine").join("bin");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join(WHISPER_SERVER_EXE), b"stub").unwrap();
        assert!(voice_engine_ready_in(&nested_base));
        let model_path = voice_model_path_in(&base, spec);
        std::fs::create_dir_all(model_path.parent().unwrap()).unwrap();
        std::fs::write(&model_path, b"wrong-size").unwrap();
        assert!(!voice_model_downloaded_in(&base, spec));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opencode_native_prompt_keeps_slash_command_first_and_bounds_context() {
        let command = build_ocm_slash_command("orchestrate", Some("corrigir build")).unwrap();
        assert_eq!(command, "/orchestrate corrigir build");
        assert_eq!(build_opencode_native_prompt(&command, None), command);
        assert_eq!(build_opencode_native_prompt(&command, Some("   ")), command);

        let long_goal = "g".repeat(400);
        let input = ScreenContextInput {
            private_mode: false,
            excluded_foreground: false,
            mode: "drive".to_string(),
            foreground_title: Some("Segredo DEEPSEEK_API_KEY=sk-1234567890abcdef".to_string()),
            foreground_process: Some("opencode.exe".to_string()),
            plan: Some(ScreenContextPlan {
                plan_id: 7,
                goal: long_goal,
                total_steps: 3,
                executed_steps: 1,
            }),
            perception_running: true,
            perception_monitor_id: Some("monitor-1".to_string()),
            mcp_url: Some("http://127.0.0.1:8765/mcp".to_string()),
            mcp_available: Some(true),
        };
        let context = build_screen_context(&input).expect("context");
        assert!(context.chars().count() <= OPENCODE_NATIVE_CONTEXT_MAX_CHARS);
        assert!(context.contains("Modo de execução: drive."));
        assert!(
            context.contains("Janela em foco: \"Segredo DEEPSEEK_API_KEY=***\" (opencode.exe).")
        );
        assert!(!context.contains("sk-1234567890abcdef"));
        assert!(context.contains("Último plano: id 7"));
        assert!(context.contains("3 passos, 1 executados"));
        assert!(context.contains("Percepção contínua ativa (monitor monitor-1)."));
        assert!(context.contains("Servidor MCP local: http://127.0.0.1:8765/mcp."));
        assert!(context.contains(
            "Ferramentas MCP locais do MultiDive disponíveis para observar/agir na tela."
        ));
        assert!(context.contains(
            "Para observar ou agir na tela, use as ferramentas MCP locais do MultiDive quando configuradas."
        ));

        let prompt = build_opencode_native_prompt(&command, Some(&context));
        assert!(prompt.starts_with("/orchestrate corrigir build"));
        assert!(prompt.contains("\n\nContexto atual da tela (MultiDive):\n"));
        let marker_index = prompt.find("Contexto atual da tela").unwrap();
        assert!(prompt[..marker_index].contains("/orchestrate corrigir build"));
        assert!(prompt[marker_index..].contains("Modo de execução: drive."));
        assert!(prompt[marker_index..].contains("Último plano: id 7"));
    }

    #[test]
    fn opencode_native_mcp_note_is_not_labeled_as_screen_context() {
        let command = "/plan algo";
        let note = "Ferramentas MCP locais do MultiDive disponíveis para observar/agir na tela.";
        let prompt = build_opencode_native_prompt_with_mcp(command, None, Some(note));
        assert!(prompt.starts_with(command));
        assert!(prompt.contains(note));
        assert!(!prompt.contains("Contexto atual da tela"));

        let context = "Modo de execução: preview.";
        let prompt_with_context =
            build_opencode_native_prompt_with_mcp(command, Some(context), Some(note));
        assert!(prompt_with_context.starts_with(command));
        assert!(prompt_with_context.contains("Contexto atual da tela (MultiDive):"));
        assert!(prompt_with_context.contains(context));
        assert!(!prompt_with_context.contains(note));

        let without_note = build_opencode_native_prompt_with_mcp(command, None, None);
        assert_eq!(without_note, command);
    }

    #[test]
    fn opencode_native_context_omits_private_excluded_and_missing_target() {
        let base = ScreenContextInput {
            private_mode: false,
            excluded_foreground: false,
            mode: "preview".to_string(),
            foreground_title: None,
            foreground_process: None,
            plan: None,
            perception_running: false,
            perception_monitor_id: None,
            mcp_url: None,
            mcp_available: None,
        };
        assert!(build_screen_context(&ScreenContextInput {
            private_mode: true,
            ..base.clone()
        })
        .is_none());
        assert!(build_screen_context(&ScreenContextInput {
            excluded_foreground: true,
            ..base.clone()
        })
        .is_none());

        let context = build_screen_context(&base).expect("minimal context");
        assert!(context.contains("Modo de execução: preview."));
        assert!(!context.contains("Janela em foco"));
        assert!(context.chars().count() <= OPENCODE_NATIVE_CONTEXT_MAX_CHARS);

        let blank_target = ScreenContextInput {
            foreground_title: Some("   ".to_string()),
            foreground_process: Some("opencode.exe".to_string()),
            ..base
        };
        let context = build_screen_context(&blank_target).expect("context without title");
        assert!(!context.contains("Janela em foco"));
        assert!(context.contains("Para observar ou agir na tela"));
    }

    #[test]
    fn opencode_native_output_capture_is_bounded_and_redacted() {
        let mut capture = BoundedCapture::new(5);
        capture.push(b"abc");
        capture.push(b"defgh");
        assert_eq!(capture.into_bytes(), b"abcde".to_vec());

        let mut empty_capture = BoundedCapture::new(0);
        empty_capture.push(b"abc");
        assert!(empty_capture.into_bytes().is_empty());

        let mut source = vec![b'x'; OPENCODE_NATIVE_MAX_CAPTURE_BYTES + 50_000];
        source.extend_from_slice(&[b'y'; 100]);
        let drained = drain_bounded_reader(
            std::io::Cursor::new(source),
            OPENCODE_NATIVE_MAX_CAPTURE_BYTES,
        );
        assert_eq!(drained.len(), OPENCODE_NATIVE_MAX_CAPTURE_BYTES);
        assert!(drained.iter().all(|byte| *byte == b'x'));

        let raw = format!(
            "inicio sk-abcdef1234567890 {}",
            "z".repeat(OPENCODE_NATIVE_MAX_OUTPUT_CHARS + 500)
        );
        let formatted = format_opencode_native_output(&raw);
        assert!(!formatted.contains("sk-abcdef1234567890"));
        assert!(formatted.contains("sk-***"));
        assert!(formatted.chars().count() <= OPENCODE_NATIVE_MAX_OUTPUT_CHARS);
        assert!(formatted.ends_with('…'));
    }

    #[test]
    fn opencode_native_status_messages_and_outcome_mapping() {
        assert_eq!(opencode_native_status(false, false, Some(0)), "executed");
        assert_eq!(opencode_native_status(false, false, Some(2)), "failed");
        assert_eq!(opencode_native_status(false, false, None), "failed");
        assert_eq!(opencode_native_status(false, true, Some(0)), "timed_out");
        assert_eq!(opencode_native_status(true, true, Some(0)), "cancelled");
        assert_eq!(
            opencode_native_message("executed", Some(0)),
            "OpenCode concluiu a execução (código 0)."
        );
        assert_eq!(
            opencode_native_message("failed", Some(3)),
            "OpenCode retornou código 3."
        );
        assert_eq!(
            opencode_native_message("timed_out", None),
            "OpenCode excedeu o tempo limite (120 s) e foi encerrado."
        );
        assert_eq!(
            opencode_native_message("cancelled", None),
            "Execução do OpenCode cancelada."
        );

        let result = OpenCodeNativeProcessResult {
            exit_code: Some(0),
            stdout: "ok Bearer supersecrettoken123".to_string(),
            stderr: "erro sk-abcdef1234567890".to_string(),
            cancelled: false,
            timed_out: false,
        };
        let outcome = build_opencode_native_outcome(
            "opencode run /plan segredo sk-abcdef1234567890",
            42,
            true,
            Some("Contexto da tela omitido: o app em foco está na lista de exclusões."),
            result,
        );
        assert_eq!(outcome.status, "executed");
        assert_eq!(outcome.exit_code, Some(0));
        assert_eq!(outcome.duration_ms, 42);
        assert!(outcome.screen_context_included);
        assert!(!outcome.cancelled && !outcome.timed_out);
        assert!(!outcome.command_preview.contains("sk-abcdef1234567890"));
        assert!(outcome.command_preview.chars().count() <= 160);
        assert!(outcome.stdout.contains("Bearer ***"));
        assert!(!outcome.stdout.contains("supersecrettoken123"));
        assert!(!outcome.stderr.contains("sk-abcdef1234567890"));
        assert!(outcome
            .message
            .starts_with("OpenCode concluiu a execução (código 0)."));
        assert!(outcome.message.contains("lista de exclusões"));

        let value = serde_json::to_value(&outcome).unwrap();
        for key in [
            "status",
            "commandPreview",
            "exitCode",
            "stdout",
            "stderr",
            "durationMs",
            "cancelled",
            "timedOut",
            "screenContextIncluded",
            "message",
        ] {
            assert!(value.get(key).is_some(), "missing key {key}");
        }
        assert!(value.get("command_preview").is_none());
        assert!(value.get("screen_context_included").is_none());
        assert_eq!(value["screenContextIncluded"], true);

        let cancelled = build_opencode_native_outcome(
            "preview",
            5,
            false,
            None,
            OpenCodeNativeProcessResult {
                exit_code: Some(1),
                stdout: String::new(),
                stderr: String::new(),
                cancelled: true,
                timed_out: true,
            },
        );
        assert_eq!(cancelled.status, "cancelled");
        assert!(cancelled.cancelled && cancelled.timed_out);
        assert_eq!(cancelled.exit_code, Some(1));

        let timed = build_opencode_native_outcome(
            "preview",
            5,
            false,
            None,
            OpenCodeNativeProcessResult {
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                cancelled: false,
                timed_out: true,
            },
        );
        assert_eq!(timed.status, "timed_out");
        assert_eq!(timed.exit_code, None);
        assert!(timed.timed_out);
        assert!(timed.message.contains("tempo limite"));

        let failed = build_opencode_native_outcome(
            "preview",
            5,
            false,
            None,
            OpenCodeNativeProcessResult {
                exit_code: Some(7),
                stdout: String::new(),
                stderr: String::new(),
                cancelled: false,
                timed_out: false,
            },
        );
        assert_eq!(failed.status, "failed");
        assert_eq!(failed.message, "OpenCode retornou código 7.");

        assert!(
            opencode_native_spawn_error("program not found").starts_with(
                "Falha ao iniciar o OpenCode (instale o CLI ou defina MDA_OPENCODE_BIN): "
            )
        );
    }

    #[test]
    fn opencode_native_single_flight_guard_and_cancel() {
        let shared = Arc::new(OpenCodeNativeState::default());
        let registration = OpenCodeNativeRegistration::begin(shared.clone()).unwrap();
        let cancel = registration.cancel_flag();
        assert!(!cancel.load(Ordering::SeqCst));
        let err = OpenCodeNativeRegistration::begin(shared.clone())
            .err()
            .expect("second run must fail");
        assert_eq!(
            err,
            "Já existe uma tarefa do OpenCode em execução. Aguarde ou use a parada global."
        );
        cancel.store(true, Ordering::SeqCst);
        assert!(cancel.load(Ordering::SeqCst));
        drop(registration);
        let second = OpenCodeNativeRegistration::begin(shared).unwrap();
        assert!(!second.cancel_flag().load(Ordering::SeqCst));
        drop(second);

        let state = AppState::default();
        let state_registration =
            OpenCodeNativeRegistration::begin(state.opencode_native.clone()).unwrap();
        cancel_opencode_native(&state);
        assert!(state_registration.cancel_flag().load(Ordering::SeqCst));
        drop(state_registration);
        let after = OpenCodeNativeRegistration::begin(state.opencode_native.clone()).unwrap();
        assert!(!after.cancel_flag().load(Ordering::SeqCst));
    }

    #[test]
    fn opencode_native_program_resolution_and_preview() {
        assert_eq!(
            mda_ocm::resolve_program_with(None, &[], None, &[], "opencode").program,
            PathBuf::from("opencode")
        );
        assert_eq!(
            mda_ocm::resolve_program_with(Some("   "), &[], None, &[], "opencode").program,
            PathBuf::from("opencode")
        );
        assert_eq!(
            mda_ocm::resolve_program_with(
                Some("  C:\\tools\\opencode.exe  "),
                &[],
                None,
                &[],
                "opencode"
            )
            .program,
            PathBuf::from("C:\\tools\\opencode.exe")
        );
        assert_eq!(
            opencode_program_display_name(Path::new("C:\\tools\\opencode.exe")),
            "opencode.exe"
        );
        assert_eq!(
            opencode_native_command_preview(
                Path::new("C:\\tools\\opencode.exe"),
                "/plan algo",
                false
            ),
            "opencode.exe run /plan algo"
        );
        assert_eq!(
            opencode_native_command_preview(Path::new("opencode"), "/plan algo", true),
            "opencode run /plan algo …"
        );
        // Desktop bundled CLI is shown as friendly `opencode`, never the full path.
        let desktop_cli = Path::new(
            r"C:\Users\diego\AppData\Roaming\ai.opencode.desktop\cli\2.5.1-x64\opencode-cli.exe",
        );
        assert_eq!(opencode_program_display_name(desktop_cli), "opencode");
        let preview = opencode_native_command_preview(desktop_cli, "/plan algo", false);
        assert_eq!(preview, "opencode run /plan algo");
        assert!(!preview.contains("diego"), "{preview}");
        assert_eq!(
            opencode_program_display_name(Path::new("C:\\tools\\opencode-cli.cmd")),
            "opencode"
        );
    }

    #[test]
    fn opencode_runtime_status_detail_and_version_line_helpers() {
        let ready = build_opencode_runtime_status(
            true,
            true,
            true,
            Some("2.5.1".to_string()),
            Some("0.12.0".to_string()),
        );
        assert_eq!(ready.detail, "OpenCode e OCM prontos.");
        assert!(ready.npm_available && ready.opencode_available && ready.ocm_available);

        let missing_both = build_opencode_runtime_status(true, false, false, None, None);
        assert_eq!(
            missing_both.detail,
            "OpenCode e OCM não encontrados — clique em Instalar."
        );
        assert!(missing_both.opencode_version.is_none());

        let missing_ocm = build_opencode_runtime_status(true, true, false, None, None);
        assert_eq!(
            missing_ocm.detail,
            "OCM não encontrado — clique em Instalar."
        );
        let missing_opencode = build_opencode_runtime_status(true, false, true, None, None);
        assert_eq!(
            missing_opencode.detail,
            "OpenCode não encontrado — clique em Instalar."
        );
        let no_npm = build_opencode_runtime_status(false, true, true, None, None);
        assert_eq!(no_npm.detail, "npm não encontrado no PATH.");
        let no_npm_missing = build_opencode_runtime_status(false, false, false, None, None);
        assert!(no_npm_missing
            .detail
            .starts_with("OpenCode e OCM não encontrados — clique em Instalar."));
        assert!(no_npm_missing
            .detail
            .contains("npm não encontrado no PATH."));

        let value = serde_json::to_value(&ready).unwrap();
        for key in [
            "npmAvailable",
            "opencodeAvailable",
            "ocmAvailable",
            "opencodeVersion",
            "ocmVersion",
            "detail",
        ] {
            assert!(value.get(key).is_some(), "missing key {key}");
        }
        assert!(value.get("npm_available").is_none());

        assert_eq!(
            first_version_line("  opencode 2.5.1  \nsecond", ""),
            Some("opencode 2.5.1".to_string())
        );
        assert_eq!(
            first_version_line("", "\n  ocm 0.12.0\n"),
            Some("ocm 0.12.0".to_string())
        );
        assert_eq!(first_version_line("  \n\t\n", ""), None);
        let redacted = first_version_line("token sk-abcdef1234567890", "").unwrap();
        assert!(!redacted.contains("sk-abcdef1234567890"));
        assert!(redacted.contains("sk-***"));
        let long = "v".repeat(VERSION_LINE_MAX_CHARS + 50);
        let bounded = first_version_line(&long, "").unwrap();
        assert!(bounded.chars().count() <= VERSION_LINE_MAX_CHARS);
        assert!(bounded.ends_with('…'));
    }

    #[test]
    fn opencode_runtime_status_reports_ocm_plugin_install() {
        let plugin_only = build_opencode_runtime_status_with_plugin(
            true,
            true,
            true,
            Some("opencode v2.5.1".to_string()),
            Some(OCM_PLUGIN_VERSION_LABEL.to_string()),
            Some("plugin opencode-master (manifesto) em C:\\Users\\x\\.config\\opencode"),
        );
        assert_eq!(
            plugin_only.detail,
            "OpenCode 2.5.1 + OCM (plugin do OpenCode) prontos."
        );
        assert!(plugin_only.opencode_available && plugin_only.ocm_available);
        assert_eq!(
            plugin_only.ocm_version.as_deref(),
            Some("plugin (OpenCode)")
        );
        assert_eq!(
            plugin_only.opencode_version.as_deref(),
            Some("opencode v2.5.1")
        );

        // Plugin ready detail does not hide behind a missing npm (no install needed).
        let plugin_no_npm = build_opencode_runtime_status_with_plugin(
            false,
            true,
            true,
            Some("opencode v2.5.1".to_string()),
            Some(OCM_PLUGIN_VERSION_LABEL.to_string()),
            Some("plugin OCM"),
        );
        assert_eq!(
            plugin_no_npm.detail,
            "OpenCode 2.5.1 + OCM (plugin do OpenCode) prontos."
        );

        // Without a parseable version line, keep a friendly detail.
        let plugin_unknown_version = build_opencode_runtime_status_with_plugin(
            true,
            true,
            true,
            None,
            Some(OCM_PLUGIN_VERSION_LABEL.to_string()),
            Some("plugin OCM"),
        );
        assert_eq!(
            plugin_unknown_version.detail,
            "OpenCode + OCM (plugin do OpenCode) prontos."
        );

        // Plugin present but OpenCode CLI missing still asks to install OpenCode.
        let plugin_no_opencode = build_opencode_runtime_status_with_plugin(
            true,
            false,
            true,
            None,
            Some(OCM_PLUGIN_VERSION_LABEL.to_string()),
            Some("plugin OCM"),
        );
        assert_eq!(
            plugin_no_opencode.detail,
            "OpenCode não encontrado — clique em Instalar."
        );

        // A real CLI ocm version keeps the default ready detail even if a
        // plugin also exists (CLI wins for the bridge).
        let cli_plus_plugin = build_opencode_runtime_status_with_plugin(
            true,
            true,
            true,
            Some("opencode v2.5.1".to_string()),
            Some("ocm 0.12.0".to_string()),
            Some("plugin OCM"),
        );
        assert_eq!(cli_plus_plugin.detail, "OpenCode e OCM prontos.");

        assert_eq!(
            extract_version_triplet("opencode v2.5.1"),
            Some("2.5.1".to_string())
        );
        assert_eq!(
            extract_version_triplet("2.5.1-x64"),
            Some("2.5.1".to_string())
        );
        assert_eq!(
            extract_version_triplet("opencode 2.10.0"),
            Some("2.10.0".to_string())
        );
        assert_eq!(extract_version_triplet("opencode v2.5"), None);
        assert_eq!(extract_version_triplet(""), None);
    }

    #[test]
    fn ocm_check_reports_plugin_only_without_raw_spawn_error() {
        let check = ocm_plugin_only_check();
        assert!(!check.available);
        assert!(check.version_line.is_none());
        assert!(check.exit_code.is_none());
        assert!(
            check.detail.contains("plugin do OpenCode"),
            "{}",
            check.detail
        );
        assert!(
            !check.detail.contains("failed to start"),
            "{}",
            check.detail
        );
        assert!(
            check.detail.contains("CLI `ocm` não encontrado"),
            "{}",
            check.detail
        );
        let value = serde_json::to_value(&check).unwrap();
        assert_eq!(value["available"], false);
        assert!(value["detail"].as_str().unwrap().contains("plugin"));
    }

    #[test]
    fn opencode_install_pins_versions_and_recomputes_remaining_ttl() {
        assert_eq!(OPENCODE_CLI_VERSION, "2.5.1");
        assert_eq!(OPENCODE_MASTER_VERSION, "0.12.0");
        assert_eq!(OPENCODE_INSTALL_TTL_MS, 60_000);
        // Even after slow runtime probes (e.g. ~4 s), the remaining TTL stays
        // close to 60 s so the confirmation dialog does not expire instantly.
        let remaining_after_probes = remaining_install_approval_ms(10_000, 14_000);
        assert_eq!(remaining_after_probes, 56_000);
        assert!(remaining_after_probes > 50_000);
        assert_eq!(remaining_install_approval_ms(0, 0), 60_000);
        assert_eq!(
            OPENCODE_INSTALL_ARGS,
            &[
                "install",
                "-g",
                "@opencode/cli@2.5.1",
                "opencode-master@0.12.0"
            ][..]
        );
        assert_eq!(
            remaining_install_approval_ms(1_000, 1_500),
            OPENCODE_INSTALL_TTL_MS - 500
        );
        assert_eq!(
            remaining_install_approval_ms(1_000, 1_000 + OPENCODE_INSTALL_TTL_MS),
            0
        );
        assert_eq!(remaining_install_approval_ms(1_000, 9_999_999), 0);
        let executed = install_status_message("executed", Some(0));
        assert!(executed.contains("2.5.1"), "{executed}");
        assert!(executed.contains("0.12.0"), "{executed}");
    }

    #[test]
    fn opencode_install_approval_nonce_ttl_single_use_and_debug_redaction() {
        let ocm = OcmState::default();
        let now = 1_000u64;
        let decision = evaluate_install_approval(&ocm, None, now).unwrap();
        let token = match decision {
            InstallApprovalDecision::ApprovalRequired {
                nonce,
                expires_in_ms,
            } => {
                assert_eq!(expires_in_ms, OPENCODE_INSTALL_TTL_MS);
                assert_eq!(nonce.len(), 32);
                assert!(nonce.chars().all(|ch| ch.is_ascii_hexdigit()));
                nonce
            }
            other => panic!("expected approval required, got {other:?}"),
        };
        assert!(ocm.pending_install.lock().unwrap().is_some());

        // Wrong token fails and clears the pending nonce.
        let err = evaluate_install_approval(&ocm, Some("deadbeef"), now + 100).unwrap_err();
        assert!(err.contains("inválida ou expirada"), "{err}");
        assert!(ocm.pending_install.lock().unwrap().is_none());
        // Reusing the original token after the failed attempt is rejected.
        assert!(evaluate_install_approval(&ocm, Some(&token), now + 200).is_err());

        // Fresh request + matching token consumes the nonce (single use).
        let decision = evaluate_install_approval(&ocm, Some("   "), now + 300).unwrap();
        let token = match decision {
            InstallApprovalDecision::ApprovalRequired { nonce, .. } => nonce,
            other => panic!("blank token must request approval, got {other:?}"),
        };
        let approved = evaluate_install_approval(&ocm, Some(&token), now + 400).unwrap();
        assert!(matches!(approved, InstallApprovalDecision::Approved));
        assert!(ocm.pending_install.lock().unwrap().is_none());
        let replay = evaluate_install_approval(&ocm, Some(&token), now + 500).unwrap_err();
        assert!(replay.contains("inválida ou expirada"), "{replay}");

        // Expiry boundary: now <= expires_at_ms is accepted, +1 ms is rejected.
        let issued_at = now + 1_000;
        let token = match evaluate_install_approval(&ocm, None, issued_at).unwrap() {
            InstallApprovalDecision::ApprovalRequired { nonce, .. } => nonce,
            other => panic!("expected approval required, got {other:?}"),
        };
        assert!(evaluate_install_approval(
            &ocm,
            Some(&token),
            issued_at + OPENCODE_INSTALL_TTL_MS + 1
        )
        .is_err());
        let token = match evaluate_install_approval(&ocm, None, issued_at).unwrap() {
            InstallApprovalDecision::ApprovalRequired { nonce, .. } => nonce,
            other => panic!("expected approval required, got {other:?}"),
        };
        assert!(matches!(
            evaluate_install_approval(&ocm, Some(&token), issued_at + OPENCODE_INSTALL_TTL_MS)
                .unwrap(),
            InstallApprovalDecision::Approved
        ));

        let debug = format!(
            "{:?}",
            InstallApprovalDecision::ApprovalRequired {
                nonce: "super-secret-nonce-xyz".to_string(),
                expires_in_ms: 1000,
            }
        );
        assert!(!debug.contains("super-secret-nonce-xyz"), "{debug}");
        assert!(debug.contains("<redacted>"), "{debug}");
        assert_eq!(
            format!("{:?}", InstallApprovalDecision::Approved),
            "Approved"
        );
    }

    #[test]
    fn opencode_install_single_flight_cancel_and_outcome_mapping() {
        let ocm = Arc::new(OcmState::default());
        let registration = OpenCodeInstallRegistration::begin(ocm.clone()).unwrap();
        let cancel = registration.cancel_flag();
        assert!(!cancel.load(Ordering::SeqCst));
        let err = OpenCodeInstallRegistration::begin(ocm.clone())
            .err()
            .expect("concurrent install must be rejected");
        assert_eq!(err, "Já existe uma instalação em andamento.");
        cancel.store(true, Ordering::SeqCst);
        assert!(cancel.load(Ordering::SeqCst));
        drop(registration);
        let second = OpenCodeInstallRegistration::begin(ocm).unwrap();
        assert!(!second.cancel_flag().load(Ordering::SeqCst));
        drop(second);

        let state = AppState::default();
        let state_registration = OpenCodeInstallRegistration::begin(state.ocm.clone()).unwrap();
        cancel_opencode_install(&state);
        assert!(state_registration.cancel_flag().load(Ordering::SeqCst));
        drop(state_registration);

        let runtime = build_opencode_runtime_status(true, true, true, None, None);
        let executed = build_opencode_install_outcome(
            InstallProcessResult {
                exit_code: Some(0),
                stdout: format!(
                    "inicio sk-abcdef1234567890 {}",
                    "z".repeat(OPENCODE_INSTALL_MAX_OUTPUT_CHARS + 100)
                ),
                stderr: "Bearer supersecrettoken123".to_string(),
                cancelled: false,
                timed_out: false,
            },
            123,
            runtime.clone(),
        );
        assert_eq!(executed.status, "executed");
        assert_eq!(
            executed.message,
            "OpenCode 2.5.1 e OCM 0.12.0 instalados globalmente via npm. Reabra janelas do OpenCode já abertas, se houver."
        );
        assert!(executed.approval_token.is_none());
        assert!(executed.expires_in_ms.is_none());
        assert_eq!(executed.exit_code, Some(0));
        assert_eq!(executed.duration_ms, 123);
        assert!(!executed.stdout.contains("sk-abcdef1234567890"));
        assert!(executed.stdout.contains("sk-***"));
        assert!(executed.stdout.chars().count() <= OPENCODE_INSTALL_MAX_OUTPUT_CHARS);
        assert!(!executed.stderr.contains("supersecrettoken123"));
        assert!(executed.stderr.contains("Bearer ***"));

        let failed = build_opencode_install_outcome(
            InstallProcessResult {
                exit_code: Some(2),
                stdout: String::new(),
                stderr: "npm ERR!".to_string(),
                cancelled: false,
                timed_out: false,
            },
            10,
            runtime.clone(),
        );
        assert_eq!(failed.status, "failed");
        assert!(failed.message.contains("código 2"));
        assert_eq!(failed.exit_code, Some(2));

        let cancelled = build_opencode_install_outcome(
            InstallProcessResult {
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                cancelled: true,
                timed_out: true,
            },
            10,
            runtime.clone(),
        );
        assert_eq!(cancelled.status, "cancelled");
        assert_eq!(cancelled.message, "Instalação cancelada.");

        let timed_out = build_opencode_install_outcome(
            InstallProcessResult {
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                cancelled: false,
                timed_out: true,
            },
            10,
            runtime.clone(),
        );
        assert_eq!(timed_out.status, "timed_out");
        assert!(timed_out.message.contains("300 s"));
        assert_eq!(install_status(false, false, Some(0)), "executed");
        assert_eq!(install_status(false, false, None), "failed");

        let value = serde_json::to_value(&executed).unwrap();
        for key in [
            "status",
            "message",
            "approvalToken",
            "expiresInMs",
            "exitCode",
            "stdout",
            "stderr",
            "durationMs",
            "runtime",
        ] {
            assert!(value.get(key).is_some(), "missing key {key}");
        }
        assert!(value.get("approval_token").is_none());
        assert_eq!(value["runtime"]["npmAvailable"], true);

        let pending = OpenCodeInstallOutcome {
            status: "approval_required".to_string(),
            message: "Confirme para instalar OpenCode 2.5.1 e OCM 0.12.0 globalmente via npm."
                .to_string(),
            approval_token: Some("super-secret-approval-token".to_string()),
            expires_in_ms: Some(OPENCODE_INSTALL_TTL_MS),
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            duration_ms: 0,
            runtime,
        };
        let debug = format!("{pending:?}");
        assert!(!debug.contains("super-secret-approval-token"), "{debug}");
        assert!(debug.contains("<redacted>"), "{debug}");
        assert_eq!(pending.status, "approval_required");
        assert_eq!(pending.expires_in_ms, Some(OPENCODE_INSTALL_TTL_MS));
    }

    #[test]
    fn agent_permissions_normalize_dedupe_and_drop_invalid() {
        let raw = AgentPermissions {
            allowed_monitor: Some("  monitor-1  ".to_string()),
            allowed_targets: vec![
                AllowedTarget {
                    process_name: "  Code.EXE ".to_string(),
                    title: Some("  Projeto ".to_string()),
                },
                AllowedTarget {
                    process_name: "code.exe".to_string(),
                    title: Some("projeto".to_string()),
                },
                AllowedTarget {
                    process_name: "chrome.exe".to_string(),
                    title: Some("   ".to_string()),
                },
                AllowedTarget {
                    process_name: "   ".to_string(),
                    title: None,
                },
            ],
            allow_all_apps: false,
        };
        let normalized = normalize_agent_permissions_strict(&raw).unwrap();
        assert_eq!(normalized.allowed_monitor.as_deref(), Some("monitor-1"));
        assert!(!normalized.allow_all_apps);
        assert_eq!(
            normalized.allowed_targets,
            vec![
                AllowedTarget {
                    process_name: "code.exe".to_string(),
                    title: Some("Projeto".to_string()),
                },
                AllowedTarget {
                    process_name: "chrome.exe".to_string(),
                    title: None,
                },
            ]
        );
        assert_eq!(
            normalize_agent_permissions_strict(&AgentPermissions {
                allowed_monitor: Some("   ".to_string()),
                allowed_targets: vec![],
                allow_all_apps: true,
            })
            .unwrap(),
            AgentPermissions::default()
        );
        // Allow-all clears/normalizes valid target lists; strict validation
        // still rejects invalid entries.
        let allow_all = normalize_agent_permissions_strict(&AgentPermissions {
            allowed_monitor: Some("monitor-1".to_string()),
            allowed_targets: vec![AllowedTarget {
                process_name: "Code.EXE".to_string(),
                title: Some("Projeto".to_string()),
            }],
            allow_all_apps: true,
        })
        .unwrap();
        assert!(allow_all.allow_all_apps);
        assert!(allow_all.allowed_targets.is_empty());
        assert_eq!(allow_all.allowed_monitor.as_deref(), Some("monitor-1"));
        assert!(normalize_agent_permissions_strict(&AgentPermissions {
            allowed_monitor: None,
            allowed_targets: vec![AllowedTarget {
                process_name: "bad name".to_string(),
                title: None,
            }],
            allow_all_apps: true,
        })
        .is_err());

        for bad in [
            AgentPermissions {
                allowed_monitor: Some("bad\nmonitor".to_string()),
                allowed_targets: vec![],
                allow_all_apps: false,
            },
            AgentPermissions {
                allowed_monitor: Some("m".repeat(MAX_ALLOWED_MONITOR_CHARS + 1)),
                allowed_targets: vec![],
                allow_all_apps: false,
            },
            AgentPermissions {
                allowed_monitor: None,
                allowed_targets: vec![AllowedTarget {
                    process_name: "bad name".to_string(),
                    title: None,
                }],
                allow_all_apps: false,
            },
            AgentPermissions {
                allowed_monitor: None,
                allowed_targets: vec![AllowedTarget {
                    process_name: "C:\\app.exe".to_string(),
                    title: None,
                }],
                allow_all_apps: false,
            },
            AgentPermissions {
                allowed_monitor: None,
                allowed_targets: vec![AllowedTarget {
                    process_name: "p".repeat(MAX_ALLOWED_PROCESS_CHARS + 1),
                    title: None,
                }],
                allow_all_apps: false,
            },
            AgentPermissions {
                allowed_monitor: None,
                allowed_targets: vec![AllowedTarget {
                    process_name: "code.exe".to_string(),
                    title: Some("bad\u{1}title".to_string()),
                }],
                allow_all_apps: false,
            },
            AgentPermissions {
                allowed_monitor: None,
                allowed_targets: vec![AllowedTarget {
                    process_name: "code.exe".to_string(),
                    title: Some("t".repeat(MAX_ALLOWED_TITLE_CHARS + 1)),
                }],
                allow_all_apps: false,
            },
        ] {
            assert!(
                normalize_agent_permissions_strict(&bad).is_err(),
                "expected error for {bad:?}"
            );
        }
        let too_many = AgentPermissions {
            allowed_monitor: None,
            allowed_targets: (0..=MAX_ALLOWED_TARGETS)
                .map(|index| AllowedTarget {
                    process_name: format!("app{index}.exe"),
                    title: None,
                })
                .collect(),
            allow_all_apps: false,
        };
        assert!(normalize_agent_permissions_strict(&too_many).is_err());

        // Lenient normalization drops invalid entries and keeps valid ones.
        let lenient = normalize_agent_permissions_lenient(&AgentPermissions {
            allowed_monitor: Some("bad\nmonitor".to_string()),
            allowed_targets: vec![
                AllowedTarget {
                    process_name: "Code.EXE".to_string(),
                    title: Some("  Projeto ".to_string()),
                },
                AllowedTarget {
                    process_name: "bad name".to_string(),
                    title: None,
                },
                AllowedTarget {
                    process_name: "bad\nname".to_string(),
                    title: None,
                },
                AllowedTarget {
                    process_name: "code.exe".to_string(),
                    title: Some("projeto".to_string()),
                },
                AllowedTarget {
                    process_name: "ok.exe".to_string(),
                    title: Some("".to_string()),
                },
            ],
            allow_all_apps: false,
        });
        assert!(lenient.allowed_monitor.is_none());
        assert!(!lenient.allow_all_apps);
        assert_eq!(
            lenient.allowed_targets,
            vec![
                AllowedTarget {
                    process_name: "code.exe".to_string(),
                    title: Some("Projeto".to_string()),
                },
                AllowedTarget {
                    process_name: "ok.exe".to_string(),
                    title: None,
                },
            ]
        );
    }

    #[test]
    fn agent_permissions_load_save_roundtrip_and_backcompat() {
        let dir = std::env::temp_dir().join(format!(
            "mda-permissions-test-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");

        std::fs::write(
            &path,
            r#"{
                "excludedProcesses": ["notepad.exe"],
                "autoReplan": true,
                "permissions": {
                    "allowedMonitor": "  primary  ",
                    "allowedTargets": [
                        {"processName": "Code.EXE", "title": "  Projeto  "},
                        {"processName": "bad name", "title": null},
                        {"processName": "bad\nname"},
                        {"processName": "ok.exe"},
                        {"processName": "OK.EXE", "title": ""}
                    ]
                }
            }"#,
        )
        .unwrap();
        let loaded = load_settings_from_path(&path);
        assert_eq!(
            loaded.permissions.allowed_monitor.as_deref(),
            Some("primary")
        );
        assert_eq!(
            loaded.permissions.allowed_targets,
            vec![
                AllowedTarget {
                    process_name: "code.exe".to_string(),
                    title: Some("Projeto".to_string()),
                },
                AllowedTarget {
                    process_name: "ok.exe".to_string(),
                    title: None,
                },
            ]
        );
        assert!(
            !loaded.permissions.allow_all_apps,
            "legacy non-empty allowedTargets must infer selected mode"
        );
        assert!(loaded.auto_replan);

        // Persisted settings keep the normalized permissions after a save.
        save_settings_to_path(&path, &loaded).unwrap();
        let saved_text = std::fs::read_to_string(&path).unwrap();
        let saved_json: Value = serde_json::from_str(&saved_text).unwrap();
        assert_eq!(saved_json["permissions"]["allowAllApps"], false);
        let reloaded = load_settings_from_path(&path);
        assert_eq!(reloaded.permissions, loaded.permissions);

        // Explicit allow-all roundtrips with empty targets and persists the flag.
        let allow_all = PersistedSettings {
            excluded_processes: vec!["notepad.exe".to_string()],
            auto_replan: true,
            onboarding_completed: true,
            permissions: AgentPermissions {
                allowed_monitor: Some("primary".to_string()),
                allowed_targets: vec![AllowedTarget {
                    process_name: "ignored.exe".to_string(),
                    title: None,
                }],
                allow_all_apps: true,
            },
            voice: VoiceSettings::default(),
        };
        save_settings_to_path(&path, &allow_all).unwrap();
        let loaded_allow_all = load_settings_from_path(&path);
        assert!(!loaded_allow_all.permissions.allow_all_apps);
        assert_eq!(
            loaded_allow_all.permissions.allowed_targets,
            vec![AllowedTarget {
                process_name: "ignored.exe".to_string(),
                title: None,
            }],
            "persisted legacy-shaped allow-all+targets is inferred to selected on load"
        );
        let normalized_allow_all = PersistedSettings {
            permissions: normalize_agent_permissions_strict(&AgentPermissions {
                allowed_monitor: Some("primary".to_string()),
                allowed_targets: vec![AllowedTarget {
                    process_name: "ignored.exe".to_string(),
                    title: None,
                }],
                allow_all_apps: true,
            })
            .unwrap(),
            ..allow_all
        };
        save_settings_to_path(&path, &normalized_allow_all).unwrap();
        let saved_text = std::fs::read_to_string(&path).unwrap();
        let saved_json: Value = serde_json::from_str(&saved_text).unwrap();
        assert_eq!(saved_json["permissions"]["allowAllApps"], true);
        assert_eq!(
            saved_json["permissions"]["allowedTargets"],
            serde_json::json!([])
        );
        let reloaded_allow_all = load_settings_from_path(&path);
        assert_eq!(
            reloaded_allow_all.permissions,
            normalized_allow_all.permissions
        );

        // Legacy JSON with empty/absent targets defaults to allow-all.
        std::fs::write(
            &path,
            r#"{"permissions":{"allowedTargets":[]},"excludedProcesses":["ok.exe"]}"#,
        )
        .unwrap();
        let legacy_empty_targets = load_settings_from_path(&path);
        assert!(legacy_empty_targets.permissions.allow_all_apps);
        assert!(legacy_empty_targets.permissions.allowed_targets.is_empty());
        std::fs::write(
            &path,
            r#"{"permissions":{"allowAllApps":false,"allowedTargets":[]}}"#,
        )
        .unwrap();
        let explicit_selected_empty = load_settings_from_path(&path);
        assert!(!explicit_selected_empty.permissions.allow_all_apps);
        assert!(explicit_selected_empty
            .permissions
            .allowed_targets
            .is_empty());

        // Legacy JSON without `permissions` defaults to no restrictions.
        std::fs::write(&path, r#"{"excludedProcesses":["ok.exe"]}"#).unwrap();
        let legacy = load_settings_from_path(&path);
        assert_eq!(legacy.permissions, AgentPermissions::default());
        assert!(legacy.permissions.allow_all_apps);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn permissions_match_process_title_monitor_and_capture_monitor() {
        let unrestricted = AgentPermissions::default();
        assert!(permissions_allow_target("notepad.exe", "Doc", &unrestricted).is_ok());

        let perms = AgentPermissions {
            allowed_monitor: Some("primary".to_string()),
            allowed_targets: vec![
                AllowedTarget {
                    process_name: "code.exe".to_string(),
                    title: Some("Projeto".to_string()),
                },
                AllowedTarget {
                    process_name: "notepad.exe".to_string(),
                    title: None,
                },
            ],
            allow_all_apps: false,
        };
        assert!(permissions_allow_target("CODE.EXE", "  projeto ", &perms).is_ok());
        assert!(permissions_allow_target("notepad.exe", "Qualquer", &perms).is_ok());
        let wrong_title = permissions_allow_target("code.exe", "Outro", &perms).unwrap_err();
        assert!(
            wrong_title.contains("Configuração › Permissões"),
            "{wrong_title}"
        );
        assert!(permissions_allow_target("code.exe", "", &perms).is_err());
        let wrong_process = permissions_allow_target("chrome.exe", "Projeto", &perms).unwrap_err();
        assert!(
            wrong_process.contains("não está nas permissões"),
            "{wrong_process}"
        );
        assert!(permissions_allow_target("", "Projeto", &perms).is_err());

        let monitors = vec![
            test_monitor("left", -1920, 0, 1920, 1080, false),
            test_monitor("primary", 0, 0, 1920, 1080, true),
        ];
        assert!(permissions_allow_monitor(&perms, Some((100, 100, 900, 700)), &monitors).is_ok());
        let disallowed =
            permissions_allow_monitor(&perms, Some((-1500, 100, -300, 700)), &monitors)
                .unwrap_err();
        assert!(disallowed.contains("tela não permitida"), "{disallowed}");
        assert!(permissions_allow_monitor(&perms, None, &monitors).is_err());
        let no_monitors =
            permissions_allow_monitor(&perms, Some((100, 100, 900, 700)), &[]).unwrap_err();
        assert!(
            no_monitors.contains("Não foi possível verificar"),
            "{no_monitors}"
        );
        assert!(permissions_allow_monitor(&unrestricted, None, &[]).is_ok());

        // ensure_target_permitted_with only touches monitors when restricted.
        let code = ExternalTarget::for_test_with_process(1, 42, "Projeto", "code.exe");
        let chrome = ExternalTarget::for_test_with_process(1, 42, "Projeto", "chrome.exe");
        let target_only = AgentPermissions {
            allowed_monitor: None,
            allowed_targets: perms.allowed_targets.clone(),
            allow_all_apps: false,
        };
        assert!(ensure_target_permitted_with(&target_only, &code).is_ok());
        assert!(ensure_target_permitted_with(&target_only, &chrome).is_err());
        // Selected mode with an empty selection denies every target.
        let selected_empty = AgentPermissions {
            allowed_monitor: None,
            allowed_targets: vec![],
            allow_all_apps: false,
        };
        let empty_err = ensure_target_permitted_with(&selected_empty, &code).unwrap_err();
        assert!(empty_err.contains("Nenhum app permitido"), "{empty_err}");
        assert!(
            empty_err.contains("Configuração › Permissões"),
            "{empty_err}"
        );
        assert!(
            permissions_allow_target("code.exe", "Projeto", &selected_empty)
                .unwrap_err()
                .contains("Nenhum app permitido")
        );
        // Allow-all permits arbitrary apps and ignores targets, while the
        // monitor restriction still applies independently.
        let allow_all = AgentPermissions {
            allowed_monitor: Some("left".to_string()),
            allowed_targets: vec![],
            allow_all_apps: true,
        };
        assert!(permissions_allow_target("anything.exe", "Qualquer", &allow_all).is_ok());
        assert!(
            permissions_allow_monitor(&allow_all, Some((-1500, 100, -300, 700)), &monitors).is_ok()
        );
        let allow_all_blocked_monitor =
            permissions_allow_monitor(&allow_all, Some((100, 100, 900, 700)), &monitors)
                .unwrap_err();
        assert!(
            allow_all_blocked_monitor.contains("tela não permitida"),
            "{allow_all_blocked_monitor}"
        );

        assert_eq!(apply_allowed_monitor(None, None).unwrap(), None);
        assert_eq!(
            apply_allowed_monitor(Some("  m  "), None).unwrap(),
            Some("m".to_string())
        );
        assert_eq!(
            apply_allowed_monitor(None, Some(" allowed ")).unwrap(),
            Some("allowed".to_string())
        );
        assert_eq!(
            apply_allowed_monitor(Some("allowed"), Some("allowed")).unwrap(),
            Some("allowed".to_string())
        );
        let mismatch = apply_allowed_monitor(Some("other"), Some("allowed")).unwrap_err();
        assert!(mismatch.contains("tela não permitida"), "{mismatch}");

        let primary = PlanMonitor::from_info(&monitors[1]);
        let left = PlanMonitor::from_info(&monitors[0]);
        assert_eq!(
            enforce_allowed_plan_monitor(Some(primary.clone()), &monitors, true, &perms).unwrap(),
            Some(primary.clone())
        );
        assert!(enforce_allowed_plan_monitor(Some(left.clone()), &monitors, true, &perms).is_err());
        // No target: default to the allowed monitor instead of the primary.
        let left_perms = AgentPermissions {
            allowed_monitor: Some("left".to_string()),
            allowed_targets: vec![],
            allow_all_apps: true,
        };
        assert_eq!(
            enforce_allowed_plan_monitor(Some(primary.clone()), &monitors, false, &left_perms)
                .unwrap(),
            Some(left.clone())
        );
        assert!(
            enforce_allowed_plan_monitor(Some(primary), &monitors, false, &{
                AgentPermissions {
                    allowed_monitor: Some("gone".to_string()),
                    allowed_targets: vec![],
                    allow_all_apps: true,
                }
            })
            .is_err()
        );
        assert_eq!(
            enforce_allowed_plan_monitor(Some(left), &monitors, true, &unrestricted).unwrap(),
            Some(PlanMonitor::from_info(&monitors[0]))
        );
    }

    #[test]
    fn permissions_gate_observe_capture_and_perception_helpers() {
        let code = ExternalTarget::for_test_with_process(1, 42, "Projeto", "code.exe");
        let chrome = ExternalTarget::for_test_with_process(1, 42, "Projeto", "chrome.exe");
        let restricted = AgentPermissions {
            allowed_monitor: None,
            allowed_targets: vec![AllowedTarget {
                process_name: "code.exe".to_string(),
                title: Some("Projeto".to_string()),
            }],
            allow_all_apps: false,
        };
        let checker = |permissions: &AgentPermissions, target: &ExternalTarget| {
            permissions_allow_target(
                target.process_name().unwrap_or(""),
                target.title(),
                permissions,
            )
            .is_ok()
        };
        let unrestricted = AgentPermissions::default();
        let selected_empty = AgentPermissions {
            allow_all_apps: false,
            ..AgentPermissions::default()
        };
        assert!(
            observation_blocked_by_permissions(&selected_empty, Some(&code), &[], checker),
            "selected mode with empty allow-list must block observation"
        );
        assert!(!observation_blocked_by_permissions(
            &unrestricted,
            Some(&chrome),
            &[&code],
            checker
        ));
        assert!(observation_blocked_by_permissions(
            &restricted,
            None,
            &[],
            checker
        ));
        assert!(!observation_blocked_by_permissions(
            &restricted,
            Some(&code),
            &[&code],
            checker
        ));
        assert!(observation_blocked_by_permissions(
            &restricted,
            Some(&code),
            &[&chrome],
            checker
        ));
        assert!(observation_blocked_by_permissions(
            &restricted,
            Some(&chrome),
            &[&code],
            checker
        ));
        let monitor_only = AgentPermissions {
            allowed_monitor: Some("m1".to_string()),
            allowed_targets: vec![],
            allow_all_apps: true,
        };
        assert!(observation_blocked_by_permissions(
            &monitor_only,
            None,
            &[],
            checker
        ));
        assert!(!observation_blocked_by_permissions(
            &monitor_only,
            Some(&chrome),
            &[],
            checker
        ));

        assert!(capture_target_gate(&unrestricted, None).is_ok());
        assert!(capture_target_gate(&restricted, None).is_err());
        let selected_empty_err = capture_target_gate(&selected_empty, Some(&code)).unwrap_err();
        assert!(
            selected_empty_err.contains("Nenhum app permitido"),
            "{selected_empty_err}"
        );
        let err = capture_target_gate(&restricted, Some(&chrome)).unwrap_err();
        assert!(err.contains("permissões do agente"), "{err}");
        assert!(err.contains("Configuração › Permissões"), "{err}");
        assert!(capture_target_gate(&restricted, Some(&code)).is_ok());

        assert!(perception_frame_permitted(&unrestricted, "m2", None).is_ok());
        assert!(perception_frame_permitted(&selected_empty, "m2", Some(&code)).is_err());
        assert!(perception_frame_permitted(&monitor_only, "m1", None).is_ok());
        assert!(perception_frame_permitted(&monitor_only, "m2", None).is_err());
        assert!(perception_frame_permitted(&restricted, "m2", None).is_err());
        assert!(perception_frame_permitted(&restricted, "m2", Some(&chrome)).is_err());
        assert!(perception_frame_permitted(&restricted, "m2", Some(&code)).is_ok());
    }

    #[test]
    fn agent_targets_and_permissions_serialize_camel_case() {
        let permissions = AgentPermissions {
            allowed_monitor: Some("primary".to_string()),
            allowed_targets: vec![AllowedTarget {
                process_name: "code.exe".to_string(),
                title: Some("Projeto".to_string()),
            }],
            allow_all_apps: false,
        };
        let value = serde_json::to_value(&permissions).unwrap();
        assert_eq!(value["allowedMonitor"], "primary");
        assert_eq!(value["allowedTargets"][0]["processName"], "code.exe");
        assert_eq!(value["allowedTargets"][0]["title"], "Projeto");
        assert_eq!(value["allowAllApps"], false);
        assert!(value.get("allowed_monitor").is_none());
        assert!(value.get("allow_all_apps").is_none());

        // Missing legacy field defaults to allow-all; legacy targets infer selected.
        let legacy_empty: AgentPermissions =
            serde_json::from_str(r#"{"allowedTargets":[]}"#).unwrap();
        assert!(legacy_empty.allow_all_apps);
        let legacy_targets: AgentPermissions =
            serde_json::from_str(r#"{"allowedTargets":[{"processName":"code.exe"}]}"#).unwrap();
        assert!(legacy_targets.allow_all_apps);
        let normalized_legacy = normalize_agent_permissions_lenient(&legacy_targets);
        assert!(!normalized_legacy.allow_all_apps);
        assert_eq!(normalized_legacy.allowed_targets.len(), 1);
        let explicit_allow_all: AgentPermissions =
            serde_json::from_str(r#"{"allowAllApps":true,"allowedTargets":[]}"#).unwrap();
        assert!(explicit_allow_all.allow_all_apps);
        let explicit_selected: AgentPermissions =
            serde_json::from_str(r#"{"allowAllApps":false,"allowedTargets":[]}"#).unwrap();
        assert!(!explicit_selected.allow_all_apps);

        let monitor = AgentMonitor {
            id: "primary".to_string(),
            name: "Tela 1".to_string(),
            width: 1920,
            height: 1080,
            primary: true,
        };
        let monitor_value = serde_json::to_value(&monitor).unwrap();
        assert_eq!(monitor_value["id"], "primary");
        assert_eq!(monitor_value["name"], "Tela 1");
        assert_eq!(monitor_value["width"], 1920);
        assert_eq!(monitor_value["height"], 1080);
        assert_eq!(monitor_value["primary"], true);

        let targets = AgentTargets {
            monitors: vec![monitor],
            windows: vec![VisibleWindow {
                id: "win:1:abc".to_string(),
                title: "Doc".to_string(),
                process_name: "msedge.exe".to_string(),
                pid: 1,
                browser: true,
            }],
            permissions,
        };
        let targets_value = serde_json::to_value(&targets).unwrap();
        assert_eq!(targets_value["windows"][0]["processName"], "msedge.exe");
        assert_eq!(targets_value["windows"][0]["browser"], true);
        assert!(targets_value["permissions"]["allowedMonitor"].is_string());
        assert!(targets_value["monitors"].is_array());
    }

    #[test]
    fn mcp_config_merge_preserves_existing_and_adds_multidive() {
        let url = "http://127.0.0.1:8765/mcp";
        let token = "tok_abcdef1234567890_XYZ";
        let preset = build_ocm_mcp_preset(url, token).expect("valid preset");

        let fresh =
            merge_mcp_config_content(None, &preset.config_json).expect("fresh merge parses");
        let parsed: Value = serde_json::from_str(&fresh).unwrap();
        assert_eq!(parsed["mcp"]["multidive"]["url"], url);
        assert_eq!(
            parsed["mcp"]["multidive"]["headers"]["Authorization"],
            format!("Bearer {token}")
        );
        let blank = merge_mcp_config_content(Some("   "), &preset.config_json).expect("blank");
        let blank_parsed: Value = serde_json::from_str(&blank).unwrap();
        assert_eq!(blank_parsed["mcp"]["multidive"]["url"], url);

        let existing = r#"{
            "theme": "dark",
            "model": "custom",
            "mcp": {
                "other": {"type": "remote", "url": "http://127.0.0.1:9999/mcp"},
                "multidive": {"type": "remote", "url": "http://127.0.0.1:1/mcp", "enabled": false}
            }
        }"#;
        let merged = merge_mcp_config_content(Some(existing), &preset.config_json).expect("merged");
        let merged_value: Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(merged_value["theme"], "dark");
        assert_eq!(merged_value["model"], "custom");
        assert_eq!(
            merged_value["mcp"]["other"]["url"],
            "http://127.0.0.1:9999/mcp"
        );
        assert_eq!(merged_value["mcp"]["multidive"]["url"], url);
        assert_eq!(merged_value["mcp"]["multidive"]["enabled"], true);
        assert_eq!(
            merged_value["mcp"]["multidive"]["headers"]["Authorization"],
            format!("Bearer {token}")
        );

        // Existing JSON without an `mcp` object gets one added.
        let no_mcp = merge_mcp_config_content(Some(r#"{"theme":"light"}"#), &preset.config_json)
            .expect("merged without mcp");
        let no_mcp_value: Value = serde_json::from_str(&no_mcp).unwrap();
        assert_eq!(no_mcp_value["theme"], "light");
        assert_eq!(no_mcp_value["mcp"]["multidive"]["url"], url);

        assert!(merge_mcp_config_content(Some("not json"), &preset.config_json).is_err());
        assert!(merge_mcp_config_content(Some("[]"), &preset.config_json).is_err());
        assert!(merge_mcp_config_content(Some(r#"{"mcp":"bad"}"#), &preset.config_json).is_err());
        assert!(merge_mcp_config_content(Some("{}"), "not json").is_err());
        assert!(merge_mcp_config_content(Some("{}"), r#"{"mcp":{"other":{}}}"#).is_err());
    }

    #[test]
    fn opencode_native_command_wires_mcp_config_env_without_argv_leak() {
        let dir = std::env::temp_dir();
        let config = r#"{"mcp":{"multidive":{"type":"remote","url":"http://127.0.0.1:8765/mcp","headers":{"Authorization":"Bearer tok_secret_value_123456"}}}}"#;
        let command =
            build_opencode_native_command(Path::new("opencode"), &dir, "/plan algo", Some(config));
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, vec!["run".to_string(), "/plan algo".to_string()]);
        assert_eq!(command.get_program(), "opencode");
        let envs: Vec<(String, Option<String>)> = command
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.map(|value| value.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert!(envs.iter().any(|(key, value)| {
            key == "OPENCODE_CONFIG_CONTENT" && value.as_deref() == Some(config)
        }));

        let without =
            build_opencode_native_command(Path::new("opencode"), &dir, "/plan algo", None);
        assert!(!without
            .get_envs()
            .any(|(key, _)| key == "OPENCODE_CONFIG_CONTENT"));
        assert!(without
            .get_args()
            .all(|arg| !arg.to_string_lossy().contains("tok_secret_value_123456")));
    }

    #[test]
    fn dry_run_capture_gate_rejects_restricted_permissions_without_target() {
        let restricted = AgentPermissions {
            allowed_monitor: None,
            allowed_targets: vec![AllowedTarget {
                process_name: "code.exe".to_string(),
                title: Some("Projeto".to_string()),
            }],
            allow_all_apps: false,
        };
        let err = capture_target_gate(&restricted, None)
            .expect_err("restricted allowed_targets with no target must fail closed");
        assert!(err.contains("permissões do agente"), "{err}");
        assert!(err.contains("Configuração › Permissões"), "{err}");
        let selected_empty = AgentPermissions {
            allow_all_apps: false,
            ..AgentPermissions::default()
        };
        let empty_err = capture_target_gate(&selected_empty, None)
            .expect_err("selected mode with empty targets must fail closed");
        assert!(empty_err.contains("Nenhum app permitido"), "{empty_err}");
        // Monitor-only restrictions are handled by enforce_allowed_plan_monitor.
        let monitor_only = AgentPermissions {
            allowed_monitor: Some("m1".to_string()),
            allowed_targets: vec![],
            allow_all_apps: true,
        };
        assert!(capture_target_gate(&monitor_only, None).is_ok());
        assert!(capture_target_gate(&AgentPermissions::default(), None).is_ok());
        assert!(
            permissions_allow_target("code.exe", "Projeto", &AgentPermissions::default()).is_ok()
        );
    }

    #[test]
    fn opencode_native_screen_context_filters_targets_by_permissions() {
        let code = ExternalTarget::for_test_with_process(1, 42, "Projeto", "code.exe");
        let chrome = ExternalTarget::for_test_with_process(1, 42, "Projeto", "chrome.exe");
        let restricted = AgentPermissions {
            allowed_monitor: None,
            allowed_targets: vec![AllowedTarget {
                process_name: "code.exe".to_string(),
                title: Some("Projeto".to_string()),
            }],
            allow_all_apps: false,
        };
        let checker = |permissions: &AgentPermissions, target: &ExternalTarget| {
            permissions_allow_target(
                target.process_name().unwrap_or(""),
                target.title(),
                permissions,
            )
            .is_ok()
        };

        let (target, omitted) = select_screen_context_target(
            &restricted,
            Some(chrome.clone()),
            Some(chrome.clone()),
            checker,
        );
        assert!(target.is_none());
        assert!(omitted, "no permitted target must omit screen context");

        let (target, omitted) = select_screen_context_target(
            &restricted,
            Some(chrome.clone()),
            Some(code.clone()),
            checker,
        );
        assert_eq!(
            target.as_ref().and_then(|target| target.process_name()),
            Some("code.exe")
        );
        assert!(!omitted);

        let (target, omitted) =
            select_screen_context_target(&restricted, Some(code.clone()), None, checker);
        assert_eq!(
            target.as_ref().and_then(|target| target.process_name()),
            Some("code.exe")
        );
        assert!(!omitted);

        let (target, omitted) =
            select_screen_context_target(&AgentPermissions::default(), None, Some(chrome), checker);
        assert!(target.is_some());
        assert!(!omitted);
        let (target, omitted) =
            select_screen_context_target(&AgentPermissions::default(), None, None, checker);
        assert!(target.is_none());
        assert!(
            !omitted,
            "unrestricted with no target is not a permission block"
        );
    }

    #[test]
    fn voice_cancel_epoch_tracks_global_stop_and_engine_startup_abort() {
        let voice = VoiceState::default();
        assert_eq!(voice_capture_cancel_epoch(&voice), 0);
        assert!(!voice_engine_start_should_abort(&voice, Some(0), false));
        assert!(voice_engine_start_should_abort(&voice, Some(0), true));
        assert!(!voice_engine_start_should_abort(&voice, None, false));
        assert_eq!(bump_voice_capture_cancel_epoch(&voice), 1);
        assert_eq!(voice_capture_cancel_epoch(&voice), 1);
        assert!(voice_engine_start_should_abort(&voice, Some(0), false));
        assert!(!voice_engine_start_should_abort(&voice, Some(1), false));
        assert!(voice.capture_epoch_changed(0));
        assert!(!voice.capture_epoch_changed(1));
    }

    #[test]
    fn voice_capture_registration_decision_aborts_on_stale_epoch_or_private() {
        assert_eq!(
            voice_capture_registration_decision(Some(0), 0, false),
            Ok(())
        );
        assert_eq!(voice_capture_registration_decision(None, 0, false), Ok(()));
        assert_eq!(
            voice_capture_registration_decision(Some(0), 1, false),
            Err(VOICE_CAPTURE_CANCELLED_ERROR)
        );
        assert_eq!(
            voice_capture_registration_decision(Some(1), 1, true),
            Err(VOICE_PRIVATE_ERROR)
        );
        assert_eq!(
            voice_capture_registration_decision(Some(0), 1, true),
            Err(VOICE_CAPTURE_CANCELLED_ERROR)
        );
        assert_eq!(
            voice_capture_registration_decision(None, 0, true),
            Err(VOICE_PRIVATE_ERROR)
        );
    }

    #[test]
    fn voice_settings_change_helpers_interrupt_capture_and_stop_engine() {
        let api_base = VoiceSettings {
            mode: "api".to_string(),
            offline_model: "base".to_string(),
            partial_enabled: false,
        };
        let api_base_partial = VoiceSettings {
            partial_enabled: true,
            ..api_base.clone()
        };
        let offline_base = VoiceSettings {
            mode: "offline".to_string(),
            offline_model: "base".to_string(),
            partial_enabled: false,
        };
        let offline_small = VoiceSettings {
            offline_model: "small".to_string(),
            ..offline_base.clone()
        };

        assert!(!voice_settings_interrupts_capture(
            &api_base,
            &api_base_partial
        ));
        assert!(voice_settings_stops_engine(&api_base, &api_base_partial));

        assert!(voice_settings_interrupts_capture(&api_base, &offline_base));
        assert!(!voice_settings_stops_engine(&api_base, &offline_base));

        assert!(voice_settings_interrupts_capture(
            &offline_base,
            &offline_small
        ));
        assert!(voice_settings_stops_engine(&offline_base, &offline_small));

        assert!(voice_settings_interrupts_capture(&offline_base, &api_base));
        assert!(voice_settings_stops_engine(&offline_base, &api_base));
    }

    #[test]
    fn voice_cancel_progress_never_reports_a_full_bar() {
        assert_eq!(
            voice_cancel_progress(100, 100),
            (100, 100, 99, "Download cancelado.")
        );
        assert_eq!(
            voice_cancel_progress(0, 0),
            (0, 0, 0, "Download cancelado.")
        );
        assert_eq!(
            voice_cancel_progress(5, 100),
            (5, 100, 5, "Download cancelado.")
        );
        assert_eq!(voice_cancel_progress(1, 0).2, 0);
        for (downloaded, total) in [(0, 1), (1, 1), (50, 100), (999, 1000)] {
            let (_, _, percent, message) = voice_cancel_progress(downloaded, total);
            assert!(percent < 100, "cancel must not show 100%");
            assert_eq!(message, "Download cancelado.");
        }
    }

    #[test]
    fn voice_partial_emit_helper_requires_current_owner_state() {
        let partial = VoicePartialShared::new();
        assert!(voice_partial_emit_allowed(
            &partial, false, false, true, true
        ));
        assert!(!voice_partial_emit_allowed(
            &partial, true, false, true, true
        ));
        assert!(!voice_partial_emit_allowed(
            &partial, false, true, true, true
        ));
        assert!(!voice_partial_emit_allowed(
            &partial, false, false, false, true
        ));
        assert!(!voice_partial_emit_allowed(
            &partial, false, false, true, false
        ));
        voice_partial_stop(&partial);
        assert!(!voice_partial_emit_allowed(
            &partial, false, false, true, true
        ));
    }

    #[test]
    fn whisper_engine_integrity_helpers_and_probe_parser() {
        assert_eq!(WHISPER_ENGINE_EXPECTED_BYTES, 9_168_428);
        assert_eq!(WHISPER_ENGINE_SHA256.len(), 64);
        assert!(WHISPER_ENGINE_SHA256
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit()));

        let base = Path::new(r"C:\voice");
        let tmp = whisper_engine_tmp_dir_in(base, "0123456789abcdef");
        assert_eq!(tmp, base.join("engine.tmp-0123456789abcdef"));
        assert_eq!(tmp.parent(), Some(base));
        assert_eq!(
            whisper_inference_path_from_bytes(&[0x0a, 0x1b, 0x2c, 0x3d, 0x4e, 0x5f, 0x60, 0x71]),
            "/inference-0a1b2c3d4e5f6071"
        );
        for _ in 0..4 {
            let path = random_whisper_inference_path().expect("random inference path");
            assert!(path.starts_with("/inference-"));
            assert_eq!(path.len(), "/inference-".len() + 16);
            assert!(path["/inference-".len()..]
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit()));
        }

        let spaced: Vec<String> = WHISPER_ENGINE_SHA256
            .as_bytes()
            .chunks(2)
            .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
            .collect();
        let certutil_output = format!(
            "SHA256 hash of file C:\\voice\\whisper-engine.zip:\r\n  {}  \r\nCertUtil: -hashfile command completed successfully.\r\n",
            spaced.join(" ")
        );
        assert_eq!(
            parse_certutil_sha256(&certutil_output).as_deref(),
            Some(WHISPER_ENGINE_SHA256)
        );
        let upper = WHISPER_ENGINE_SHA256.to_ascii_uppercase();
        assert_eq!(
            parse_certutil_sha256(&format!("header\r\n{upper}\r\n")).as_deref(),
            Some(WHISPER_ENGINE_SHA256)
        );
        assert!(parse_certutil_sha256("SHA256 hash:\r\nshort\r\n").is_none());
        assert!(parse_certutil_sha256("not hex 1234").is_none());

        assert!(whisper_http_probe_ok(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n"
        ));
        assert!(whisper_http_probe_ok(b"HTTP/1.0 200 OK\r\n\r\n"));
        assert!(!whisper_http_probe_ok(b""));
        assert!(!whisper_http_probe_ok(b"SSH-2.0-OpenSSH\r\n"));
        assert!(!whisper_http_probe_ok(b"HTTP/1.1 abc Nope\r\n"));
        assert!(!whisper_http_probe_ok(b"HTTP/1.1 999 Nope\r\n"));

        let dir = std::env::temp_dir().join(format!(
            "mda-whisper-placement-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let engine = dir.join("engine");
        assert!(whisper_server_in_engine_dir(&engine).is_none());
        let release = engine.join("Release");
        std::fs::create_dir_all(&release).unwrap();
        std::fs::write(release.join(WHISPER_SERVER_EXE), b"stub").unwrap();
        assert_eq!(
            whisper_server_in_engine_dir(&engine),
            Some(release.join(WHISPER_SERVER_EXE))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
