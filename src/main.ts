import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

/* ---------- Tema (claro é o padrão; escuro via botão) ---------- */

type ThemeName = "light" | "dark";

const THEME_STORAGE_KEY = "multidive.theme";

function readStoredTheme(): ThemeName {
  try {
    return window.localStorage.getItem(THEME_STORAGE_KEY) === "dark" ? "dark" : "light";
  } catch {
    return "light";
  }
}

function persistTheme(theme: ThemeName): void {
  try {
    window.localStorage.setItem(THEME_STORAGE_KEY, theme);
  } catch {
    // Armazenamento indisponível: mantém o tema apenas em memória.
  }
}

function applyTheme(theme: ThemeName): void {
  const root = document.documentElement;
  root.dataset.theme = theme;
  root.style.colorScheme = theme;
}

applyTheme(readStoredTheme());

interface FeatureView {
  id: string;
  label: string;
  status: "ready" | "next" | "planned" | string;
  detail: string;
}

interface AppInfo {
  name: string;
  version: string;
  platform: string;
  engine: string;
  provider: string;
  model: string;
  baseUrl: string;
  screenModel: string;
  apiKeyPresent: boolean;
  apiKeySource: string;
  globalHotkey: string;
  previewOnly: boolean;
  executionMode: string;
  features: FeatureView[];
}

interface SecretStatus {
  apiKeyPresent: boolean;
  apiKeySource: string;
  detail: string;
}

type VoiceUiState = "idle" | "listening" | "processing" | "error";

interface VoiceStatus {
  status: VoiceUiState | (string & {});
  detail: string;
  sttConfigured: boolean;
  sttProvider: string;
  sttSource: string;
  capturing: boolean;
  lastTranscript: string | null;
  maxDurationMs: number;
  error: string | null;
}

interface VoiceStatePayload {
  status: VoiceUiState | (string & {});
  detail: string;
  error: string | null;
}

interface VoiceLevelPayload {
  level: number;
  capturedMs: number;
}

interface VoiceTranscriptPayload {
  text: string;
  isFinal: boolean;
  error: string | null;
}

type VoiceMode = "api" | "offline";

interface VoiceModelOption {
  id: string;
  label: string;
  sizeMb: number;
  downloaded: boolean;
}

interface VoiceSettingsView {
  mode: VoiceMode | (string & {});
  offlineModel: string;
  partialEnabled: boolean;
  engineReady: boolean;
  models: VoiceModelOption[];
  detail: string;
}

interface VoiceModelOutcome {
  status: "downloaded" | "already_downloaded" | "cancelled" | "error" | (string & {});
  model: string;
  message: string;
  downloadedBytes: number;
  durationMs: number;
}

interface VoiceModelProgressPayload {
  model: string;
  stage: "engine" | "model" | "extract" | "done" | "error" | (string & {});
  downloadedBytes: number;
  totalBytes: number;
  percent: number;
  message: string;
  error: string | null;
}

interface PrivacyStatus {
  privateMode: boolean;
  excludedProcesses: string[];
}

interface AppSettingsStatus {
  autoReplan: boolean;
}

interface OnboardingStatus {
  completed: boolean;
  apiKeyPresent: boolean;
  apiKeySource: string;
  executionMode: string;
  previewOnly: boolean;
  globalHotkey: string;
  hooksReady: boolean;
  hooksDetail: string;
}

interface McpServerStatus {
  running: boolean;
  port: number | null;
  url: string | null;
  tokenConfigured: boolean;
  detail: string;
}

interface OcmMcpPresetView {
  serverName: string;
  url: string;
  configJson: string;
  redactedConfigJson: string;
  detail: string;
}

interface OcmAutomationOutcome {
  status: "executed" | "needs_confirmation" | (string & {});
  profile: string;
  command: string;
  message: string;
  success: boolean;
  targetTitle: string | null;
  durationMs: number;
  inputEvents: number;
  confirmationToken: string | null;
  expiresInMs: number | null;
}

interface OcmLaunchOutcome {
  status: string;
  projectDir: string;
  program: string;
  pid: number;
  message: string;
}

interface OpenCodeNativeOutcome {
  status: "executed" | "cancelled" | "timed_out" | "failed" | (string & {});
  commandPreview: string;
  exitCode: number | null;
  stdout: string;
  stderr: string;
  durationMs: number;
  cancelled: boolean;
  timedOut: boolean;
  screenContextIncluded: boolean;
  message: string;
}

interface OpenCodeRuntimeStatus {
  npmAvailable: boolean;
  opencodeAvailable: boolean;
  ocmAvailable: boolean;
  opencodeVersion: string | null;
  ocmVersion: string | null;
  detail: string;
}

interface OpenCodeInstallOutcome {
  status: "executed" | "approval_required" | "failed" | (string & {});
  message?: string;
  detail?: string;
  stdout?: string;
  stderr?: string;
  success?: boolean;
  approvalToken?: string | null;
  expiresInMs?: number | null;
}

interface AgentMonitor {
  id: string;
  name: string;
  width: number;
  height: number;
  primary: boolean;
}

interface AgentWindowTarget {
  id: string;
  title: string;
  processName: string;
  pid: number;
  browser: boolean;
}

interface AgentTargetPermission {
  processName: string;
  title: string | null;
}

interface AgentPermissions {
  allowedMonitor: string | null;
  allowedTargets: AgentTargetPermission[];
  allowAllApps: boolean;
}

interface AgentTargets {
  monitors: AgentMonitor[];
  windows: AgentWindowTarget[];
  permissions: AgentPermissions;
}

type ExecutionMode = "preview" | "guide" | "background" | "drive";

interface AccessibilityBounds {
  x: number;
  y: number;
  width: number;
  height: number;
}

interface AccessibilityElement {
  depth: number;
  controlType: string;
  name: string;
  automationId: string;
  bounds: AccessibilityBounds | null;
  enabled: boolean;
  offscreen: boolean;
  isPassword: boolean;
  patterns: string[];
}

interface AccessibilitySnapshot {
  targetTitle: string;
  durationMs: number;
  totalVisited: number;
  truncated: boolean;
  elements: AccessibilityElement[];
}

interface GuideOutcome {
  planId: number;
  sequence: number;
  status: string;
  message: string;
  targetTitle: string | null;
  monitorId: string;
  monitorX: number;
  monitorY: number;
  monitorWidth: number;
  monitorHeight: number;
  label: string;
}

interface DryRunResult {
  status: "preview" | "confirm" | "blocked" | "allowed" | string;
  label: string;
  risk: "safe" | "sensitive" | "destructive" | "blocked" | string;
  summary: string;
  detail: string;
  previewOnly: boolean;
  redactedPreview: string;
}

interface OcmCheck {
  available: boolean;
  detail: string;
  versionLine: string | null;
  exitCode: number | null;
}

interface OcmCommandOutcome {
  status: "executed" | "approval_required" | string;
  access: { allow?: null; requires_approval?: null; denied?: string } | string;
  approved: boolean;
  command: string;
  message: string;
  success: boolean;
  exitCode: number | null;
  stdout: string;
  stderr: string;
  approvalToken: string | null;
  expiresInMs: number | null;
}

interface PerceptionStats {
  framesSeen: number;
  framesEmitted: number;
  framesSkipped: number;
  lastDiff: number;
  lastCaptureMs: number;
  lastEncodeMs: number;
  avgTickMs: number;
  avgEmitIntervalMs: number;
}

interface PerceptionStatus {
  running: boolean;
  monitorId: string | null;
  fps: number;
  maxEdge: number;
  jpegQuality: number;
  changeThreshold: number;
  heartbeatMs: number;
  backend: string | null;
  stats: PerceptionStats | null;
  lastReason: string | null;
  lastSeq: number | null;
  startedAtMs: number | null;
  lastError: string | null;
}

interface PerceptionFrameEvent {
  seq: number;
  monitorId: string;
  width: number;
  height: number;
  sourceWidth: number;
  sourceHeight: number;
  backend: string;
  captureMs: number;
  encodeMs: number;
  jpegBytes: number;
  reason: string;
  diff: number;
  stats: PerceptionStats;
  capturedAtMs: number;
  dataUrl: string;
}

interface PerceptionEnded {
  ok: boolean;
  error: string | null;
  summary: {
    framesSeen: number;
    framesEmitted: number;
    framesSkipped: number;
    stopRequested: boolean;
    durationMs: number;
    backend: string | null;
    stats: PerceptionStats;
  } | null;
}

const isTauri = "__TAURI_INTERNALS__" in window;

function byId<T extends HTMLElement>(id: string): T {
  const element = document.getElementById(id);
  if (!element) {
    throw new Error(`Missing element #${id}`);
  }
  return element as T;
}

const promptInput = byId<HTMLTextAreaElement>("prompt-input");
const promptCount = byId<HTMLSpanElement>("prompt-count");
const sendBtn = byId<HTMLButtonElement>("send-btn");
const resultPanel = byId<HTMLDivElement>("result-panel");
const resultIcon = byId<HTMLSpanElement>("result-icon");
const resultLabel = byId<HTMLStrongElement>("result-label");
const riskBadge = byId<HTMLSpanElement>("risk-badge");
const resultSummary = byId<HTMLParagraphElement>("result-summary");
const resultDetail = byId<HTMLParagraphElement>("result-detail");
const redactedPreview = byId<HTMLElement>("redacted-preview");
const sessionState = byId<HTMLElement>("session-state");
const previewSwitch = byId<HTMLButtonElement>("preview-switch");
const sidebarPill = byId<HTMLDivElement>("sidebar-mode-pill");
const modelTag = byId<HTMLSpanElement>("model-tag");
const keyState = byId<HTMLSpanElement>("key-state");
const providerNote = byId<HTMLParagraphElement>("provider-note");
const secretKeyInput = byId<HTMLInputElement>("secret-key-input");
const secretSaveBtn = byId<HTMLButtonElement>("secret-save-btn");
const secretClearBtn = byId<HTMLButtonElement>("secret-clear-btn");
const secretOutput = byId<HTMLPreElement>("secret-output");
const voiceBtn = byId<HTMLButtonElement>("voice-btn");
const voicePanel = byId<HTMLDivElement>("voice-panel");
const voiceStatusText = byId<HTMLSpanElement>("voice-status-text");
const voiceLevel = byId<HTMLSpanElement>("voice-level");
const voiceLevelFill = byId<HTMLSpanElement>("voice-level-fill");
const voiceTimer = byId<HTMLSpanElement>("voice-timer");
const voiceStopBtn = byId<HTMLButtonElement>("voice-stop-btn");
const voiceTranscript = byId<HTMLSpanElement>("voice-transcript");
const sttProviderLabel = byId<HTMLSpanElement>("stt-provider-label");
const sttKeyState = byId<HTMLSpanElement>("stt-key-state");
const sttKeyInput = byId<HTMLInputElement>("stt-key-input");
const sttSaveBtn = byId<HTMLButtonElement>("stt-save-btn");
const sttClearBtn = byId<HTMLButtonElement>("stt-clear-btn");
const sttOutput = byId<HTMLPreElement>("stt-output");
const voiceModeSelect = byId<HTMLSelectElement>("voice-mode-select");
const voicePartialToggle = byId<HTMLInputElement>("voice-partial-toggle");
const voiceOfflineSection = byId<HTMLDivElement>("voice-offline-section");
const voiceOfflineModel = byId<HTMLSelectElement>("voice-offline-model");
const voiceModelStatus = byId<HTMLSpanElement>("voice-model-status");
const voiceModelDownloadBtn = byId<HTMLButtonElement>("voice-model-download-btn");
const voiceModelProgress = byId<HTMLDivElement>("voice-model-progress");
const voiceModelProgressFill = byId<HTMLSpanElement>("voice-model-progress-fill");
const voiceModelProgressText = byId<HTMLSpanElement>("voice-model-progress-text");
const voiceApiSection = byId<HTMLDivElement>("voice-api-section");
const privacyTag = byId<HTMLSpanElement>("privacy-tag");
const privacyToggle = byId<HTMLButtonElement>("privacy-toggle");
const privacyNote = byId<HTMLParagraphElement>("privacy-note");
const privacyAppInput = byId<HTMLInputElement>("privacy-app-input");
const privacyAppAdd = byId<HTMLButtonElement>("privacy-app-add");
const privacyExcluded = byId<HTMLDivElement>("privacy-excluded");
const privacyOutput = byId<HTMLPreElement>("privacy-output");
const ocmTag = byId<HTMLSpanElement>("ocm-tag");
const ocmDot = byId<HTMLSpanElement>("ocm-dot");
const ocmDetail = byId<HTMLSpanElement>("ocm-detail");
const ocmCheckBtn = byId<HTMLButtonElement>("ocm-check-btn");
const ocmInstallBtn = byId<HTMLButtonElement>("ocm-install-btn");
const ocmInstallOutput = byId<HTMLPreElement>("ocm-install-output");
const ocmArgsInput = byId<HTMLInputElement>("ocm-args");
const ocmRunBtn = byId<HTMLButtonElement>("ocm-run-btn");
const ocmOutput = byId<HTMLPreElement>("ocm-output");
const onboardingBackdrop = byId<HTMLDivElement>("onboarding-backdrop");
const onboardingSteps = byId<HTMLUListElement>("onboarding-steps");
const onboardingCompleteBtn = byId<HTMLButtonElement>("onboarding-complete-btn");
const onboardingDismissBtn = byId<HTMLButtonElement>("onboarding-dismiss-btn");
const onboardingPrivacyLink = byId<HTMLAnchorElement>("onboarding-privacy-link");
const appShell = document.querySelector<HTMLElement>(".shell");
const mcpTag = byId<HTMLSpanElement>("mcp-tag");
const mcpDot = byId<HTMLSpanElement>("mcp-dot");
const mcpDetail = byId<HTMLSpanElement>("mcp-detail");
const mcpStartBtn = byId<HTMLButtonElement>("mcp-start-btn");
const mcpStopBtn = byId<HTMLButtonElement>("mcp-stop-btn");
const mcpPresetBtn = byId<HTMLButtonElement>("mcp-preset-btn");
const mcpPresetRevealBtn = byId<HTMLButtonElement>("mcp-preset-reveal-btn");
const mcpPresetOutput = byId<HTMLPreElement>("mcp-preset-output");
const onboardingCard = byId<HTMLDivElement>("onboarding-card");
const ocmProfileSelect = byId<HTMLSelectElement>("ocm-profile-select");
const ocmProfileTask = byId<HTMLInputElement>("ocm-profile-task");
const ocmProfileRunBtn = byId<HTMLButtonElement>("ocm-profile-run-btn");
const ocmAutomationOutput = byId<HTMLPreElement>("ocm-automation-output");
const ocmProjectDir = byId<HTMLInputElement>("ocm-project-dir");
const ocmProjectLaunchBtn = byId<HTMLButtonElement>("ocm-project-launch-btn");
const ocmLaunchOutput = byId<HTMLPreElement>("ocm-launch-output");
const ocmNativeRunBtn = byId<HTMLButtonElement>("ocm-native-run-btn");
const ocmNativeScreenToggle = byId<HTMLInputElement>("ocm-native-screen-toggle");
const ocmNativeOutput = byId<HTMLPreElement>("ocm-native-output");
const toast = byId<HTMLDivElement>("toast");
const liveBtn = byId<HTMLButtonElement>("live-btn");
const liveBtnLabel = byId<HTMLSpanElement>("live-btn-label");
const liveState = byId<HTMLSpanElement>("live-state");
const liveStatusText = byId<HTMLSpanElement>("live-status-text");
const visionWarning = byId<HTMLDivElement>("vision-warning");
const settingsBtn = byId<HTMLButtonElement>("settings-btn");
const settingsBackdrop = byId<HTMLDivElement>("settings-backdrop");
const settingsCard = byId<HTMLDivElement>("settings-card");
const settingsCloseBtn = byId<HTMLButtonElement>("settings-close-btn");
const permissionScreens = byId<HTMLDivElement>("permission-screens");
const permissionWindows = byId<HTMLDivElement>("permission-windows");
const permissionAllowed = byId<HTMLDivElement>("permission-allowed");
const permissionAllowAllBtn = byId<HTMLButtonElement>("permission-allow-all-btn");
const permissionDenyAllBtn = byId<HTMLButtonElement>("permission-deny-all-btn");
const permissionModeHint = byId<HTMLParagraphElement>("permission-mode-hint");
const permissionRefreshBtn = byId<HTMLButtonElement>("permission-refresh-btn");
const permissionOutput = byId<HTMLPreElement>("permission-output");
const planBtn = byId<HTMLButtonElement>("plan-btn");
const planCancelBtn = byId<HTMLButtonElement>("plan-cancel-btn");
const planCycleBtn = byId<HTMLButtonElement>("plan-cycle-btn");
const overlayHideBtn = byId<HTMLButtonElement>("overlay-hide-btn");
const planShotSwitch = byId<HTMLInputElement>("plan-shot-switch");
const planAutoSwitch = byId<HTMLInputElement>("plan-auto-switch");
const planState = byId<HTMLSpanElement>("plan-state");
const planHint = byId<HTMLSpanElement>("plan-hint");
const planSteps = byId<HTMLOListElement>("plan-steps");
const planEmpty = byId<HTMLDivElement>("plan-empty");
const planEmptyCta = byId<HTMLButtonElement>("plan-empty-cta");
const planResult = byId<HTMLDivElement>("plan-result");
const planNarrative = byId<HTMLParagraphElement>("plan-narrative");
const planSummary = byId<HTMLDivElement>("plan-summary");
const planExecBar = byId<HTMLDivElement>("plan-exec-bar");
const uiaBtn = byId<HTMLButtonElement>("uia-btn");
const uiaMeta = byId<HTMLDivElement>("uia-meta");
const uiaEmpty = byId<HTMLDivElement>("uia-empty");
const uiaList = byId<HTMLDivElement>("uia-list");

let perceptionRunning = false;
let perceptionEventsReady = false;
let planRunning = false;
let planEventsReady = false;
let planEventsAttached = false;
let activePlanToken: string | null = null;
let planExecuting = false;
let currentPlan: CurrentPlan | null = null;
let execArmTimer: number | undefined;
let armedExecButton: HTMLButtonElement | null = null;
let armedExecToken: string | null = null;
let executionMode: ExecutionMode = "preview";
let planCycleAvailable = false;
let lastPlanGoal = "";
let privacyState: PrivacyStatus = { privateMode: false, excludedProcesses: [] };
let autoReplanEnabled = false;
let autoReplanTimer: number | undefined;
let onboardingBusy = false;
let onboardingDismissedForSession = false;
let onboardingPreviousFocus: HTMLElement | null = null;
let settingsPreviousFocus: HTMLElement | null = null;
let agentTargets: AgentTargets | null = null;
let permissionsBusy = false;
let permissionsLoaded = false;
let permissionsGeneration = 0;
let ocmRuntime: OpenCodeRuntimeStatus | null = null;
let ocmInstallBusy = false;
let ocmInstallApprovalToken: string | null = null;
let ocmInstallArmTimer: number | undefined;
let ocmInstallArmGeneration = 0;
let mcpBusy = false;
let mcpLoaded = false;
let mcpStatusGeneration = 0;
let mcpFullPresetJson: string | null = null;
let mcpState: McpServerStatus = {
  running: false,
  port: null,
  url: null,
  tokenConfigured: false,
  detail: "Verificando servidor MCP...",
};
let ocmProfileBusy = false;
let ocmProfileArmed = false;
let ocmProfileApprovalToken: string | null = null;
let ocmProfileArmTimer: number | undefined;
let ocmProfileArmGeneration = 0;
let ocmLaunchBusy = false;
let ocmNativeBusy = false;
let voiceStatus: VoiceStatus = mockVoiceStatus();
let voiceLocalError: string | null = null;
let voiceLiveTranscript = "";
let voiceCapturedMs = 0;
let voiceBusy = false;
let voiceEventsReady = false;
let voiceStatusGeneration = 0;
let sttBusy = false;
let voiceSettings: VoiceSettingsView = mockVoiceSettings();
let voiceSettingsLoaded = false;
let voiceSettingsBusy = false;
let voiceSettingsGeneration = 0;
let voiceModelDownloadBusy = false;
let voiceModelDownloadModel: string | null = null;
let voiceModelProgressState: VoiceModelProgressPayload | null = null;
let voiceModelEventsReady = false;

type HTMLStrongElement = HTMLElement;

let appInfo: AppInfo | null = null;
let toastTimer: number | undefined;
let busy = false;

function mockAppInfo(): AppInfo {
  return {
    name: "MultiDive AI",
    version: "0.1.0",
    platform: "windows",
    engine: "Rust + Tauri 2 + WebView2",
    provider: "DeepSeek",
    model: "deepseek-flash",
    baseUrl: "https://api.deepseek.com",
    screenModel: "deepseek-flash",
    apiKeyPresent: false,
    apiKeySource: "missing",
    globalHotkey: "Ctrl+Alt+Q",
    previewOnly: true,
    executionMode: "preview",
    features: [
      { id: "safety", label: "Safety gate fail-closed", status: "ready", detail: "Regras de risco, bloqueio de comandos destrutivos e confirmação humana." },
      { id: "provider", label: "DeepSeek vision payload + SSE", status: "ready", detail: "Payload multimodal, thinking desligado e decoder SSE incremental testados." },
      { id: "ocm", label: "Ponte opencode-master", status: "ready", detail: "Allowlist, execução sem shell e redação de segredos no CLI ocm." },
      { id: "capture", label: "Captura WGC/D3D11 + loop change-gated", status: "ready", detail: "Sessão WGC persistente (~4 fps, change gate + heartbeat) e captura sob demanda com fallback GDI; frames JPEG 1280 px apenas em memória." },
      { id: "input", label: "Execução aprovada: Drive SendInput + Background UIA", status: "ready", detail: "Drive injeta input no alvo em primeiro plano (HWND exato, WindowFromPoint); teclado/mouse físicos, Esc 2× ou troca de foco interrompem. Background usa UI Automation (Invoke/Toggle/Selection/Expand/Scroll) sem mover o mouse. Guide destaca o passo num overlay click-through sem executar nada." },
      { id: "hooks", label: "Hooks de baixo nível + parada global", status: "ready", detail: "Atalho global Ctrl+Alt+Q e hooks de entrada para interromper o agente com segurança." },
      { id: "mcp", label: "Servidor MCP local", status: "ready", detail: "Servidor MCP em 127.0.0.1 com bearer token e ferramentas observe, screenshot, act, run_goal, status e stop." },
      { id: "ocm-automation", label: "OCM Automação & perfis", status: "ready", detail: "Executa perfis /orchestrate e /plan na janela do OpenCode em modo Drive e abre projetos sem shell." },
      { id: "voice", label: "Voz WASAPI + STT", status: "planned", detail: "Fase 3: captura de áudio, transcrição parcial e barge-in." },
    ],
  };
}

function mockDryRun(text: string): DryRunResult {
  const value = text.trim();
  const lower = value.toLowerCase();
  const redacted = value
    .replace(/sk-[A-Za-z0-9_-]{8,}/g, "sk-***")
    .replace(/(DEEPSEEK_API_KEY=)[^\s]+/gi, "$1***");
  if (lower.includes("rm -rf /") || lower.includes("del /s /q c:\\") || lower.includes("format c:")) {
    return {
      status: "blocked",
      label: "Bloqueado",
      risk: "blocked",
      summary: "A política bloqueou esta intenção antes de qualquer injeção de input.",
      detail: "blocked by destructive-command policy",
      previewOnly: appInfo?.previewOnly ?? true,
      redactedPreview: redacted,
    };
  }
  if (lower.includes("rm -rf") || lower.includes("del ") || lower.includes("format ")) {
    return {
      status: "confirm",
      label: "Confirmação obrigatória",
      risk: "destructive",
      summary: "Comando destrutivo: nunca executa sem aprovação explícita do usuário.",
      detail: "O gate fail-closed mantém a ação retida até o usuário confirmar na UI.",
      previewOnly: appInfo?.previewOnly ?? true,
      redactedPreview: redacted,
    };
  }
  if (/(senha|password|token|secret|api_key)/.test(lower)) {
    return {
      status: "confirm",
      label: "Ação sensível",
      risk: "sensitive",
      summary: "Texto sensível ou atalho crítico: exige confirmação humana.",
      detail: "O modelo nunca pode aprovar a própria ação.",
      previewOnly: appInfo?.previewOnly ?? true,
      redactedPreview: redacted,
    };
  }
  return {
    status: "preview",
    label: "Preview / dry-run",
    risk: "safe",
    summary: "Intenção segura. Em Preview nada é executado no desktop.",
    detail: "A captura nativa + plano DeepSeek em streaming entram na Fase 1.",
    previewOnly: appInfo?.previewOnly ?? true,
    redactedPreview: redacted,
  };
}

const DESKTOP_ONLY_MESSAGE = "Disponível apenas no app desktop.";

function mockOpenCodeRuntimeStatus(): OpenCodeRuntimeStatus {
  return {
    npmAvailable: false,
    opencodeAvailable: false,
    ocmAvailable: false,
    opencodeVersion: null,
    ocmVersion: null,
    detail: DESKTOP_ONLY_MESSAGE,
  };
}

function mockAgentTargets(): AgentTargets {
  return {
    monitors: [],
    windows: [],
    permissions: { allowedMonitor: null, allowedTargets: [], allowAllApps: true },
  };
}

function mockOnboardingStatus(): OnboardingStatus {
  return {
    completed: true,
    apiKeyPresent: false,
    apiKeySource: "missing",
    executionMode: "preview",
    previewOnly: true,
    globalHotkey: "Ctrl+Alt+Q",
    hooksReady: false,
    hooksDetail: "Modo navegador (sem Tauri): hooks de baixo nível só existem no app desktop.",
  };
}

function mockMcpStatus(): McpServerStatus {
  return {
    running: false,
    port: null,
    url: null,
    tokenConfigured: false,
    detail: "Modo navegador (sem Tauri): o servidor MCP local só funciona dentro do app desktop.",
  };
}

function mockOcmAutomationOutcome(
  profile: string,
  task: string | null,
): OcmAutomationOutcome {
  return {
    status: "unsupported",
    profile,
    command: task ? `/${profile} ${task}` : `/${profile}`,
    message:
      "Modo navegador (sem Tauri): perfis OCM só são digitados na janela do OpenCode dentro do app desktop em modo Drive.",
    success: false,
    targetTitle: null,
    durationMs: 0,
    inputEvents: 0,
    confirmationToken: null,
    expiresInMs: null,
  };
}

function mockOcmLaunchOutcome(projectDir: string): OcmLaunchOutcome {
  return {
    status: "unsupported",
    projectDir,
    program: "",
    pid: 0,
    message:
      "Modo navegador (sem Tauri): abrir projeto no OpenCode só funciona dentro do app desktop.",
  };
}

function showToast(message: string): void {
  toast.textContent = message;
  toast.classList.add("show");
  window.clearTimeout(toastTimer);
  toastTimer = window.setTimeout(() => toast.classList.remove("show"), 2600);
}

function updatePromptCount(): void {
  promptCount.textContent = `${promptInput.value.length} / 2000`;
}

function riskClass(risk: string): string {
  if (risk === "destructive" || risk === "blocked") return "destructive";
  if (risk === "sensitive") return "sensitive";
  return "safe";
}

function normalizeExecutionMode(raw: string | undefined, previewOnly: boolean): ExecutionMode {
  if (raw === "preview" || raw === "guide" || raw === "background" || raw === "drive") {
    return raw;
  }
  return previewOnly ? "preview" : "drive";
}

function applyExecutionMode(mode: ExecutionMode): void {
  executionMode = mode;
  disarmExecButtons(true);
  document
    .querySelectorAll(".plan-step.guided")
    .forEach((item) => item.classList.remove("guided"));
  const previewOnly = mode === "preview";
  const canExecute = mode === "background" || mode === "drive";
  previewSwitch.setAttribute("aria-checked", String(previewOnly));
  sidebarPill.classList.toggle("live", canExecute);
  const strong = sidebarPill.querySelector("strong");
  const span = sidebarPill.querySelector("span");
  if (strong) {
    strong.textContent =
      mode === "preview"
        ? "Preview ativo"
        : mode === "guide"
          ? "Guide ativo"
          : mode === "background"
            ? "Background ativo"
            : "Drive ativo";
  }
  if (span) {
    span.textContent =
      mode === "preview"
        ? "Nada é executado sem aprovação"
        : mode === "guide"
          ? "Overlay destaca o passo sem executar"
          : mode === "background"
            ? "UI Automation sem mover o mouse"
            : "Execução real só com aprovação por passo";
  }
  if (appInfo) {
    appInfo.executionMode = mode;
    appInfo.previewOnly = !canExecute;
  }
  document.querySelectorAll<HTMLButtonElement>(".mode-btn").forEach((button) => {
    button.classList.toggle("active", button.dataset.mode === mode);
  });
  refreshExecUi();
}

function renderPrivacyState(): void {
  privacyTag.textContent = privacyState.privateMode ? "Privado" : "Normal";
  privacyTag.className = `tag ${privacyState.privateMode ? "amber-tag" : ""}`;
  privacyToggle.textContent = privacyState.privateMode
    ? "Desativar modo privado"
    : "Ativar modo privado";
  privacyToggle.classList.toggle("arm", privacyState.privateMode);
  privacyToggle.setAttribute("aria-pressed", String(privacyState.privateMode));
  privacyNote.innerHTML = privacyState.privateMode
    ? "Modo privado <strong>ativo</strong>: plano, captura, UIA, overlay e execução bloqueados; percepção parada e alvo limpo. Desative para voltar a usar o agente."
    : "No modo privado, plano, captura, UIA, overlay e execução ficam bloqueados; a percepção é parada e o alvo é limpo. Apps excluídos (pelo executável, ex.: <code>notepad.exe</code>) nunca viram alvo nem recebem ações.";
  privacyExcluded.innerHTML = "";
  for (const app of privacyState.excludedProcesses) {
    const chip = document.createElement("span");
    chip.className = "privacy-chip";
    const label = document.createElement("span");
    label.textContent = app;
    const remove = document.createElement("button");
    remove.type = "button";
    remove.textContent = "×";
    remove.title = `Remover ${app} da lista de exclusão`;
    remove.setAttribute("aria-label", `Remover ${app}`);
    remove.addEventListener("click", () => void removeExcludedApp(app));
    chip.append(label, remove);
    privacyExcluded.appendChild(chip);
  }
  refreshExecUi();
  renderVoiceStatus();
}

function privacyOutputMessage(message: string, isError: boolean): void {
  privacyOutput.hidden = false;
  privacyOutput.classList.toggle("error", isError);
  privacyOutput.textContent = message;
}

function applyAutoReplan(enabled: boolean): void {
  autoReplanEnabled = enabled;
  planAutoSwitch.checked = enabled;
}

async function loadAppSettings(): Promise<void> {
  if (!isTauri) return;
  try {
    const status = await invoke<AppSettingsStatus>("get_app_settings");
    applyAutoReplan(status.autoReplan);
  } catch (error) {
    showToast(`Não foi possível ler as configurações: ${String(error)}`);
  }
}

async function toggleAutoReplan(enabled: boolean): Promise<void> {
  if (!isTauri) {
    applyAutoReplan(enabled);
    return;
  }
  planAutoSwitch.disabled = true;
  try {
    const status = await invoke<AppSettingsStatus>("set_auto_replan", { enabled });
    applyAutoReplan(status.autoReplan);
    showToast(
      status.autoReplan
        ? "Replanejamento automático ativado: após executar um passo aprovado, o próximo plano é gerado com um frame novo (aprovação por passo continua)."
        : "Replanejamento automático desativado.",
    );
  } catch (error) {
    applyAutoReplan(!enabled);
    showToast(`Não foi possível salvar a configuração: ${String(error)}`);
  } finally {
    planAutoSwitch.disabled = false;
  }
}

function scheduleAutoReplan(goal: string, outcome: ExecuteOutcome): void {
  if (!autoReplanEnabled || outcome.status !== "executed") return;
  if (executionMode !== "background" && executionMode !== "drive") return;
  if (!appInfo?.apiKeyPresent) return;
  if (goal !== lastPlanGoal) return;
  if (!planShotSwitch.checked) {
    showToast(
      "Replanejamento automático requer 'Anexar frame da tela (opt-in)' ativo para capturar a tela atualizada.",
    );
    return;
  }
  window.clearTimeout(autoReplanTimer);
  autoReplanTimer = window.setTimeout(() => {
    if (
      !autoReplanEnabled ||
      executionMode === "preview" ||
      executionMode === "guide" ||
      planRunning ||
      planExecuting ||
      privacyState.privateMode
    ) {
      return;
    }
    const currentGoal = promptInput.value.trim();
    if (!currentGoal || currentGoal !== lastPlanGoal) return;
    void runPlan(true);
  }, 600);
}

async function loadPrivacyState(): Promise<void> {
  if (!isTauri) {
    renderPrivacyState();
    return;
  }
  try {
    const status = await invoke<PrivacyStatus>("get_privacy_status");
    privacyState = status;
    renderPrivacyState();
  } catch (error) {
    renderPrivacyState();
    showToast(`Não foi possível ler o estado de privacidade: ${String(error)}`);
  }
}

async function togglePrivateMode(): Promise<void> {
  if (!isTauri) {
    showToast("O modo privado só funciona dentro do app Tauri no Windows.");
    return;
  }
  privacyToggle.disabled = true;
  try {
    const status = await invoke<PrivacyStatus>("set_private_mode", {
      enabled: !privacyState.privateMode,
    });
    privacyState = status;
    disarmOcmInstallApproval();
    if (status.privateMode) {
      disarmOcmApproval();
      disarmProfileApproval();
      disarmExecButtons();
      document
        .querySelectorAll(".plan-step.guided")
        .forEach((item) => item.classList.remove("guided"));
      void restorePerception();
      resetVoiceUiForPrivateMode();
    }
    renderPrivacyState();
    void loadVoiceStatus();
    showToast(
      status.privateMode
        ? "Modo privado ativado: plano, captura, UIA, overlay e execução bloqueados; percepção parada e alvo limpo."
        : "Modo privado desativado: agente liberado novamente.",
    );
  } catch (error) {
    privacyOutputMessage(`Falha ao alterar modo privado: ${String(error)}`, true);
    showToast(`Falha ao alterar modo privado: ${String(error)}`);
  } finally {
    privacyToggle.disabled = false;
  }
}

async function addExcludedApp(): Promise<void> {
  const value = privacyAppInput.value.trim();
  if (!value) {
    showToast("Digite o nome do executável (ex.: notepad.exe).");
    return;
  }
  if (!isTauri) {
    showToast("Exclusões de apps só funcionam dentro do app Tauri no Windows.");
    return;
  }
  privacyAppAdd.disabled = true;
  try {
    const status = await invoke<PrivacyStatus>("set_excluded_apps", {
      apps: [...privacyState.excludedProcesses, value],
    });
    privacyState = status;
    privacyAppInput.value = "";
    privacyOutput.hidden = true;
    renderPrivacyState();
    showToast(`${value} excluído: nunca vira alvo nem recebe ações.`);
  } catch (error) {
    privacyOutputMessage(`Falha ao excluir app: ${String(error)}`, true);
    showToast(`Falha ao excluir app: ${String(error)}`);
  } finally {
    privacyAppAdd.disabled = false;
  }
}

async function removeExcludedApp(app: string): Promise<void> {
  if (!isTauri) return;
  try {
    const status = await invoke<PrivacyStatus>("set_excluded_apps", {
      apps: privacyState.excludedProcesses.filter((entry) => entry !== app),
    });
    privacyState = status;
    privacyOutput.hidden = true;
    renderPrivacyState();
    showToast(`${app} liberado da exclusão.`);
  } catch (error) {
    privacyOutputMessage(`Falha ao remover exclusão: ${String(error)}`, true);
    showToast(`Falha ao remover exclusão: ${String(error)}`);
  }
}

function renderSecretState(): void {
  const present = appInfo?.apiKeyPresent ?? false;
  const source = appInfo?.apiKeySource ?? "missing";
  keyState.textContent = present
    ? source === "env"
      ? "Ambiente (env)"
      : "Cofre do Windows"
    : "Não configurada";
  keyState.className = `key-state ${present ? "ok" : "warn"}`;
  modelTag.textContent = present ? "Pronto" : "Falta a chave";
  modelTag.className = `tag ${present ? "ok" : "amber-tag"}`;
  providerNote.innerHTML = present
    ? source === "env"
      ? "Chave detectada em <code>DEEPSEEK_API_KEY</code> (tem prioridade sobre o cofre). O app nunca exibe o valor; logs e saídas do OCM são redigidos."
      : "Chave salva no Windows Credential Manager. O app nunca exibe o valor; logs e saídas do OCM são redigidos."
    : "Defina <code>DEEPSEEK_API_KEY</code> ou salve a chave no cofre do Windows. O app não lê nem grava a chave em arquivos do repositório.";
  if (secretClearBtn) {
    secretClearBtn.disabled = source !== "store";
    secretClearBtn.title =
      source === "env"
        ? "DEEPSEEK_API_KEY no ambiente tem prioridade; remova-a do ambiente para usar só o cofre."
        : "";
  }
  if (!present) {
    planHint.textContent =
      "Chave DeepSeek ausente - configure o cofre ou DEEPSEEK_API_KEY antes de gerar o plano";
  } else if (!planRunning && !activePlanToken) {
    restorePlanHint();
  }
}

function applySecretStatus(status: SecretStatus): void {
  if (appInfo) {
    appInfo.apiKeyPresent = status.apiKeyPresent;
    appInfo.apiKeySource = status.apiKeySource;
  }
  renderSecretState();
  void refreshOnboardingStatusIfVisible();
  secretOutput.hidden = false;
  secretOutput.classList.remove("error");
  secretOutput.textContent = status.detail;
}

async function saveDeepSeekKey(): Promise<void> {
  const key = secretKeyInput.value;
  if (!key.trim()) {
    showToast("Cole a chave DeepSeek antes de salvar.");
    secretKeyInput.focus();
    return;
  }
  if (!isTauri) {
    showToast("O cofre do Windows só está disponível no app desktop.");
    return;
  }
  secretSaveBtn.disabled = true;
  secretKeyInput.disabled = true;
  secretClearBtn.disabled = true;
  try {
    const status = await invoke<SecretStatus>("save_deepseek_api_key", { key });
    secretKeyInput.value = "";
    applySecretStatus(status);
    showToast(
      status.apiKeySource === "env"
        ? "Chave salva no cofre, mas DEEPSEEK_API_KEY no ambiente continua tendo prioridade."
        : "Chave DeepSeek salva no Windows Credential Manager.",
    );
  } catch (error) {
    secretKeyInput.value = "";
    secretOutput.hidden = false;
    secretOutput.classList.add("error");
    secretOutput.textContent = `Falha ao salvar a chave: ${String(error)}`;
    showToast(`Falha ao salvar a chave: ${String(error)}`);
  } finally {
    secretKeyInput.disabled = false;
    secretSaveBtn.disabled = false;
    renderSecretState();
  }
}

async function clearDeepSeekKey(): Promise<void> {
  if (!isTauri) return;
  secretClearBtn.disabled = true;
  secretSaveBtn.disabled = true;
  try {
    const status = await invoke<SecretStatus>("clear_deepseek_api_key");
    applySecretStatus(status);
    showToast(
      status.apiKeyPresent
        ? "Chave removida do cofre; DEEPSEEK_API_KEY no ambiente continua ativa."
        : "Chave DeepSeek removida do cofre do Windows.",
    );
  } catch (error) {
    secretOutput.hidden = false;
    secretOutput.classList.add("error");
    secretOutput.textContent = `Falha ao remover a chave: ${String(error)}`;
    showToast(`Falha ao remover a chave: ${String(error)}`);
  } finally {
    secretSaveBtn.disabled = false;
    renderSecretState();
  }
}

const DEEPSEEK_DISPLAY_MODEL = "DeepSeek V4.1 Flash 1214";

function renderAppInfo(info: AppInfo): void {
  appInfo = info;
  byId("chip-model").textContent = "DeepSeek";
  byId("chip-key").textContent = info.apiKeyPresent ? "API conectada" : "Configure a chave";
  const chipDot = byId("chip-dot");
  chipDot.classList.toggle("warn", !info.apiKeyPresent);
  byId("info-model").textContent = DEEPSEEK_DISPLAY_MODEL;
  byId("platform-label").textContent =
    info.platform === "windows" ? "Windows first" : info.platform;
  const hotkeyLabel = byId<HTMLSpanElement>("hotkey-label");
  const hotkeyActive =
    info.globalHotkey === "Ctrl+Alt+Q" || info.globalHotkey.trim() === "Ctrl+Alt+Q";
  hotkeyLabel.textContent = hotkeyActive
    ? `${info.globalHotkey} · parada global`
    : "Sem atalho global";
  hotkeyLabel.title = hotkeyActive
    ? "Funciona com o app em segundo plano; cancela plano, para percepção e oculta overlay."
    : info.globalHotkey;

  renderSecretState();

  applyExecutionMode(normalizeExecutionMode(info.executionMode, info.previewOnly));
}

function escapeHtml(value: string): string {
  return value
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&#039;");
}

async function runDryRun(textOverride?: string): Promise<void> {
  if (busy) return;
  const text = (textOverride ?? promptInput.value).trim();
  if (!text) {
    showToast("Digite o que você quer fazer no desktop.");
    promptInput.focus();
    return;
  }
  if (textOverride !== undefined) {
    promptInput.value = textOverride;
    updatePromptCount();
  }
  busy = true;
  sendBtn.disabled = true;
  const originalLabel = sendBtn.querySelector("span")?.textContent ?? "Analisar intenção";
  const labelSpan = sendBtn.querySelector("span");
  if (labelSpan) labelSpan.textContent = "Analisando...";
  sessionState.textContent = "Avaliando intenção com a política local";
  try {
    const result = isTauri
      ? await invoke<DryRunResult>("dry_run_intent", { text })
      : mockDryRun(text);
    renderResult(result);
  } catch (error) {
    showToast(`Falha ao analisar intenção: ${String(error)}`);
    sessionState.textContent = "Aguardando seu comando";
  } finally {
    busy = false;
    sendBtn.disabled = false;
    if (labelSpan) labelSpan.textContent = originalLabel;
  }
}

function renderResult(result: DryRunResult): void {
  resultPanel.hidden = false;
  resultPanel.dataset.status = result.status;
  const icons: Record<string, string> = {
    blocked: "!",
    confirm: "?",
    preview: "◉",
    allowed: "✓",
  };
  resultIcon.textContent = icons[result.status] ?? "◉";
  resultLabel.textContent = result.label;
  riskBadge.textContent = result.risk;
  riskBadge.className = `risk-badge ${riskClass(result.risk)}`;
  resultSummary.textContent = result.summary;
  resultDetail.textContent = result.detail;
  redactedPreview.textContent = result.redactedPreview || "(vazio)";

  const stateByStatus: Record<string, string> = {
    blocked: "Bloqueado pela política — nada foi executado",
    confirm: "Ação retida aguardando confirmação humana",
    preview: "Dry-run concluído — nenhum input foi injetado",
    allowed: "Permitido pela política — use o plano DeepSeek e aprove em Drive",
  };
  sessionState.textContent = stateByStatus[result.status] ?? "Aguardando seu comando";
}

async function setExecutionMode(mode: ExecutionMode): Promise<void> {
  if (!appInfo) return;
  if (planExecuting) {
    showToast("Aguarde a ação aprovada atual terminar antes de trocar o modo.");
    return;
  }
  try {
    const applied = isTauri
      ? await invoke<string>("set_execution_mode", { mode })
      : mode;
    const parsed = normalizeExecutionMode(applied, applied === "preview");
    applyExecutionMode(parsed);
    disarmOcmApproval();
    disarmProfileApproval();
    void refreshOnboardingStatusIfVisible();
    showToast(
      parsed === "preview"
        ? "Preview ativado: nada será executado no desktop."
        : parsed === "guide"
          ? "Guide ativado: o overlay destaca passos e nada é executado."
          : parsed === "background"
            ? "Background ativado: cliques/scroll usam UI Automation sem mover o mouse."
            : "Drive ativado: execução real só com aprovação explícita por passo.",
    );
  } catch (error) {
    showToast(`Não foi possível alterar o modo: ${String(error)}`);
  }
}

async function togglePreview(): Promise<void> {
  if (!appInfo) return;
  await setExecutionMode(executionMode === "preview" ? "drive" : "preview");
}

let ocmApprovalToken: string | null = null;
let ocmArmTimer: number | undefined;

function disarmOcmApproval(resetText = true): void {
  window.clearTimeout(ocmArmTimer);
  ocmArmTimer = undefined;
  ocmApprovalToken = null;
  ocmRunBtn.classList.remove("arm");
  if (resetText) {
    ocmRunBtn.textContent = "Executar OCM";
  }
}

function renderOcmOutput(message: string, details: string, isError: boolean): void {
  ocmOutput.hidden = false;
  ocmOutput.classList.toggle("error", isError);
  ocmOutput.textContent = details ? `${message}\n\n${details}` : message;
}

async function runOcmCommand(): Promise<void> {
  const raw = ocmArgsInput.value.trim();
  if (!raw) {
    showToast("Informe um comando OCM (ex.: list --json).");
    return;
  }
  if (!isTauri) {
    showToast("Execução de comandos OCM só está disponível no app desktop.");
    return;
  }
  const args = raw.split(/\s+/).filter(Boolean);
  const approvalToken = ocmApprovalToken;
  window.clearTimeout(ocmArmTimer);
  ocmArmTimer = undefined;
  ocmRunBtn.disabled = true;
  ocmArgsInput.disabled = true;
  ocmRunBtn.textContent = approvalToken ? "Confirmando..." : "Executando...";
  try {
    const outcome = await invoke<OcmCommandOutcome>("run_ocm_command", {
      args,
      approvalToken,
    });
    if (outcome.status === "approval_required") {
      ocmApprovalToken = outcome.approvalToken ?? null;
      ocmRunBtn.classList.add("arm");
      ocmRunBtn.textContent = "Confirmar OCM";
      const ttl = outcome.expiresInMs ?? 10000;
      ocmArmTimer = window.setTimeout(() => {
        disarmOcmApproval();
        renderOcmOutput(
          "Confirmação OCM expirada. Clique em Executar OCM para gerar uma nova confirmação.",
          "",
          true,
        );
      }, ttl);
      renderOcmOutput(outcome.message, "", false);
      showToast(outcome.message);
      return;
    }
    disarmOcmApproval();
    const details = [
      outcome.stdout.trim() ? `stdout (redigido):\n${outcome.stdout.trim()}` : "",
      outcome.stderr.trim() ? `stderr (redigido):\n${outcome.stderr.trim()}` : "",
    ]
      .filter(Boolean)
      .join("\n\n");
    renderOcmOutput(
      `$ ocm ${outcome.command}\n${outcome.message}`,
      details,
      !outcome.success,
    );
    showToast(outcome.message);
  } catch (error) {
    disarmOcmApproval();
    renderOcmOutput(`Falha no comando OCM: ${String(error)}`, "", true);
    showToast(`Falha no comando OCM: ${String(error)}`);
  } finally {
    ocmRunBtn.disabled = false;
    ocmArgsInput.disabled = false;
    if (ocmRunBtn.textContent === "Executando..." || ocmRunBtn.textContent === "Confirmando...") {
      ocmRunBtn.textContent = "Executar OCM";
    }
  }
}

const OCM_INSTALL_LABEL = "Instalar OpenCode + OCM";
const OCM_INSTALL_ARMED_LABEL = "Confirmar instalação";
const OCM_INSTALL_BUSY_LABEL = "Instalando...";

function openCodeRuntimeReady(runtime: OpenCodeRuntimeStatus | null): boolean {
  return Boolean(runtime && runtime.opencodeAvailable && runtime.ocmAvailable);
}

function applyOcmRuntimeStatus(runtime: OpenCodeRuntimeStatus): void {
  ocmRuntime = runtime;
  const ready = openCodeRuntimeReady(runtime);
  if (ready) {
    disarmOcmInstall();
    clearOcmInstallOutput();
  }
  if (!isTauri) {
    ocmTag.textContent = "Desktop";
    ocmTag.className = "tag muted";
    ocmDot.className = "status-dot neutral";
    ocmDetail.textContent = runtime.detail || DESKTOP_ONLY_MESSAGE;
    ocmInstallBtn.hidden = true;
    ocmInstallBtn.disabled = ocmInstallBusy;
    return;
  }
  ocmTag.textContent = ready ? "Pronto" : "Instalar";
  ocmTag.className = `tag ${ready ? "ok" : "amber-tag"}`;
  ocmDot.className = `status-dot ${ready ? "" : "warn"}`;
  if (ready) {
    const versions = [runtime.opencodeVersion, runtime.ocmVersion]
      .map((value) => (value ?? "").trim())
      .filter(Boolean)
      .join(" · ");
    const detail = (runtime.detail ?? "").trim();
    ocmDetail.textContent =
      detail || (versions ? `OpenCode e OCM prontos · ${versions}` : "OpenCode e OCM prontos");
  } else {
    const missing: string[] = [];
    if (!runtime.npmAvailable) missing.push("npm");
    if (!runtime.opencodeAvailable) missing.push("OpenCode");
    if (!runtime.ocmAvailable) missing.push("OCM");
    const noun = missing.length > 1 ? "não encontrados" : "não encontrado";
    const label = missing.length > 0 ? missing.join(", ") : "OpenCode/OCM";
    ocmDetail.textContent = `${label} ${noun} — clique em Instalar`;
  }
  ocmInstallBtn.hidden = ready || ocmInstallBusy;
  ocmInstallBtn.disabled = ocmInstallBusy;
}

function disarmOcmInstall(resetText = true): void {
  ocmInstallArmGeneration += 1;
  window.clearTimeout(ocmInstallArmTimer);
  ocmInstallArmTimer = undefined;
  ocmInstallApprovalToken = null;
  ocmInstallBtn.classList.remove("arm");
  if (resetText && !ocmInstallBusy) {
    ocmInstallBtn.textContent = OCM_INSTALL_LABEL;
  }
}

function disarmOcmInstallApproval(): void {
  disarmOcmInstall();
  if (!ocmInstallBusy) {
    ocmInstallBtn.disabled = false;
  }
}

function clearOcmInstallOutput(): void {
  ocmInstallOutput.textContent = "";
  ocmInstallOutput.classList.remove("error");
  ocmInstallOutput.hidden = true;
}

function renderOcmInstallOutput(message: string, details: string, isError: boolean): void {
  ocmInstallOutput.hidden = false;
  ocmInstallOutput.classList.toggle("error", isError);
  ocmInstallOutput.textContent = details ? `${message}\n\n${details}` : message;
}

async function refreshOcmRuntime(showChecking = false): Promise<void> {
  if (showChecking) {
    ocmCheckBtn.disabled = true;
    ocmTag.textContent = "Verificando";
    ocmTag.className = "tag muted";
    ocmDetail.textContent = "Verificando runtime do OpenCode...";
  }
  try {
    const runtime = isTauri
      ? await invoke<OpenCodeRuntimeStatus>("get_opencode_runtime_status")
      : mockOpenCodeRuntimeStatus();
    applyOcmRuntimeStatus(runtime);
  } catch (error) {
    if (isTauri) {
      try {
        const legacy = await invoke<OcmCheck>("check_ocm");
        if (legacy.available) {
          disarmOcmInstall();
          clearOcmInstallOutput();
        }
        ocmTag.textContent = legacy.available ? "Pronto" : "Instalar";
        ocmTag.className = `tag ${legacy.available ? "ok" : "amber-tag"}`;
        ocmDot.className = `status-dot ${legacy.available ? "" : "warn"}`;
        ocmDetail.textContent = legacy.available
          ? legacy.versionLine || legacy.detail || "OpenCode e OCM prontos"
          : "OpenCode/OCM não encontrados — clique em Instalar";
        ocmInstallBtn.hidden = legacy.available || ocmInstallBusy;
        ocmInstallBtn.disabled = ocmInstallBusy;
        return;
      } catch {
        // Usa a mensagem amigável abaixo quando o runtime não pôde ser consultado.
      }
    }
    ocmTag.textContent = "Erro";
    ocmTag.className = "tag error";
    ocmDot.className = "status-dot error";
    ocmDetail.textContent = "Não foi possível verificar o OpenCode agora.";
    showToast(`Não foi possível verificar o OpenCode: ${String(error)}`);
  } finally {
    ocmCheckBtn.disabled = false;
  }
}

async function installOpenCodeRuntime(): Promise<void> {
  if (ocmInstallBusy) return;
  if (!isTauri) {
    renderOcmInstallOutput(DESKTOP_ONLY_MESSAGE, "", true);
    showToast(DESKTOP_ONLY_MESSAGE);
    return;
  }
  const generation = ocmInstallArmGeneration;
  const approvalToken = ocmInstallApprovalToken;
  window.clearTimeout(ocmInstallArmTimer);
  ocmInstallArmTimer = undefined;
  ocmInstallBusy = true;
  ocmInstallBtn.disabled = true;
  ocmCheckBtn.disabled = true;
  ocmInstallBtn.textContent = OCM_INSTALL_BUSY_LABEL;
  try {
    const outcome = await invoke<OpenCodeInstallOutcome>("install_opencode_runtime", {
      approvalToken,
    });
    if (outcome.status === "approval_required") {
      if (generation !== ocmInstallArmGeneration) {
        const message =
          "Confirmação de instalação descartada: o modo ou o estado de privacidade mudou. Clique em Instalar OpenCode + OCM novamente.";
        renderOcmInstallOutput(message, "", true);
        showToast(message);
        return;
      }
      const token = typeof outcome.approvalToken === "string" ? outcome.approvalToken : "";
      if (!token) {
        disarmOcmInstall();
        const message = "Confirmação de instalação inválida: token ausente.";
        renderOcmInstallOutput(message, "", true);
        showToast(message);
        return;
      }
      ocmInstallApprovalToken = token;
      ocmInstallBtn.classList.add("arm");
      ocmInstallBtn.textContent = OCM_INSTALL_ARMED_LABEL;
      const ttl = outcome.expiresInMs && outcome.expiresInMs > 0 ? outcome.expiresInMs : 10000;
      ocmInstallArmTimer = window.setTimeout(() => {
        disarmOcmInstall();
        if (!ocmInstallBusy) ocmInstallBtn.disabled = false;
        renderOcmInstallOutput(
          "Confirmação de instalação expirada. Clique em Instalar OpenCode + OCM para gerar uma nova confirmação.",
          "",
          true,
        );
      }, ttl);
      const message = outcome.message || "Confirme a instalação do OpenCode + OCM.";
      renderOcmInstallOutput(message, "", false);
      showToast(message);
      return;
    }
    disarmOcmInstall();
    const ok = outcome.status === "executed" || outcome.success === true;
    const details = [
      (outcome.stdout ?? "").trim() ? `stdout:\n${(outcome.stdout ?? "").trim()}` : "",
      (outcome.stderr ?? "").trim() ? `stderr:\n${(outcome.stderr ?? "").trim()}` : "",
    ]
      .filter(Boolean)
      .join("\n\n");
    const message =
      outcome.message ||
      outcome.detail ||
      (ok ? "OpenCode e OCM instalados." : `Instalação não concluída (${outcome.status}).`);
    renderOcmInstallOutput(message, details, !ok);
    showToast(message);
    if (ok) {
      await refreshOcmRuntime(false);
    }
  } catch (error) {
    disarmOcmInstall();
    const message = `Falha ao instalar OpenCode + OCM: ${String(error)}`;
    renderOcmInstallOutput(message, "", true);
    showToast(message);
  } finally {
    ocmInstallBusy = false;
    ocmInstallBtn.disabled = false;
    ocmCheckBtn.disabled = false;
    if (
      ocmInstallBtn.textContent === OCM_INSTALL_BUSY_LABEL ||
      ocmInstallBtn.textContent === "Confirmando..."
    ) {
      ocmInstallBtn.textContent = ocmInstallApprovalToken
        ? OCM_INSTALL_ARMED_LABEL
        : OCM_INSTALL_LABEL;
    }
    if (openCodeRuntimeReady(ocmRuntime) && !ocmInstallApprovalToken) {
      ocmInstallBtn.hidden = true;
    }
  }
}

/* ---------- Voz (WASAPI + STT) ---------- */

function mockVoiceStatus(): VoiceStatus {
  return {
    status: "idle",
    detail: "Voz disponível apenas no app desktop.",
    sttConfigured: false,
    sttProvider: "openai",
    sttSource: "missing",
    capturing: false,
    lastTranscript: null,
    maxDurationMs: 30000,
    error: null,
  };
}

function mockVoiceSettings(): VoiceSettingsView {
  return {
    mode: "api",
    offlineModel: "base",
    partialEnabled: false,
    engineReady: false,
    models: [
      { id: "base", label: "Base", sizeMb: 60, downloaded: false },
      { id: "small", label: "Small", sizeMb: 190, downloaded: false },
      { id: "turbo", label: "Turbo", sizeMb: 574, downloaded: false },
    ],
    detail: "Disponível apenas no app desktop.",
  };
}

function normalizeVoiceMode(raw: string | undefined): VoiceMode {
  return raw === "offline" ? "offline" : "api";
}

function normalizeVoiceState(raw: string | undefined): VoiceUiState {
  if (raw === "listening" || raw === "processing" || raw === "error" || raw === "idle") {
    return raw;
  }
  return "idle";
}

function formatVoiceClock(ms: number): string {
  const totalSeconds = Math.max(0, Math.round(ms / 1000));
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  return `${minutes}:${seconds.toString().padStart(2, "0")}`;
}

function formatSttProvider(provider: string): string {
  const trimmed = provider.trim();
  const lower = trimmed.toLowerCase();
  if (lower === "openai") return "OpenAI";
  if (lower === "elevenlabs") return "ElevenLabs";
  if (lower === "offline" || lower === "whisper" || lower === "local") {
    return "Offline (Whisper local)";
  }
  return trimmed || "não definido";
}

function voiceMaxDurationMs(): number {
  return voiceStatus.maxDurationMs > 0 ? voiceStatus.maxDurationMs : 30000;
}

function refreshSttButtons(): void {
  const source = voiceStatus.sttSource;
  sttSaveBtn.disabled = sttBusy;
  sttKeyInput.disabled = sttBusy;
  sttClearBtn.disabled = sttBusy || source !== "store";
  sttClearBtn.title =
    source === "env"
      ? "STT_API_KEY no ambiente tem prioridade; remova-a do ambiente para usar só o cofre."
      : source === "store"
        ? "Remover a chave STT do cofre do Windows"
        : "";
}

function resetVoiceLevelUi(): void {
  voiceCapturedMs = 0;
  voiceLevelFill.style.transform = "scaleX(0)";
  voiceLevel.setAttribute("aria-valuenow", "0");
  voiceTimer.textContent = `${formatVoiceClock(0)} / ${formatVoiceClock(voiceMaxDurationMs())}`;
}

function resetVoiceUiForPrivateMode(): void {
  // Invalidate any in-flight get_voice_status response from before privacy mode.
  voiceStatusGeneration += 1;
  voiceStatus = {
    ...voiceStatus,
    status: "idle",
    detail: "",
    capturing: false,
    lastTranscript: null,
    error: null,
  };
  voiceLocalError = null;
  voiceLiveTranscript = "";
  voiceCapturedMs = 0;
  voiceTranscript.hidden = true;
  voiceTranscript.textContent = "";
  resetVoiceLevelUi();
  renderVoiceStatus();
}

function renderVoiceStatus(): void {
  const privateBlocked = privacyState.privateMode;
  const state: VoiceUiState = privateBlocked
    ? "idle"
    : voiceLocalError
      ? "error"
      : normalizeVoiceState(voiceStatus.status);
  const capturing = state === "listening" || state === "processing";
  // While capturing, never fall back to a stale status.lastTranscript; show only the live buffer.
  const transcript = privateBlocked
    ? ""
    : capturing
      ? voiceLiveTranscript.trim()
      : (voiceStatus.lastTranscript ?? "").trim() || voiceLiveTranscript.trim();
  const detail = (voiceStatus.detail ?? "").trim();
  const errorText =
    state === "error"
      ? voiceLocalError || voiceStatus.error || detail || "Erro na captura de voz"
      : "";

  voiceBtn.dataset.voiceState = state;
  voicePanel.dataset.voiceState = state;
  const listening = state === "listening";
  const processing = state === "processing";
  voiceBtn.setAttribute("aria-pressed", String(listening));
  const baseAriaLabel = listening
    ? "Parar captura e transcrever"
    : processing
      ? "Transcrevendo..."
      : "Iniciar captura de voz";
  const baseTitle = listening
    ? "Parar captura e transcrever"
    : processing
      ? "Transcrevendo áudio..."
      : "Captura de voz (WASAPI + STT)";
  const privateLabel = detail
    ? `Modo privado ativo: captura de voz bloqueada. ${detail}`
    : "Modo privado ativo: captura de voz bloqueada";
  voiceBtn.setAttribute("aria-label", privateBlocked ? privateLabel : baseAriaLabel);
  voiceBtn.title = privateBlocked
    ? privateLabel
    : !voiceStatus.sttConfigured
      ? detail
        ? `${baseTitle} — STT não configurado: ${detail}`
        : `${baseTitle} — STT não configurado`
      : baseTitle;
  voiceBtn.disabled = privateBlocked || voiceBusy || processing;

  const statusHint =
    state === "error"
      ? errorText
      : state === "listening"
        ? "Ouvindo…"
        : state === "processing"
          ? "Transcrevendo…"
          : privateBlocked
            ? detail || "Modo privado ativo: voz bloqueada"
            : detail || "Voz inativa";
  voiceStatusText.textContent = statusHint;
  voiceStatusText.title = state === "error" ? errorText : detail;
  voicePanel.title = state === "error" ? errorText : detail;
  voiceStatusText.classList.toggle("error", state === "error");

  const showPanel =
    !privateBlocked &&
    (listening || processing || state === "error" || transcript.length > 0);
  voicePanel.hidden = !showPanel;

  voiceStopBtn.hidden = !(listening || processing);
  voiceStopBtn.disabled = processing || voiceBusy;
  voiceStopBtn.title = processing ? "Aguarde a transcrição" : "Parar captura e transcrever";

  voiceTranscript.hidden = transcript.length === 0;
  voiceTranscript.textContent = transcript;

  if (privateBlocked || state === "idle" || state === "error") {
    resetVoiceLevelUi();
  } else {
    voiceTimer.textContent = `${formatVoiceClock(voiceCapturedMs)} / ${formatVoiceClock(voiceMaxDurationMs())}`;
  }

  const voiceMode = normalizeVoiceMode(voiceSettings.mode);
  sttProviderLabel.textContent =
    voiceMode === "offline"
      ? "Offline (Whisper local)"
      : formatSttProvider(voiceStatus.sttProvider);
  if (voiceMode === "offline") {
    if (voiceStatus.sttConfigured) {
      sttKeyState.textContent = "Voz offline pronta";
      sttKeyState.className = "key-state ok";
    } else {
      sttKeyState.textContent =
        detail || "Baixe o modelo offline em Voz / STT para usar a transcrição local";
      sttKeyState.className = "key-state warn";
    }
  } else if (voiceStatus.sttConfigured) {
    sttKeyState.textContent =
      voiceStatus.sttSource === "env"
        ? "Chave STT do ambiente (STT_API_KEY)"
        : voiceStatus.sttSource === "store"
          ? "Chave STT configurada (cofre)"
          : "Chave STT configurada";
    sttKeyState.className = "key-state ok";
  } else {
    sttKeyState.textContent = "Configurar com STT_API_KEY ou salvar abaixo";
    sttKeyState.className = "key-state warn";
  }
  refreshSttButtons();
}

function applyVoiceStatus(status: VoiceStatus): void {
  const previous = normalizeVoiceState(voiceStatus.status);
  const privateBlocked = privacyState.privateMode;
  const next = privateBlocked ? "idle" : normalizeVoiceState(status.status);
  const wasCapturing = voiceStatus.capturing;
  const startingCapture =
    !privateBlocked && next === "listening" && (previous !== "listening" || !wasCapturing);
  const capturing = next === "listening" || next === "processing";
  const last = (status.lastTranscript ?? "").trim();
  voiceStatus = {
    ...status,
    status: next,
    capturing: privateBlocked ? false : status.capturing,
    error: privateBlocked ? null : status.error,
    lastTranscript: privateBlocked || capturing ? null : status.lastTranscript,
  };
  voiceLocalError = null;
  if (startingCapture) {
    voiceLiveTranscript = "";
    voiceCapturedMs = 0;
    voiceLevelFill.style.transform = "scaleX(0)";
    voiceLevel.setAttribute("aria-valuenow", "0");
  }
  if (next === "idle" || next === "error") {
    voiceCapturedMs = 0;
  }
  if (!privateBlocked && !capturing && last) {
    voiceLiveTranscript = last;
  }
  if (privateBlocked) {
    voiceLiveTranscript = "";
    voiceCapturedMs = 0;
    voiceTranscript.hidden = true;
    voiceTranscript.textContent = "";
  }
  renderVoiceStatus();
}

async function loadVoiceStatus(): Promise<void> {
  if (!isTauri) {
    applyVoiceStatus(mockVoiceStatus());
    return;
  }
  const generation = ++voiceStatusGeneration;
  try {
    const status = await invoke<VoiceStatus>("get_voice_status");
    if (generation !== voiceStatusGeneration) return;
    applyVoiceStatus(status);
  } catch (error) {
    if (generation !== voiceStatusGeneration) return;
    const message = `Falha ao ler o estado de voz: ${String(error)}`;
    voiceLocalError = message;
    renderVoiceStatus();
    showToast(message);
  }
}

async function toggleVoiceCapture(): Promise<void> {
  if (!isTauri) {
    showToast("Captura de voz disponível apenas no app desktop.");
    return;
  }
  if (privacyState.privateMode) {
    showToast("Modo privado ativo: captura de voz bloqueada.");
    return;
  }
  if (voiceBusy) return;
  const backendState = normalizeVoiceState(voiceStatus.status);
  const listening = !voiceLocalError && (backendState === "listening" || voiceStatus.capturing);
  if (!voiceLocalError && backendState === "processing") return;
  voiceBusy = true;
  renderVoiceStatus();
  try {
    if (listening) {
      const status = await invoke<VoiceStatus>("stop_voice_capture");
      applyVoiceStatus(status);
    } else {
      voiceLocalError = null;
      voiceLiveTranscript = "";
      voiceCapturedMs = 0;
      voiceStatus = { ...voiceStatus, lastTranscript: null };
      voiceTranscript.hidden = true;
      voiceTranscript.textContent = "";
      renderVoiceStatus();
      const status = await invoke<VoiceStatus>("start_voice_capture");
      applyVoiceStatus(status);
    }
  } catch (error) {
    const message = String(error);
    voiceLocalError = message;
    renderVoiceStatus();
    showToast(message);
  } finally {
    voiceBusy = false;
    renderVoiceStatus();
  }
}

async function stopVoiceCapture(): Promise<void> {
  if (!isTauri) {
    showToast("Captura de voz disponível apenas no app desktop.");
    return;
  }
  if (voiceBusy) return;
  const backendState = normalizeVoiceState(voiceStatus.status);
  if (backendState === "processing") return;
  if (!voiceLocalError && backendState !== "listening" && !voiceStatus.capturing) return;
  voiceBusy = true;
  renderVoiceStatus();
  try {
    const status = await invoke<VoiceStatus>("stop_voice_capture");
    applyVoiceStatus(status);
  } catch (error) {
    const message = String(error);
    voiceLocalError = message;
    renderVoiceStatus();
    showToast(message);
  } finally {
    voiceBusy = false;
    renderVoiceStatus();
  }
}

function applyVoiceLevel(payload: VoiceLevelPayload): void {
  if (privacyState.privateMode) return;
  const level = Number.isFinite(payload.level)
    ? Math.min(100, Math.max(0, payload.level))
    : 0;
  const capturedMs = Number.isFinite(payload.capturedMs)
    ? Math.max(0, payload.capturedMs)
    : 0;
  voiceCapturedMs = capturedMs;
  voiceLevelFill.style.transform = `scaleX(${level / 100})`;
  voiceLevel.setAttribute("aria-valuenow", String(Math.round(level)));
  voiceTimer.textContent = `${formatVoiceClock(capturedMs)} / ${formatVoiceClock(voiceMaxDurationMs())}`;
}

function handleVoiceStateEvent(payload: VoiceStatePayload): void {
  if (privacyState.privateMode) return;
  const next = normalizeVoiceState(payload.status);
  const wasListening = normalizeVoiceState(voiceStatus.status) === "listening";
  if (next === "idle" || next === "error") {
    voiceStatus = {
      ...voiceStatus,
      status: next,
      detail: payload.detail ?? voiceStatus.detail,
      error: payload.error ?? null,
      capturing: false,
    };
    voiceLocalError = next === "error" ? payload.error ?? payload.detail ?? null : null;
    if (next === "idle") voiceCapturedMs = 0;
    renderVoiceStatus();
    void loadVoiceStatus();
    return;
  }
  voiceLocalError = null;
  voiceStatus = {
    ...voiceStatus,
    status: next,
    detail: payload.detail ?? voiceStatus.detail,
    error: null,
    capturing: next === "listening",
    lastTranscript: next === "listening" ? null : voiceStatus.lastTranscript,
  };
  if (next === "listening" && !wasListening) {
    voiceLiveTranscript = "";
    voiceCapturedMs = 0;
    voiceLevelFill.style.transform = "scaleX(0)";
    voiceLevel.setAttribute("aria-valuenow", "0");
  }
  renderVoiceStatus();
}

function handleVoiceTranscriptEvent(payload: VoiceTranscriptPayload): void {
  // Fail closed: never store, display, inject or plan from a transcript while private mode is on.
  if (privacyState.privateMode) return;
  const text = (payload.text ?? "").trim();
  if (payload.error) {
    voiceLocalError = payload.error;
    renderVoiceStatus();
    showToast(`Transcrição de voz falhou: ${payload.error}`);
    return;
  }
  voiceLiveTranscript = text;
  if (!payload.isFinal) {
    renderVoiceStatus();
    return;
  }
  if (text) {
    voiceStatus = { ...voiceStatus, lastTranscript: text };
  }
  renderVoiceStatus();
  if (!text) return;
  promptInput.value = text.slice(0, 2000);
  updatePromptCount();
  if (!planRunning && !planExecuting && !privacyState.privateMode) {
    void runPlan();
  } else {
    showToast("Transcrição inserida no campo; plano não iniciado automaticamente agora.");
  }
}

async function setupVoiceEvents(): Promise<void> {
  if (!isTauri || voiceEventsReady) return;
  voiceEventsReady = true;
  try {
    await listen<VoiceStatePayload>("voice://state", (event) => {
      handleVoiceStateEvent(event.payload);
    });
    await listen<VoiceLevelPayload>("voice://level", (event) => {
      applyVoiceLevel(event.payload);
    });
    await listen<VoiceTranscriptPayload>("voice://transcript", (event) => {
      handleVoiceTranscriptEvent(event.payload);
    });
  } catch (error) {
    voiceEventsReady = false;
    console.warn("Voice listeners unavailable:", String(error));
  }
}

function renderSttOutput(message: string, isError: boolean): void {
  sttOutput.hidden = false;
  sttOutput.classList.toggle("error", isError);
  sttOutput.textContent = message;
}

async function saveSttKey(): Promise<void> {
  if (sttBusy) return;
  const key = sttKeyInput.value.trim();
  if (!key) {
    showToast("Informe a chave do provedor STT antes de salvar.");
    sttKeyInput.focus();
    return;
  }
  if (!isTauri) {
    showToast("A chave STT só pode ser salva no cofre do Windows dentro do app desktop.");
    return;
  }
  sttBusy = true;
  refreshSttButtons();
  try {
    const status = await invoke<VoiceStatus>("save_stt_api_key", { key });
    sttKeyInput.value = "";
    applyVoiceStatus(status);
    const message =
      status.sttSource === "env"
        ? "Chave STT salva no cofre, mas STT_API_KEY no ambiente continua tendo prioridade."
        : "Chave STT salva no Windows Credential Manager.";
    renderSttOutput(message, false);
    showToast(message);
  } catch (error) {
    sttKeyInput.value = "";
    const message = `Falha ao salvar a chave STT: ${String(error)}`;
    renderSttOutput(message, true);
    showToast(message);
  } finally {
    sttBusy = false;
    refreshSttButtons();
  }
}

async function clearSttKey(): Promise<void> {
  if (sttBusy) return;
  if (!isTauri) {
    showToast("O cofre do Windows só está disponível no app desktop.");
    return;
  }
  if (voiceStatus.sttSource !== "store") return;
  sttBusy = true;
  refreshSttButtons();
  try {
    const status = await invoke<VoiceStatus>("clear_stt_api_key");
    applyVoiceStatus(status);
    const message =
      status.sttConfigured && status.sttSource === "env"
        ? "Chave STT removida do cofre; STT_API_KEY no ambiente continua ativa."
        : "Chave STT removida do cofre do Windows.";
    renderSttOutput(message, false);
    showToast(message);
  } catch (error) {
    const message = `Falha ao remover a chave STT: ${String(error)}`;
    renderSttOutput(message, true);
    showToast(message);
  } finally {
    sttBusy = false;
    refreshSttButtons();
  }
}

/* ---------- Voz: configurações offline/API, modelo e transcrição parcial ---------- */

const VOICE_DESKTOP_ONLY_MESSAGE = "Disponível apenas no app desktop.";

function normalizeVoiceSettingsView(raw: VoiceSettingsView | null | undefined): VoiceSettingsView {
  const fallback = mockVoiceSettings();
  const rawModels = Array.isArray(raw?.models) ? raw.models : [];
  const models: VoiceModelOption[] = [];
  const seen = new Set<string>();
  for (const entry of rawModels) {
    if (!entry || typeof entry.id !== "string") continue;
    const id = entry.id.trim();
    if (!id || seen.has(id)) continue;
    seen.add(id);
    const label =
      typeof entry.label === "string" && entry.label.trim() ? entry.label.trim() : id;
    const size = Number(entry.sizeMb);
    models.push({
      id,
      label,
      sizeMb: Number.isFinite(size) && size > 0 ? size : 0,
      downloaded: Boolean(entry.downloaded),
    });
  }
  const rawOfflineModel =
    typeof raw?.offlineModel === "string" ? raw.offlineModel.trim() : "";
  const offlineModel =
    rawOfflineModel || models[0]?.id || fallback.offlineModel;
  return {
    mode: normalizeVoiceMode(raw?.mode),
    offlineModel,
    partialEnabled: Boolean(raw?.partialEnabled),
    engineReady: Boolean(raw?.engineReady),
    models,
    detail: typeof raw?.detail === "string" ? raw.detail.trim() : "",
  };
}

function formatVoiceModelLabel(model: VoiceModelOption): string {
  const label = model.label.trim() || model.id;
  if (!Number.isFinite(model.sizeMb) || model.sizeMb <= 0) return label;
  return `${label} · ${Math.round(model.sizeMb)} MB`;
}

function clampPercent(value: number): number {
  if (!Number.isFinite(value)) return 0;
  return Math.min(100, Math.max(0, value));
}

function hideVoiceModelProgress(): void {
  voiceModelProgress.hidden = true;
  voiceModelProgress.classList.remove("error");
  voiceModelProgressFill.style.width = "0%";
  voiceModelProgressText.classList.remove("error");
  voiceModelProgressText.textContent = "";
}

function setVoiceModelProgressUi(text: string, percent: number, isError: boolean): void {
  voiceModelProgress.hidden = false;
  voiceModelProgress.classList.toggle("error", isError);
  voiceModelProgressFill.style.width = `${clampPercent(percent)}%`;
  voiceModelProgressText.classList.toggle("error", isError);
  voiceModelProgressText.textContent = text;
}

function voiceProgressPercent(payload: VoiceModelProgressPayload): number {
  const percent = Number(payload.percent);
  if (Number.isFinite(percent) && percent > 0) return clampPercent(percent);
  const total = Number(payload.totalBytes);
  const downloaded = Number(payload.downloadedBytes);
  if (Number.isFinite(total) && total > 0 && Number.isFinite(downloaded)) {
    return clampPercent((downloaded / total) * 100);
  }
  return Number.isFinite(percent) ? clampPercent(percent) : 0;
}

function voiceProgressLabel(payload: VoiceModelProgressPayload): string {
  const stage = (payload.stage ?? "").trim().toLowerCase();
  const pct = Math.round(voiceProgressPercent(payload));
  const errorText = (payload.error ?? "").trim();
  const message = (payload.message ?? "").trim();
  if (stage === "error" || errorText) {
    return errorText || message || "Falha no download do modelo.";
  }
  if (stage === "done") return message || "Download concluído.";
  if (stage === "extract") return "Extraindo...";
  if (stage === "engine") {
    return pct > 0 ? `Baixando motor... ${pct}%` : "Baixando motor...";
  }
  if (stage === "model") return `Baixando modelo... ${pct}%`;
  return message || "Baixando...";
}

function renderVoiceSettings(): void {
  const settings = voiceSettings;
  const mode = normalizeVoiceMode(settings.mode);
  voiceModeSelect.value = mode;
  voicePartialToggle.checked = Boolean(settings.partialEnabled);
  voiceOfflineSection.hidden = mode !== "offline";
  voiceApiSection.hidden = mode !== "api";

  const models = Array.isArray(settings.models) ? settings.models : [];
  voiceOfflineModel.replaceChildren();
  for (const model of models) {
    const option = document.createElement("option");
    option.value = model.id;
    option.textContent = formatVoiceModelLabel(model);
    voiceOfflineModel.appendChild(option);
  }
  const preferred = (settings.offlineModel ?? "").trim();
  const selectedId = models.some((model) => model.id === preferred)
    ? preferred
    : models[0]?.id ?? "";
  if (selectedId) {
    voiceOfflineModel.value = selectedId;
  }

  const selected = models.find((model) => model.id === selectedId) ?? null;
  const downloaded = Boolean(selected?.downloaded);
  const engineReady = Boolean(settings.engineReady);
  const ready = downloaded && engineReady;
  const detail = (settings.detail ?? "").trim();
  const downloading = voiceModelDownloadBusy;

  if (downloading) {
    voiceModelStatus.textContent = "Baixando...";
    voiceModelStatus.className = "key-state warn";
  } else if (downloaded) {
    if (engineReady) {
      voiceModelStatus.textContent = "Baixado";
      voiceModelStatus.className = "key-state ok";
    } else {
      voiceModelStatus.textContent = detail || "Baixado · motor não pronto";
      voiceModelStatus.className = "key-state warn";
    }
  } else {
    voiceModelStatus.textContent = "Não baixado";
    voiceModelStatus.className = "key-state warn";
  }
  voiceModelStatus.title = detail;

  const controlsBusy = voiceSettingsBusy || voiceModelDownloadBusy;
  voiceModeSelect.disabled = controlsBusy;
  voicePartialToggle.disabled = controlsBusy;
  voiceOfflineModel.disabled = controlsBusy || models.length === 0;
  voiceModelDownloadBtn.disabled = controlsBusy || ready;
  voiceModelDownloadBtn.hidden = ready && !voiceModelDownloadBusy;
  voiceModelDownloadBtn.textContent = voiceModelDownloadBusy
    ? "Baixando..."
    : "Baixar modelo (grátis)";

  if (mode !== "offline" && !voiceModelDownloadBusy) {
    hideVoiceModelProgress();
  }
}

async function loadVoiceSettings(): Promise<void> {
  if (!isTauri) {
    if (!voiceSettingsLoaded) {
      voiceSettings = mockVoiceSettings();
      voiceSettingsLoaded = true;
    }
    renderVoiceSettings();
    renderVoiceStatus();
    return;
  }
  const generation = ++voiceSettingsGeneration;
  try {
    const settings = await invoke<VoiceSettingsView>("get_voice_settings");
    if (generation !== voiceSettingsGeneration) return;
    voiceSettings = normalizeVoiceSettingsView(settings);
    voiceSettingsLoaded = true;
    renderVoiceSettings();
    renderVoiceStatus();
  } catch (error) {
    if (generation !== voiceSettingsGeneration) return;
    if (!voiceSettingsLoaded) {
      voiceSettings = {
        ...mockVoiceSettings(),
        detail: `Falha ao ler as configurações de voz: ${String(error)}`,
      };
    }
    renderVoiceSettings();
    showToast(`Falha ao ler as configurações de voz: ${String(error)}`);
  }
}

async function updateVoiceSettingsFromControls(): Promise<void> {
  if (voiceModelDownloadBusy || voiceSettingsBusy) {
    renderVoiceSettings();
    return;
  }
  const mode = normalizeVoiceMode(voiceModeSelect.value);
  const offlineModel = voiceOfflineModel.value || voiceSettings.offlineModel;
  const partialEnabled = voicePartialToggle.checked;
  if (!isTauri) {
    voiceSettings = {
      ...voiceSettings,
      mode,
      offlineModel,
      partialEnabled,
    };
    renderVoiceSettings();
    renderVoiceStatus();
    return;
  }
  voiceSettingsBusy = true;
  renderVoiceSettings();
  try {
    const updated = await invoke<VoiceSettingsView>("set_voice_settings", {
      mode,
      offlineModel,
      partialEnabled,
    });
    voiceSettings = normalizeVoiceSettingsView(updated);
    voiceSettingsLoaded = true;
    renderVoiceSettings();
    renderVoiceStatus();
    void loadVoiceStatus();
  } catch (error) {
    const message = `Falha ao salvar configurações de voz: ${String(error)}`;
    renderSttOutput(message, true);
    showToast(message);
    renderVoiceSettings();
    void loadVoiceSettings();
  } finally {
    voiceSettingsBusy = false;
    renderVoiceSettings();
  }
}

function handleVoiceModelProgressEvent(payload: VoiceModelProgressPayload): void {
  if (!payload || !voiceModelDownloadBusy || !voiceModelDownloadModel) return;
  const model = String(payload.model ?? "").trim();
  if (model && model !== voiceModelDownloadModel) return;
  const normalized: VoiceModelProgressPayload = {
    model: model || voiceModelDownloadModel,
    stage: String(payload.stage ?? ""),
    downloadedBytes: Number(payload.downloadedBytes) || 0,
    totalBytes: Number(payload.totalBytes) || 0,
    percent: Number(payload.percent) || 0,
    message: String(payload.message ?? ""),
    error: payload.error ? String(payload.error) : null,
  };
  voiceModelProgressState = normalized;
  const isError =
    normalized.stage.toLowerCase() === "error" || Boolean(normalized.error);
  setVoiceModelProgressUi(
    voiceProgressLabel(normalized),
    voiceProgressPercent(normalized),
    isError,
  );
}

async function downloadVoiceModel(): Promise<void> {
  if (voiceModelDownloadBusy) return;
  if (voiceSettingsBusy) {
    showToast("Aguarde salvar as configurações de voz antes de baixar o modelo.");
    return;
  }
  const model = (voiceOfflineModel.value || voiceSettings.offlineModel || "").trim();
  if (!model) {
    showToast("Selecione um modelo offline antes de baixar.");
    return;
  }
  if (!isTauri) {
    voiceModelProgressState = null;
    setVoiceModelProgressUi(VOICE_DESKTOP_ONLY_MESSAGE, 0, true);
    showToast(VOICE_DESKTOP_ONLY_MESSAGE);
    return;
  }
  const selected = voiceSettings.models.find((item) => item.id === model);
  if (selected?.downloaded && voiceSettings.engineReady) {
    showToast("Modelo já baixado.");
    renderVoiceSettings();
    return;
  }
  voiceModelDownloadBusy = true;
  voiceModelDownloadModel = model;
  voiceModelProgressState = null;
  setVoiceModelProgressUi("Iniciando download...", 0, false);
  renderVoiceSettings();
  let outcomeOk = false;
  let outcomeIsError = false;
  let outcomeMessage = "";
  try {
    const outcome = await invoke<VoiceModelOutcome>("download_voice_model", { model });
    const status = String(outcome?.status ?? "").trim().toLowerCase();
    outcomeOk = status === "downloaded" || status === "already_downloaded";
    outcomeIsError = !outcomeOk && status !== "cancelled";
    outcomeMessage =
      String(outcome?.message ?? "").trim() ||
      (outcomeOk
        ? "Modelo baixado."
        : `Download não concluído (${outcome?.status ?? "desconhecido"}).`);
  } catch (error) {
    outcomeIsError = true;
    outcomeMessage = `Falha ao baixar o modelo: ${String(error)}`;
  }
  try {
    await loadVoiceSettings();
    await loadVoiceStatus();
  } finally {
    voiceModelDownloadBusy = false;
    voiceModelDownloadModel = null;
    if (outcomeOk) {
      hideVoiceModelProgress();
      voiceModelProgressState = null;
      showToast(outcomeMessage || "Modelo baixado.");
    } else {
      const pct = voiceModelProgressState
        ? voiceProgressPercent(voiceModelProgressState)
        : 0;
      setVoiceModelProgressUi(outcomeMessage, pct, outcomeIsError);
      renderSttOutput(outcomeMessage, outcomeIsError);
      showToast(outcomeMessage);
    }
    renderVoiceSettings();
  }
}

async function setupVoiceModelEvents(): Promise<void> {
  if (!isTauri || voiceModelEventsReady) return;
  voiceModelEventsReady = true;
  try {
    await listen<VoiceModelProgressPayload>("voice://model-progress", (event) => {
      handleVoiceModelProgressEvent(event.payload);
    });
  } catch (error) {
    voiceModelEventsReady = false;
    console.warn("Voice model progress listener unavailable:", String(error));
  }
}

/* ---------- Onboarding ---------- */

function appendOnboardingStep(
  container: HTMLElement,
  state: "ready" | "warn",
  label: string,
  detail: string,
): void {
  const item = document.createElement("li");
  item.className = `onboarding-step ${state}`;
  const dot = document.createElement("span");
  dot.className = "onboarding-step-dot";
  dot.setAttribute("aria-hidden", "true");
  const body = document.createElement("div");
  body.className = "onboarding-step-body";
  const title = document.createElement("strong");
  title.textContent = label;
  const text = document.createElement("span");
  text.textContent = detail;
  body.append(title, text);
  item.append(dot, body);
  container.appendChild(item);
}

function renderOnboardingChecklist(status: OnboardingStatus): void {
  onboardingSteps.innerHTML = "";
  const mode = normalizeExecutionMode(status.executionMode, status.previewOnly);
  const modeLabel =
    mode === "preview"
      ? "Preview"
      : mode === "guide"
        ? "Guide"
        : mode === "background"
          ? "Background"
          : "Drive";
  const modeDetail =
    mode === "preview"
      ? "Preview é o padrão: nada é executado sem aprovação explícita."
      : mode === "guide"
        ? "Guide destaca passos no overlay sem executar nada."
        : mode === "background"
          ? "Background usa UI Automation sem mover o mouse; cada passo exige aprovação."
          : "Drive executa input real somente com aprovação explícita por passo.";
  appendOnboardingStep(
    onboardingSteps,
    mode === "preview" || mode === "guide" ? "ready" : "warn",
    `Modo de execução: ${modeLabel}`,
    modeDetail,
  );

  const keyPresent = status.apiKeyPresent;
  const keySource = status.apiKeySource;
  appendOnboardingStep(
    onboardingSteps,
    keyPresent ? "ready" : "warn",
    keyPresent ? "Chave DeepSeek configurada" : "Chave DeepSeek ausente",
    keyPresent
      ? keySource === "env"
        ? "Detectada em DEEPSEEK_API_KEY (ambiente)."
        : "Salva no cofre do Windows Credential Manager."
      : "Defina DEEPSEEK_API_KEY ou configure em Configuração.",
  );

  const hotkeyReady = status.globalHotkey.trim() === "Ctrl+Alt+Q";
  const hotkeyText = hotkeyReady ? status.globalHotkey : "Atalho global não registrado";
  const hooksText = status.hooksReady
    ? "hooks ativos"
    : status.hooksDetail || "hooks de baixo nível indisponíveis";
  appendOnboardingStep(
    onboardingSteps,
    hotkeyReady && status.hooksReady ? "ready" : "warn",
    "Parada global e hooks de entrada",
    `${hotkeyText} · ${hooksText}`,
  );
}

function onboardingFocusableElements(): HTMLElement[] {
  const selector =
    'button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])';
  return Array.from(onboardingCard.querySelectorAll<HTMLElement>(selector)).filter(
    (element) =>
      !element.hasAttribute("disabled") &&
      !element.hidden &&
      element.getAttribute("aria-hidden") !== "true" &&
      element.getClientRects().length > 0,
  );
}

function trapOnboardingFocus(event: KeyboardEvent): void {
  const focusables = onboardingFocusableElements();
  if (focusables.length === 0) {
    event.preventDefault();
    return;
  }
  const first = focusables[0];
  const last = focusables[focusables.length - 1];
  const active = document.activeElement;
  const outside = !(active instanceof Node) || !onboardingCard.contains(active);
  if (event.shiftKey) {
    if (outside || active === first) {
      event.preventDefault();
      last.focus();
    }
  } else if (outside || active === last) {
    event.preventDefault();
    first.focus();
  }
}

function showOnboarding(): void {
  if (onboardingBackdrop.hidden) {
    const active = document.activeElement;
    onboardingPreviousFocus = active instanceof HTMLElement ? active : null;
    appShell?.setAttribute("inert", "");
  }
  onboardingBackdrop.hidden = false;
  onboardingCompleteBtn.focus();
}

function hideOnboarding(): void {
  const wasVisible = !onboardingBackdrop.hidden;
  onboardingBackdrop.hidden = true;
  appShell?.removeAttribute("inert");
  if (!wasVisible) return;
  const target = onboardingPreviousFocus;
  onboardingPreviousFocus = null;
  if (target && target.isConnected) {
    target.focus();
  } else {
    promptInput.focus();
  }
}

function applyOnboardingStatus(status: OnboardingStatus): void {
  renderOnboardingChecklist(status);
  if (status.completed || onboardingDismissedForSession) {
    hideOnboarding();
  } else {
    showOnboarding();
  }
}

async function loadOnboardingStatus(): Promise<void> {
  try {
    const status = isTauri
      ? await invoke<OnboardingStatus>("get_onboarding_status")
      : mockOnboardingStatus();
    applyOnboardingStatus(status);
  } catch (error) {
    showToast(`Não foi possível ler a configuração inicial: ${String(error)}`);
  }
}

async function refreshOnboardingStatusIfVisible(): Promise<void> {
  if (!isTauri || onboardingBackdrop.hidden) return;
  try {
    const status = await invoke<OnboardingStatus>("get_onboarding_status");
    if (status.completed) {
      hideOnboarding();
      return;
    }
    renderOnboardingChecklist(status);
  } catch {
    // Mantém o checklist atual se a atualização falhar.
  }
}

function dismissOnboardingForSession(): void {
  onboardingDismissedForSession = true;
  hideOnboarding();
}

async function completeOnboarding(): Promise<void> {
  if (onboardingBusy) return;
  onboardingBusy = true;
  onboardingCompleteBtn.disabled = true;
  onboardingDismissBtn.disabled = true;
  const originalLabel = onboardingCompleteBtn.textContent ?? "Concluir configuração";
  onboardingCompleteBtn.textContent = "Salvando...";
  try {
    const status = isTauri
      ? await invoke<OnboardingStatus>("set_onboarding_completed", { completed: true })
      : mockOnboardingStatus();
    renderOnboardingChecklist(status);
    onboardingDismissedForSession = false;
    hideOnboarding();
    showToast("Configuração inicial concluída. Bom uso do MultiDive AI!");
  } catch (error) {
    showToast(`Não foi possível concluir a configuração: ${String(error)}`);
  } finally {
    onboardingBusy = false;
    onboardingCompleteBtn.disabled = false;
    onboardingDismissBtn.disabled = false;
    onboardingCompleteBtn.textContent = originalLabel;
    if (!onboardingBackdrop.hidden) {
      onboardingCompleteBtn.focus();
    }
  }
}

/* ---------- Configurações (modal) + permissões do agente ---------- */

function settingsFocusableElements(): HTMLElement[] {
  const selector =
    'button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])';
  return Array.from(settingsCard.querySelectorAll<HTMLElement>(selector)).filter(
    (element) =>
      !element.hasAttribute("disabled") &&
      !element.hidden &&
      element.getAttribute("aria-hidden") !== "true" &&
      element.closest("details:not([open])") === null &&
      element.getClientRects().length > 0,
  );
}

function trapSettingsFocus(event: KeyboardEvent): void {
  const focusables = settingsFocusableElements();
  if (focusables.length === 0) {
    event.preventDefault();
    return;
  }
  const first = focusables[0];
  const last = focusables[focusables.length - 1];
  const active = document.activeElement;
  const outside = !(active instanceof Node) || !settingsCard.contains(active);
  if (event.shiftKey) {
    if (outside || active === first) {
      event.preventDefault();
      last.focus();
    }
  } else if (outside || active === last) {
    event.preventDefault();
    first.focus();
  }
}

function openSettings(): void {
  if (!settingsBackdrop.hidden) return;
  const active = document.activeElement;
  settingsPreviousFocus = active instanceof HTMLElement ? active : null;
  settingsBackdrop.hidden = false;
  appShell?.setAttribute("inert", "");
  settingsCloseBtn.focus();
  void loadAgentTargets();
  void loadVoiceSettings();
}

function closeSettings(): void {
  const wasVisible = !settingsBackdrop.hidden;
  settingsBackdrop.hidden = true;
  appShell?.removeAttribute("inert");
  if (!wasVisible) return;
  const target = settingsPreviousFocus;
  settingsPreviousFocus = null;
  if (target && target.isConnected) {
    target.focus();
  } else {
    settingsBtn.focus();
  }
}

function permissionMessage(message: string, isError: boolean): void {
  permissionOutput.hidden = false;
  permissionOutput.classList.toggle("error", isError);
  permissionOutput.textContent = message;
}

function normalizeAgentPermissions(raw: AgentPermissions | null | undefined): AgentPermissions {
  const allowedMonitor =
    typeof raw?.allowedMonitor === "string" && raw.allowedMonitor.trim()
      ? raw.allowedMonitor
      : null;
  // Fail closed: only an explicit `true` permits every app.
  const allowAllApps = raw?.allowAllApps === true;
  const allowedTargets: AgentTargetPermission[] = [];
  if (!allowAllApps) {
    const seen = new Set<string>();
    const entries = Array.isArray(raw?.allowedTargets) ? raw.allowedTargets : [];
    for (const entry of entries) {
      if (!entry || typeof entry.processName !== "string") continue;
      const processName = entry.processName.trim();
      if (!processName) continue;
      const title = typeof entry.title === "string" && entry.title.trim() ? entry.title : null;
      const key = `${processName.toLowerCase()}\u0000${(title ?? "").toLowerCase()}`;
      if (seen.has(key)) continue;
      seen.add(key);
      allowedTargets.push({ processName, title });
    }
  }
  return { allowedMonitor, allowedTargets, allowAllApps };
}

function permissionTargetKey(target: AgentTargetPermission): string {
  return `${target.processName.toLowerCase()}\u0000${(target.title ?? "").toLowerCase()}`;
}

function currentPermissions(): AgentPermissions {
  return normalizeAgentPermissions(agentTargets?.permissions);
}

function appendPermissionEmpty(container: HTMLElement, message: string): void {
  const empty = document.createElement("p");
  empty.className = "permission-empty";
  empty.textContent = message;
  container.appendChild(empty);
}

function renderPermissionScreens(permissions: AgentPermissions): void {
  permissionScreens.replaceChildren();
  if (!isTauri) {
    appendPermissionEmpty(permissionScreens, DESKTOP_ONLY_MESSAGE);
    return;
  }
  const monitors = agentTargets?.monitors ?? [];
  const options: Array<{ value: string | null; label: string; detail: string }> = [
    { value: null, label: "Qualquer tela", detail: "Sem restrição de monitor" },
  ];
  for (const monitor of monitors) {
    const name = (monitor.name ?? "").trim() || monitor.id;
    options.push({
      value: monitor.id,
      label: monitor.primary ? `${name} (principal)` : name,
      detail: `${monitor.width}×${monitor.height}`,
    });
  }
  for (const option of options) {
    const button = document.createElement("button");
    button.type = "button";
    button.className = "permission-option";
    button.setAttribute("role", "radio");
    const selected = (permissions.allowedMonitor ?? null) === option.value;
    button.setAttribute("aria-checked", String(selected));
    button.classList.toggle("selected", selected);
    button.disabled = permissionsBusy;
    const label = document.createElement("strong");
    label.textContent = option.label;
    const detail = document.createElement("span");
    detail.textContent = option.detail;
    button.append(label, detail);
    button.addEventListener("click", () => {
      if (permissionsBusy) return;
      if ((currentPermissions().allowedMonitor ?? null) === option.value) return;
      void saveAgentPermissions({ ...currentPermissions(), allowedMonitor: option.value });
    });
    permissionScreens.appendChild(button);
  }
}

function permissionModeHintText(permissions: AgentPermissions): string {
  if (permissionsBusy && !permissionsLoaded) {
    return "Carregando permissões...";
  }
  if (permissions.allowAllApps) {
    return "Qualquer app aberto ou que o agente abrir está permitido. Apps excluídos e modo privado continuam bloqueados.";
  }
  if (permissions.allowedTargets.length === 0) {
    return "Nenhum app permitido — selecione abaixo.";
  }
  return "Somente os apps/janelas selecionados estão permitidos.";
}

function renderPermissionAppsMode(permissions: AgentPermissions): void {
  const allowAll = permissions.allowAllApps;
  const showSelectedHint = !permissionsBusy || permissionsLoaded;
  permissionAllowAllBtn.classList.toggle("active", allowAll);
  permissionAllowAllBtn.setAttribute("aria-pressed", String(allowAll));
  permissionAllowAllBtn.disabled = permissionsBusy;
  permissionDenyAllBtn.classList.toggle("active", !allowAll);
  permissionDenyAllBtn.setAttribute("aria-pressed", String(!allowAll));
  permissionDenyAllBtn.disabled = permissionsBusy;
  permissionModeHint.textContent = permissionModeHintText(permissions);
  permissionModeHint.classList.toggle(
    "warn",
    showSelectedHint && !allowAll && permissions.allowedTargets.length === 0,
  );
}

function renderPermissionWindows(permissions: AgentPermissions): void {
  permissionWindows.replaceChildren();
  if (!isTauri) {
    appendPermissionEmpty(permissionWindows, DESKTOP_ONLY_MESSAGE);
    return;
  }
  if (permissionsBusy && !permissionsLoaded) {
    appendPermissionEmpty(permissionWindows, "Carregando alvos...");
    return;
  }
  const windows = agentTargets?.windows ?? [];
  if (windows.length === 0) {
    appendPermissionEmpty(permissionWindows, "Nenhuma janela aberta encontrada.");
    return;
  }
  const allowAll = permissions.allowAllApps;
  for (const win of windows) {
    const processName = (win.processName ?? "").trim();
    if (!processName) continue;
    const titleText = (win.title ?? "").trim();
    const row = document.createElement("div");
    row.className = "permission-window";

    const info = document.createElement("div");
    info.className = "permission-window-info";
    const title = document.createElement("strong");
    title.className = "permission-window-title";
    title.textContent = titleText || processName;
    title.title = titleText || processName;
    const proc = document.createElement("span");
    proc.className = "permission-window-proc";
    proc.textContent = `${processName}${win.browser ? " · navegador" : ""}${win.pid ? ` · PID ${win.pid}` : ""}`;
    info.append(title, proc);

    const actions = document.createElement("div");
    actions.className = "permission-window-actions";

    const button = document.createElement("button");
    button.type = "button";
    button.className = "ghost-btn permission-add-btn";
    if (allowAll) {
      button.disabled = true;
      button.textContent = "Permitido";
      button.title = "Permitido porque a opção Permitir tudo está ativa";
    } else {
      const target: AgentTargetPermission =
        win.browser && titleText
          ? { processName, title: titleText }
          : { processName, title: null };
      const targetKey = permissionTargetKey(target);
      const allowed = permissions.allowedTargets.some(
        (entry) => permissionTargetKey(entry) === targetKey,
      );
      button.disabled = permissionsBusy;
      button.classList.toggle("permitted", allowed);
      button.setAttribute("aria-pressed", String(allowed));
      button.textContent = allowed ? "Permitido ✓" : "Permitir";
      button.title = allowed
        ? "Clique para remover a permissão deste alvo"
        : "Clique para permitir este alvo";
      button.addEventListener("click", () => {
        void toggleAllowedTarget(target);
      });
    }
    actions.appendChild(button);

    row.append(info, actions);
    permissionWindows.appendChild(row);
  }
}

function renderPermissionAllowed(permissions: AgentPermissions): void {
  permissionAllowed.replaceChildren();
  if (!isTauri) {
    appendPermissionEmpty(permissionAllowed, DESKTOP_ONLY_MESSAGE);
    return;
  }
  if (permissions.allowAllApps) {
    const chip = document.createElement("span");
    chip.className = "permission-chip permission-chip-all";
    const label = document.createElement("span");
    label.textContent = "Todos os apps permitidos";
    chip.appendChild(label);
    permissionAllowed.appendChild(chip);
    return;
  }
  if (permissions.allowedTargets.length === 0) {
    appendPermissionEmpty(permissionAllowed, "Nenhum app selecionado.");
    return;
  }
  for (const target of permissions.allowedTargets) {
    const chip = document.createElement("span");
    chip.className = "permission-chip";
    const label = document.createElement("span");
    label.textContent = target.title
      ? `${target.processName} · ${truncateText(target.title, 48)}`
      : `${target.processName} (app inteiro)`;
    label.title = target.title
      ? `${target.processName} · ${target.title}`
      : `${target.processName} (app inteiro)`;
    const remove = document.createElement("button");
    remove.type = "button";
    remove.textContent = "×";
    remove.disabled = permissionsBusy;
    const description = target.title
      ? `${target.processName} · ${target.title}`
      : `${target.processName} (app inteiro)`;
    remove.title = `Remover permissão de ${description}`;
    remove.setAttribute("aria-label", `Remover permissão de ${description}`);
    remove.addEventListener("click", () => {
      void removeAllowedTarget(target);
    });
    chip.append(label, remove);
    permissionAllowed.appendChild(chip);
  }
}

function renderAgentPermissionsUi(): void {
  const permissions = currentPermissions();
  renderPermissionAppsMode(permissions);
  renderPermissionScreens(permissions);
  renderPermissionWindows(permissions);
  renderPermissionAllowed(permissions);
  permissionRefreshBtn.disabled = permissionsBusy;
}

async function loadAgentTargets(manual = false): Promise<void> {
  if (permissionsBusy) return;
  if (!isTauri) {
    agentTargets = mockAgentTargets();
    permissionsLoaded = true;
    renderAgentPermissionsUi();
    if (manual) showToast(DESKTOP_ONLY_MESSAGE);
    return;
  }
  const generation = ++permissionsGeneration;
  permissionsBusy = true;
  permissionRefreshBtn.disabled = true;
  if (!permissionsLoaded) {
    renderAgentPermissionsUi();
  }
  try {
    const targets = await invoke<AgentTargets>("list_agent_targets");
    if (generation !== permissionsGeneration) return;
    agentTargets = {
      monitors: Array.isArray(targets?.monitors)
        ? targets.monitors.filter((item) => item && typeof item.id === "string")
        : [],
      windows: Array.isArray(targets?.windows)
        ? targets.windows.filter((item) => item && typeof item.processName === "string")
        : [],
      permissions: normalizeAgentPermissions(targets?.permissions),
    };
    permissionsLoaded = true;
    permissionOutput.hidden = true;
    permissionOutput.textContent = "";
  } catch (error) {
    if (generation !== permissionsGeneration) return;
    agentTargets = mockAgentTargets();
    permissionsLoaded = true;
    permissionMessage(`Não foi possível carregar os alvos do agente: ${String(error)}`, true);
  } finally {
    if (generation === permissionsGeneration) {
      permissionsBusy = false;
      permissionRefreshBtn.disabled = false;
      renderAgentPermissionsUi();
    }
  }
}

async function saveAgentPermissions(next: AgentPermissions): Promise<void> {
  if (permissionsBusy) return;
  if (!isTauri) {
    permissionMessage(DESKTOP_ONLY_MESSAGE, true);
    showToast(DESKTOP_ONLY_MESSAGE);
    return;
  }
  const normalized = normalizeAgentPermissions(next);
  permissionsBusy = true;
  renderAgentPermissionsUi();
  permissionRefreshBtn.disabled = true;
  try {
    const saved = await invoke<AgentPermissions>("set_agent_permissions", {
      permissions: normalized,
    });
    if (agentTargets) {
      agentTargets = {
        ...agentTargets,
        permissions: normalizeAgentPermissions(saved ?? normalized),
      };
    }
    permissionOutput.hidden = true;
    permissionOutput.textContent = "";
    showToast("Permissões atualizadas.");
  } catch (error) {
    const message = `Não foi possível salvar as permissões: ${String(error)}`;
    permissionMessage(message, true);
    showToast(message);
  } finally {
    permissionsBusy = false;
    permissionRefreshBtn.disabled = false;
    renderAgentPermissionsUi();
  }
}

async function addAllowedTarget(target: AgentTargetPermission): Promise<void> {
  const permissions = currentPermissions();
  if (permissions.allowAllApps) return;
  const key = permissionTargetKey(target);
  if (permissions.allowedTargets.some((entry) => permissionTargetKey(entry) === key)) return;
  await saveAgentPermissions({
    ...permissions,
    allowAllApps: false,
    allowedTargets: [...permissions.allowedTargets, target],
  });
}

async function removeAllowedTarget(target: AgentTargetPermission): Promise<void> {
  const permissions = currentPermissions();
  if (permissions.allowAllApps) return;
  const key = permissionTargetKey(target);
  await saveAgentPermissions({
    ...permissions,
    allowAllApps: false,
    allowedTargets: permissions.allowedTargets.filter(
      (entry) => permissionTargetKey(entry) !== key,
    ),
  });
}

async function toggleAllowedTarget(target: AgentTargetPermission): Promise<void> {
  if (permissionsBusy) return;
  const permissions = currentPermissions();
  if (permissions.allowAllApps) return;
  const key = permissionTargetKey(target);
  if (permissions.allowedTargets.some((entry) => permissionTargetKey(entry) === key)) {
    await removeAllowedTarget(target);
  } else {
    await addAllowedTarget(target);
  }
}

async function selectAllowAllApps(): Promise<void> {
  if (permissionsBusy) return;
  if (currentPermissions().allowAllApps) return;
  await saveAgentPermissions({ allowedMonitor: null, allowedTargets: [], allowAllApps: true });
}

async function selectSpecificApps(): Promise<void> {
  if (permissionsBusy) return;
  const permissions = currentPermissions();
  if (!permissions.allowAllApps) return;
  await saveAgentPermissions({
    allowedMonitor: permissions.allowedMonitor,
    allowedTargets: [],
    allowAllApps: false,
  });
}

/* ---------- OCM Automação & MCP ---------- */

function refreshMcpButtons(): void {
  const running = mcpState.running;
  mcpStartBtn.disabled = mcpBusy || !mcpLoaded || running;
  mcpStopBtn.disabled = mcpBusy || !mcpLoaded || !running;
  mcpPresetBtn.disabled = mcpBusy || !mcpLoaded || !running;
  mcpPresetRevealBtn.disabled =
    mcpBusy || !mcpLoaded || !running || mcpFullPresetJson === null;
}

function clearMcpPresetOutput(): void {
  mcpFullPresetJson = null;
  mcpPresetOutput.hidden = true;
  mcpPresetOutput.textContent = "";
  mcpPresetOutput.classList.remove("error");
  mcpPresetRevealBtn.hidden = true;
}

function applyMcpStatus(status: McpServerStatus): void {
  mcpState = status;
  mcpLoaded = true;
  mcpTag.textContent = status.running ? "Ativo" : "Desligado";
  mcpTag.className = `tag ${status.running ? "ok" : "muted"}`;
  mcpDot.className = `status-dot ${status.running ? "" : "neutral"}`;
  const parts: string[] = [];
  if (status.detail) parts.push(status.detail);
  if (status.running) {
    if (status.url) parts.push(`URL local: ${status.url}`);
    parts.push(status.tokenConfigured ? "token local configurado" : "token local ausente");
  }
  mcpDetail.textContent = parts.join(" · ") || "Servidor MCP local desligado.";
  if (!status.running) {
    clearMcpPresetOutput();
  }
  refreshMcpButtons();
}

async function loadMcpStatus(): Promise<void> {
  if (!isTauri) {
    applyMcpStatus(mockMcpStatus());
    return;
  }
  const generation = mcpStatusGeneration;
  try {
    const status = await invoke<McpServerStatus>("get_mcp_server_status");
    if (generation !== mcpStatusGeneration) return;
    applyMcpStatus(status);
  } catch (error) {
    if (generation !== mcpStatusGeneration) return;
    applyMcpStatus({
      running: false,
      port: null,
      url: null,
      tokenConfigured: false,
      detail: `Falha ao ler o status do servidor MCP: ${String(error)}`,
    });
    showToast(`Não foi possível ler o status do servidor MCP: ${String(error)}`);
  }
}

async function controlMcpServer(action: "start" | "stop"): Promise<void> {
  if (mcpBusy) return;
  if (!isTauri) {
    applyMcpStatus(mockMcpStatus());
    showToast("O servidor MCP local só funciona dentro do app Tauri no Windows.");
    return;
  }
  if (!mcpLoaded) return;
  mcpBusy = true;
  const generation = ++mcpStatusGeneration;
  refreshMcpButtons();
  const command = action === "start" ? "start_mcp_server" : "stop_mcp_server";
  try {
    const status = await invoke<McpServerStatus>(command);
    if (generation !== mcpStatusGeneration) return;
    applyMcpStatus(status);
    if (action === "start") {
      showToast(
        status.running
          ? `Servidor MCP local iniciado em ${status.url ?? `porta ${status.port ?? "?"}`}.`
          : status.detail || "Servidor MCP local não iniciou.",
      );
    } else {
      showToast(status.running ? "Servidor MCP local ainda ativo." : "Servidor MCP local parado.");
    }
  } catch (error) {
    if (generation !== mcpStatusGeneration) return;
    const message = `Falha ao ${action === "start" ? "iniciar" : "parar"} o servidor MCP: ${String(error)}`;
    applyMcpStatus({ ...mcpState, detail: message });
    showToast(message);
  } finally {
    mcpBusy = false;
    refreshMcpButtons();
  }
}

const MCP_PRESET_REDACTED_WARNING =
  'Preset redigido (sem o token bearer local). Use "Revelar preset completo (contém token)" para ver o token — não compartilhe nem cole em repositórios.';
const MCP_PRESET_FULL_WARNING =
  "AVISO: o JSON abaixo contém o token bearer local do servidor MCP (127.0.0.1). Não compartilhe nem cole em repositórios.";

function revealFullOcmPreset(): void {
  if (!mcpState.running || mcpFullPresetJson === null) {
    showToast("Gere o preset OCM com o servidor MCP ativo antes de revelar o token.");
    return;
  }
  mcpPresetOutput.classList.remove("error");
  mcpPresetOutput.textContent = `${MCP_PRESET_FULL_WARNING}\n\n${mcpFullPresetJson}`;
  mcpPresetOutput.hidden = false;
  mcpPresetRevealBtn.hidden = true;
  showToast("Preset completo exibido com token local — não compartilhe.");
}

async function generateOcmPreset(): Promise<void> {
  if (mcpBusy) return;
  if (!isTauri) {
    showToast("O preset OCM do servidor MCP só está disponível no app Tauri no Windows.");
    return;
  }
  if (!mcpLoaded) return;
  mcpBusy = true;
  const generation = ++mcpStatusGeneration;
  refreshMcpButtons();
  try {
    const preset = await invoke<OcmMcpPresetView>("get_ocm_mcp_preset");
    if (generation !== mcpStatusGeneration) return;
    const header = [`Servidor: ${preset.serverName} · ${preset.url}`];
    if (preset.detail) header.push(preset.detail);
    mcpFullPresetJson = preset.configJson;
    mcpPresetOutput.classList.remove("error");
    mcpPresetOutput.textContent = `${MCP_PRESET_REDACTED_WARNING}\n${header.join(" · ")}\n\n${preset.redactedConfigJson}`;
    mcpPresetOutput.hidden = false;
    mcpPresetRevealBtn.hidden = false;
    showToast("Preset OCM redigido gerado. Use o botão de revelar para exibir o token local.");
  } catch (error) {
    if (generation !== mcpStatusGeneration) return;
    clearMcpPresetOutput();
    mcpPresetOutput.classList.add("error");
    showToast(`Falha ao gerar preset OCM: ${String(error)}`);
  } finally {
    mcpBusy = false;
    refreshMcpButtons();
  }
}

/* ---------- OCM perfis / abertura de projeto ---------- */

const OCM_PROFILE_BUTTON_LABEL = "Executar perfil no OpenCode (Drive)";
const OCM_PROFILE_ARMED_LABEL = "Confirmar perfil OCM";

function disarmProfileApproval(resetText = true): void {
  ocmProfileArmGeneration += 1;
  window.clearTimeout(ocmProfileArmTimer);
  ocmProfileArmTimer = undefined;
  ocmProfileArmed = false;
  ocmProfileApprovalToken = null;
  ocmProfileRunBtn.classList.remove("arm");
  if (resetText && !ocmProfileBusy) {
    ocmProfileRunBtn.textContent = OCM_PROFILE_BUTTON_LABEL;
  }
}

function renderOcmAutomationOutput(message: string, isError: boolean): void {
  ocmAutomationOutput.hidden = false;
  ocmAutomationOutput.classList.toggle("error", isError);
  ocmAutomationOutput.textContent = message;
}

function setOcmProfileBusy(busy: boolean): void {
  ocmProfileBusy = busy;
  ocmProfileSelect.disabled = busy;
  ocmProfileTask.disabled = busy;
  ocmProfileRunBtn.disabled = busy;
}

async function runOcmProfile(): Promise<void> {
  if (ocmProfileBusy) return;
  const profile = ocmProfileSelect.value;
  const taskRaw = ocmProfileTask.value.trim();
  const task = taskRaw.length > 0 ? taskRaw : null;
  const confirmRisk = ocmProfileArmed;
  const confirmationToken = ocmProfileApprovalToken;
  const hadFocus = document.activeElement === ocmProfileRunBtn;
  const generation = ocmProfileArmGeneration;
  window.clearTimeout(ocmProfileArmTimer);
  ocmProfileArmTimer = undefined;
  setOcmProfileBusy(true);
  ocmProfileRunBtn.textContent = confirmRisk ? "Confirmando..." : "Executando...";
  try {
    const outcome = isTauri
      ? await invoke<OcmAutomationOutcome>("run_ocm_window_profile", {
          profile,
          task,
          confirmRisk,
          confirmationToken,
        })
      : mockOcmAutomationOutcome(profile, task);
    if (outcome.status === "needs_confirmation") {
      if (generation !== ocmProfileArmGeneration) {
        renderOcmAutomationOutput(
          "Confirmação do perfil OCM descartada: o modo ou o estado de privacidade mudou durante a solicitação. Execute o perfil novamente.",
          true,
        );
        return;
      }
      const token = outcome.confirmationToken;
      if (typeof token !== "string" || token.length === 0) {
        disarmProfileApproval(false);
        const message = "Resposta de confirmação inválida: token ausente. Execute o perfil novamente.";
        renderOcmAutomationOutput(message, true);
        showToast(message);
        return;
      }
      ocmProfileArmed = true;
      ocmProfileApprovalToken = token;
      ocmProfileRunBtn.classList.add("arm");
      ocmProfileRunBtn.textContent = OCM_PROFILE_ARMED_LABEL;
      const ttl = outcome.expiresInMs && outcome.expiresInMs > 0 ? outcome.expiresInMs : 5000;
      window.clearTimeout(ocmProfileArmTimer);
      ocmProfileArmTimer = window.setTimeout(() => {
        if (generation !== ocmProfileArmGeneration) return;
        disarmProfileApproval();
        renderOcmAutomationOutput(
          "Confirmação do perfil OCM expirada. Clique em Executar perfil no OpenCode (Drive) para gerar uma nova confirmação.",
          true,
        );
      }, ttl);
      renderOcmAutomationOutput(outcome.message, false);
      showToast(outcome.message);
      return;
    }
    if (outcome.status === "executed") {
      disarmProfileApproval();
      const lines = [`$ opencode ${outcome.command}`, outcome.message];
      if (outcome.targetTitle) lines.push(`alvo: ${outcome.targetTitle}`);
      lines.push(`${outcome.durationMs} ms · ${outcome.inputEvents} evento(s) de input`);
      renderOcmAutomationOutput(lines.join("\n"), !outcome.success);
      showToast(outcome.message);
      return;
    }
    disarmProfileApproval();
    const message = outcome.message || `Status do perfil OCM: ${outcome.status}`;
    renderOcmAutomationOutput(message, true);
    showToast(message);
  } catch (error) {
    disarmProfileApproval();
    const message = `Falha ao executar perfil OCM: ${String(error)}`;
    renderOcmAutomationOutput(message, true);
    showToast(message);
  } finally {
    setOcmProfileBusy(false);
    if (
      ocmProfileRunBtn.textContent === "Executando..." ||
      ocmProfileRunBtn.textContent === "Confirmando..."
    ) {
      ocmProfileRunBtn.textContent = ocmProfileArmed
        ? OCM_PROFILE_ARMED_LABEL
        : OCM_PROFILE_BUTTON_LABEL;
    }
    if (hadFocus && !ocmProfileRunBtn.disabled) {
      ocmProfileRunBtn.focus();
    }
  }
}

function renderOcmLaunchOutcome(outcome: OcmLaunchOutcome, isError: boolean): void {
  ocmLaunchOutput.hidden = false;
  ocmLaunchOutput.classList.toggle("error", isError);
  const lines = [
    outcome.message,
    `projeto: ${outcome.projectDir}`,
    `programa: ${outcome.program || "(desconhecido)"} · PID ${outcome.pid} · status: ${outcome.status}`,
  ].filter(Boolean);
  ocmLaunchOutput.textContent = lines.join("\n");
}

async function launchOcmProject(): Promise<void> {
  if (ocmLaunchBusy) return;
  const projectDir = ocmProjectDir.value.trim();
  if (!projectDir) {
    ocmLaunchOutput.hidden = true;
    ocmLaunchOutput.textContent = "";
    ocmLaunchOutput.classList.remove("error");
    showToast("Informe o caminho absoluto do projeto (ex.: C:\\projetos\\meu-app).");
    ocmProjectDir.focus();
    return;
  }
  ocmLaunchBusy = true;
  ocmProjectDir.disabled = true;
  ocmProjectLaunchBtn.disabled = true;
  const originalLabel = ocmProjectLaunchBtn.textContent ?? "Abrir no OpenCode";
  ocmProjectLaunchBtn.textContent = "Abrindo...";
  try {
    const outcome = isTauri
      ? await invoke<OcmLaunchOutcome>("launch_ocm_project", { projectDir })
      : mockOcmLaunchOutcome(projectDir);
    const ok = outcome.pid > 0;
    renderOcmLaunchOutcome(outcome, !ok);
    showToast(
      ok
        ? outcome.message ||
            `OpenCode aberto para ${truncateText(outcome.projectDir, 80)} (${outcome.program}, PID ${outcome.pid}).`
        : outcome.message,
    );
  } catch (error) {
    const message = `Falha ao abrir projeto no OpenCode: ${String(error)}`;
    renderOcmLaunchOutcome(
      { status: "error", projectDir, program: "", pid: 0, message },
      true,
    );
    showToast(message);
  } finally {
    ocmLaunchBusy = false;
    ocmProjectDir.disabled = false;
    ocmProjectLaunchBtn.disabled = false;
    ocmProjectLaunchBtn.textContent = originalLabel;
  }
}

const OCM_NATIVE_BUTTON_LABEL = "Executar no OpenCode";
const OCM_NATIVE_BUSY_LABEL = "Executando OpenCode...";
const OCM_NATIVE_DESKTOP_ONLY_MESSAGE =
  "Execução nativa do OpenCode disponível apenas no app desktop.";

function renderOcmNativeOutput(message: string, isError: boolean): void {
  ocmNativeOutput.hidden = false;
  ocmNativeOutput.classList.toggle("error", isError);
  ocmNativeOutput.textContent = message;
}

function setOcmNativeBusy(busy: boolean): void {
  ocmNativeBusy = busy;
  ocmNativeRunBtn.disabled = busy;
  ocmNativeScreenToggle.disabled = busy;
}

function renderOcmNativeOutcome(outcome: OpenCodeNativeOutcome): void {
  const lines: string[] = [];
  if (outcome.message) lines.push(outcome.message);
  const meta: string[] = [`status: ${outcome.status}`];
  if (typeof outcome.exitCode === "number") meta.push(`exit code: ${outcome.exitCode}`);
  if (typeof outcome.durationMs === "number") meta.push(`${outcome.durationMs} ms`);
  meta.push(outcome.screenContextIncluded ? "contexto da tela: incluído" : "contexto da tela: omitido");
  lines.push(meta.join(" · "));
  if (outcome.commandPreview) lines.push(`$ ${outcome.commandPreview}`);
  const stdout = (outcome.stdout ?? "").trimEnd();
  if (stdout) lines.push("", "stdout:", stdout);
  const stderr = (outcome.stderr ?? "").trimEnd();
  if (stderr) lines.push("", "stderr:", stderr);
  renderOcmNativeOutput(lines.join("\n"), outcome.status !== "executed");
}

async function runOcmNative(): Promise<void> {
  if (ocmNativeBusy) return;
  const projectDir = ocmProjectDir.value.trim();
  if (!projectDir) {
    ocmNativeOutput.hidden = true;
    ocmNativeOutput.textContent = "";
    ocmNativeOutput.classList.remove("error");
    showToast("Informe o caminho absoluto do projeto (ex.: C:\\projetos\\meu-app).");
    ocmProjectDir.focus();
    return;
  }
  if (!isTauri) {
    renderOcmNativeOutput(OCM_NATIVE_DESKTOP_ONLY_MESSAGE, true);
    showToast(OCM_NATIVE_DESKTOP_ONLY_MESSAGE);
    return;
  }
  const profile = ocmProfileSelect.value;
  const taskRaw = ocmProfileTask.value.trim();
  const task = taskRaw.length > 0 ? taskRaw : null;
  const includeScreenContext = ocmNativeScreenToggle.checked;
  const hadFocus = document.activeElement === ocmNativeRunBtn;
  setOcmNativeBusy(true);
  ocmNativeRunBtn.textContent = OCM_NATIVE_BUSY_LABEL;
  ocmNativeOutput.hidden = true;
  ocmNativeOutput.textContent = "";
  ocmNativeOutput.classList.remove("error");
  try {
    const outcome = await invoke<OpenCodeNativeOutcome>("run_opencode_native", {
      projectDir,
      profile,
      task,
      includeScreenContext,
    });
    renderOcmNativeOutcome(outcome);
    showToast(outcome.message || `OpenCode nativo: ${outcome.status}`);
  } catch (error) {
    const message = `Falha ao executar OpenCode (nativo): ${String(error)}`;
    renderOcmNativeOutput(message, true);
    showToast(message);
  } finally {
    setOcmNativeBusy(false);
    ocmNativeRunBtn.textContent = OCM_NATIVE_BUTTON_LABEL;
    if (hadFocus && !ocmNativeRunBtn.disabled) {
      ocmNativeRunBtn.focus();
    }
  }
}

interface PlanPoint {
  x: number;
  y: number;
}

interface PlanStepEvent {
  planId: number;
  clientToken: string;
  sequence: number;
  actionKind: string;
  risk: "safe" | "sensitive" | "destructive" | "blocked" | string;
  verdict: "allow" | "confirm" | "block" | string;
  verdictReason: string | null;
  point: PlanPoint | null;
  text: string | null;
  key: string | null;
  amount: number | null;
  reason: string | null;
}

interface PlanOutcome {
  planId: number;
  ok: boolean;
  error: string | null;
  cancelled: boolean;
  screenshotAttached: boolean;
  model: string;
  durationMs: number;
  steps: PlanStepEvent[];
  narrative: string;
  finishReason: string | null;
  sawDoneMarker: boolean;
  truncated: boolean;
  stoppedByCallback: boolean;
  chunks: number;
  targetTitle: string | null;
}

interface ExecuteOutcome {
  planId: number;
  sequence: number;
  status: "executed" | "needs_confirmation" | string;
  message: string;
  durationMs: number;
  targetTitle: string | null;
  inputEvents: number;
  confirmationToken: string | null;
}

interface CurrentPlan {
  planId: number;
  clientToken: string;
  steps: PlanStepEvent[];
  targetTitle: string | null;
}

const VISION_STOPPED_TEXT = "Visão desligada";
const VISION_RUNNING_TEXT = "O agente está vendo sua tela";

function applyPerceptionState(running: boolean, text?: string): void {
  perceptionRunning = running;
  liveBtn.classList.toggle("running", running);
  liveBtn.setAttribute("aria-pressed", String(running));
  liveBtnLabel.textContent = running ? "Parar Dive AI" : "Iniciar Dive AI";
  visionWarning.hidden = !running;
  liveState.classList.remove("error");
  liveState.classList.toggle("running", running);
  liveState.textContent = running ? "Ativa" : "Desligada";
  if (text !== undefined) {
    liveStatusText.textContent = text;
  } else if (!running) {
    liveStatusText.textContent = VISION_STOPPED_TEXT;
  } else {
    liveStatusText.textContent = VISION_RUNNING_TEXT;
  }
}

function showPerceptionError(message: string): void {
  applyPerceptionState(false, message);
  liveState.classList.add("error");
  liveState.textContent = "Erro";
  visionWarning.hidden = true;
}

function handlePerceptionFrame(): void {
  if (!perceptionRunning) {
    applyPerceptionState(true, VISION_RUNNING_TEXT);
    return;
  }
  liveState.classList.remove("error");
  liveState.classList.add("running");
  liveState.textContent = "Ativa";
  visionWarning.hidden = false;
  liveStatusText.textContent = VISION_RUNNING_TEXT;
}

interface GlobalStopPayload {
  reason: string;
  cancelledPlan: boolean;
  stoppedPerception: boolean;
}

let globalStopEventsReady = false;

async function setupGlobalStopEvents(): Promise<void> {
  if (!isTauri || globalStopEventsReady) return;
  globalStopEventsReady = true;
  try {
    await listen<GlobalStopPayload>("app://global-stop", (event) => {
      const payload = event.payload;
      disarmOcmApproval();
      disarmProfileApproval();
      disarmOcmInstallApproval();
      disarmExecButtons();
      refreshExecUi();
      document
        .querySelectorAll(".plan-step.guided")
        .forEach((item) => item.classList.remove("guided"));
      if (planRunning) {
        planHint.textContent = "Parada global recebida — cancelando plano...";
      }
      void restorePerception();
      void loadVoiceStatus();
      const detail = [
        payload.cancelledPlan ? "plano cancelado" : "",
        payload.stoppedPerception ? "percepção parada" : "",
      ]
        .filter(Boolean)
        .join(" · ");
      showToast(
        `Parada global (${payload.reason})${detail ? `: ${detail}` : ""}.`,
      );
    });
  } catch (error) {
    globalStopEventsReady = false;
    console.warn("Global stop listener unavailable:", String(error));
  }
}

async function setupPerceptionEvents(): Promise<void> {
  if (!isTauri || perceptionEventsReady) return;
  perceptionEventsReady = true;
  try {
    await listen<PerceptionFrameEvent>("perception://frame", () => {
      handlePerceptionFrame();
    });
    await listen<PerceptionEnded>("perception://ended", (event) => {
      const ended = event.payload;
      void invoke<PerceptionStatus>("get_perception_status")
        .then((status) => {
          // Ignore a late `ended` event if a newer session is already running.
          if (status.running) return;
          if (ended.ok) {
            applyPerceptionState(false, VISION_STOPPED_TEXT);
          } else {
            showPerceptionError("A visão do agente parou inesperadamente.");
            showToast("A visão do agente parou inesperadamente.");
          }
        })
        .catch(() => {
          applyPerceptionState(false);
        });
    });
  } catch (error) {
    perceptionEventsReady = false;
    showToast(`Não foi possível preparar a visão do agente: ${String(error)}`);
  }
}

async function restorePerception(): Promise<void> {
  if (!isTauri) {
    applyPerceptionState(false);
    return;
  }
  try {
    const status = await invoke<PerceptionStatus>("get_perception_status");
    if (status.running) {
      applyPerceptionState(true, VISION_RUNNING_TEXT);
    } else if (status.lastError) {
      showPerceptionError("Não foi possível ligar a visão do agente.");
    } else {
      applyPerceptionState(false);
    }
  } catch (error) {
    showToast(`Não foi possível ler o estado da visão: ${String(error)}`);
  }
}

async function togglePerception(): Promise<void> {
  if (!isTauri) {
    showToast("A visão do agente só funciona dentro do app desktop.");
    return;
  }
  liveBtn.disabled = true;
  try {
    if (perceptionRunning) {
      await invoke<PerceptionStatus>("stop_perception");
      applyPerceptionState(false, VISION_STOPPED_TEXT);
      return;
    }
    applyPerceptionState(true, VISION_RUNNING_TEXT);
    try {
      const status = await invoke<PerceptionStatus>("start_perception", {
        config: {
          fps: 4,
          maxEdge: 1280,
          jpegQuality: 78,
          changeThreshold: 4,
          heartbeatMs: 2000,
        },
      });
      if (status.running) {
        applyPerceptionState(true, VISION_RUNNING_TEXT);
      } else {
        applyPerceptionState(false, VISION_STOPPED_TEXT);
      }
    } catch (error) {
      showPerceptionError("Não foi possível ligar a visão do agente.");
      showToast(`Não foi possível ligar a visão do agente: ${String(error)}`);
    }
  } catch (error) {
    showPerceptionError("Não foi possível parar a visão do agente.");
    showToast(`Não foi possível parar a visão do agente: ${String(error)}`);
  } finally {
    liveBtn.disabled = false;
  }
}

const RISK_LABELS: Record<string, string> = {
  safe: "seguro",
  sensitive: "sensível",
  destructive: "destrutivo",
  blocked: "bloqueado",
};

const VERDICT_LABELS: Record<string, string> = {
  allow: "Permitido",
  confirm: "Confirmação",
  block: "Bloqueado",
};

function truncateText(value: string, max: number): string {
  return value.length > max ? `${value.slice(0, max)}…` : value;
}

function describePlanStep(step: PlanStepEvent): string {
  const point = step.point ? `em ${step.point.x}, ${step.point.y}` : "";
  switch (step.actionKind) {
    case "click":
      return `Clique ${point}`.trim();
    case "double_click":
      return `Duplo clique ${point}`.trim();
    case "right_click":
      return `Clique direito ${point}`.trim();
    case "move":
      return `Mover ponteiro para ${point.replace(/^em /, "")}`;
    case "type":
      return `Digitar “${truncateText(step.text ?? "", 120)}”`;
    case "key":
      return `Pressionar tecla ${step.key ?? ""}`;
    case "hotkey":
      return `Atalho ${step.key ?? ""}`;
    case "scroll": {
      const amount = step.amount ?? 0;
      return `Rolar ${point} (${amount < 0 ? "para baixo" : "para cima"}, ${Math.abs(amount)})`.trim();
    }
    case "wait":
      return `Aguardar ${step.amount ?? 0} ms`;
    case "done":
      return "Concluir objetivo";
    case "ask":
      return "Perguntar ao usuário";
    default:
      return step.actionKind;
  }
}

function disarmExecButtons(resetText = true): void {
  window.clearTimeout(execArmTimer);
  execArmTimer = undefined;
  armedExecToken = null;
  if (armedExecButton) {
    armedExecButton.classList.remove("arm");
    armedExecButton.dataset.armed = "false";
    if (resetText && armedExecButton.dataset.executed !== "true") {
      armedExecButton.textContent = "Executar";
    }
    armedExecButton = null;
  }
}

function isBackgroundCapable(actionKind: string): boolean {
  return (
    actionKind === "click" ||
    actionKind === "right_click" ||
    actionKind === "scroll" ||
    actionKind === "wait"
  );
}

function refreshExecUi(): void {
  const privateMode = privacyState.privateMode;
  if (planBtn) {
    planBtn.disabled =
      planRunning || planExecuting || !planEventsAttached || privateMode;
    planBtn.title = privateMode
      ? "Modo privado ativo: desative o modo privado para gerar planos."
      : "";
    planEmptyCta.disabled = planBtn.disabled;
  }
  if (planCycleBtn) {
    const canContinue =
      planCycleAvailable &&
      currentPlan !== null &&
      !planRunning &&
      !planExecuting &&
      executionMode !== "preview" &&
      !privateMode;
    planCycleBtn.hidden = !canContinue;
    planCycleBtn.disabled = !(appInfo?.apiKeyPresent ?? false);
    planCycleBtn.title = canContinue
      ? "Envia um frame novo + passos já executados ao DeepSeek para planejar o próximo ciclo com o mesmo objetivo."
      : "";
  }
  const mode = executionMode;
  const previewOnly = mode === "preview";
  const guideMode = mode === "guide";
  if (overlayHideBtn) {
    overlayHideBtn.hidden = !guideMode;
  }
  const steps = currentPlan?.steps ?? [];
  const hasMutableStep =
    currentPlan !== null &&
    steps.some((step) => step.actionKind !== "done" && step.actionKind !== "ask");
  if (planExecBar) {
    if (!currentPlan || !hasMutableStep) {
      planExecBar.hidden = true;
    } else {
      planExecBar.hidden = false;
      planExecBar.classList.toggle("drive", mode === "drive");
      planExecBar.classList.toggle("background", mode === "background");
      planExecBar.classList.toggle("guide", guideMode);
      const target = currentPlan.targetTitle
        ? `«${currentPlan.targetTitle}»`
        : "nenhuma janela alvo aprovada neste plano — gere um novo plano com a janela alvo em foco";
      planExecBar.textContent =
        mode === "preview"
          ? "Modo Preview ativo — ative Guide, Background ou Drive no topo. Nada roda sem aprovação."
          : guideMode
            ? `Guide ativo · clique em Destacar para mostrar o passo num overlay click-through sobre o alvo: ${target} · nada é executado.`
            : mode === "background"
              ? `Background ativo · UI Automation sem mover o mouse · alvo: ${target} · aprovação por passo · teclado/movimento exigem Drive.`
              : `Drive ativo · alvo: ${target} · aprovação por passo · teclado/mouse físicos, Esc 2× ou troca de foco interrompem.`;
    }
  }
  document.querySelectorAll<HTMLButtonElement>(".plan-exec-btn").forEach((btn) => {
    if (btn.dataset.executed === "true") return;
    const executable = btn.dataset.executable === "true";
    const blocked = btn.dataset.blocked === "true" || !executable;
    const sequence = btn.dataset.sequence;
    const step = currentPlan?.steps.find((item) => String(item.sequence) === sequence);
    const backgroundUnsupported =
      mode === "background" && step !== undefined && !isBackgroundCapable(step.actionKind);
    btn.disabled =
      !executable ||
      previewOnly ||
      planExecuting ||
      backgroundUnsupported ||
      privateMode;
    if (btn.dataset.armed !== "true") {
      btn.textContent = blocked
        ? "Bloqueado"
        : guideMode
          ? "Destacar"
          : "Executar";
    }
    btn.title = privateMode
      ? "Modo privado ativo: execução bloqueada."
      : backgroundUnsupported
        ? "Use o modo Drive para teclado, movimento e duplo clique; Background cobre clique, botão direito (ExpandCollapse), scroll e wait."
        : guideMode
          ? "Mostrar este passo no overlay sobre o alvo (não executa nada)."
          : "";
  });
  document
    .querySelectorAll<HTMLButtonElement>(".plan-preview-btn")
    .forEach((btn) => {
      const blocked = btn.dataset.blocked === "true";
      btn.hidden = guideMode;
      btn.disabled = blocked || planExecuting || privateMode;
      btn.title = privateMode
        ? "Modo privado ativo: overlay bloqueado."
        : "Mostra o passo no overlay sem executar nada.";
    });
}

function appendPlanStep(step: PlanStepEvent, executablePlan = false): void {
  const parts: string[] = [];
  if (step.point) {
    parts.push(`ponto <code>${step.point.x}, ${step.point.y}</code>`);
  }
  if (step.text) {
    parts.push(`texto <code>${escapeHtml(truncateText(step.text, 240))}</code>`);
  }
  if (step.key) {
    parts.push(`tecla <code>${escapeHtml(step.key)}</code>`);
  }
  if (step.amount !== null) {
    parts.push(`quantidade <code>${step.amount}</code>`);
  }
  if (step.reason) {
    parts.push(`motivo <code>${escapeHtml(truncateText(step.reason, 180))}</code>`);
  }
  if (step.verdictReason) {
    parts.push(escapeHtml(step.verdictReason));
  }

  const item = document.createElement("li");
  item.className = "plan-step";
  item.dataset.verdict = step.verdict;
  item.dataset.sequence = String(step.sequence);
  item.innerHTML = `
    <span class="plan-step-index">${step.sequence}</span>
    <div class="plan-step-main">
      <div class="plan-step-title">
        <span class="plan-step-kind">${escapeHtml(step.actionKind)}</span>
        <span>${escapeHtml(describePlanStep(step))}</span>
      </div>
      ${parts.length ? `<p class="plan-step-detail">${parts.join(" · ")}</p>` : ""}
    </div>
    <div class="plan-step-badges">
      <span class="risk-badge ${riskClass(step.risk)}">${escapeHtml(RISK_LABELS[step.risk] ?? step.risk)}</span>
      <span class="verdict-pill ${escapeHtml(step.verdict)}">${escapeHtml(VERDICT_LABELS[step.verdict] ?? step.verdict)}</span>
    </div>
  `;
  if (
    executablePlan &&
    step.actionKind !== "done" &&
    step.actionKind !== "ask"
  ) {
    const blocked = step.risk === "blocked" || step.verdict === "block";
    const button = document.createElement("button");
    button.type = "button";
    button.className = "plan-exec-btn";
    button.dataset.sequence = String(step.sequence);
    button.dataset.executable = String(!blocked);
    button.dataset.blocked = String(blocked);
    button.dataset.executed = "false";
    button.dataset.armed = "false";
    button.textContent = blocked ? "Bloqueado" : "Executar";
    button.disabled = true;
    if (!blocked) {
      button.addEventListener("click", () => {
        if (executionMode === "guide") {
          void guidePlanStepClick(button, step);
        } else {
          void executePlanStepClick(button, step);
        }
      });
    }
    item.querySelector(".plan-step-badges")?.appendChild(button);
    const preview = document.createElement("button");
    preview.type = "button";
    preview.className = "plan-preview-btn";
    preview.textContent = "Pré-visualizar";
    preview.dataset.sequence = String(step.sequence);
    preview.dataset.blocked = String(blocked);
    if (!blocked) {
      preview.addEventListener("click", () => {
        void previewPlanStepClick(step, preview);
      });
    }
    item.querySelector(".plan-step-badges")?.appendChild(preview);
  }
  planSteps.appendChild(item);
}

async function previewPlanStepClick(
  step: PlanStepEvent,
  button: HTMLButtonElement,
): Promise<void> {
  if (!isTauri || !currentPlan || planExecuting) return;
  if (privacyState.privateMode) {
    showToast("Modo privado ativo: overlay bloqueado.");
    return;
  }
  const plan = currentPlan;
  planExecuting = true;
  refreshExecUi();
  try {
    const outcome = await invoke<GuideOutcome>("preview_plan_step", {
      planId: plan.planId,
      sequence: step.sequence,
      clientToken: plan.clientToken,
    });
    if (outcome.targetTitle) {
      plan.targetTitle = outcome.targetTitle;
    }
    document
      .querySelectorAll(".plan-step.guided")
      .forEach((item) => item.classList.remove("guided"));
    button.closest(".plan-step")?.classList.add("guided");
    showToast(outcome.message);
  } catch (error) {
    showToast(`Pré-visualização recusada: ${String(error)}`);
  } finally {
    planExecuting = false;
    refreshExecUi();
  }
}

async function guidePlanStepClick(
  button: HTMLButtonElement,
  step: PlanStepEvent,
): Promise<void> {
  if (!isTauri || !currentPlan || planExecuting) return;
  if (executionMode !== "guide") return;
  const plan = currentPlan;
  planExecuting = true;
  refreshExecUi();
  try {
    const outcome = await invoke<GuideOutcome>("show_guide_step", {
      planId: plan.planId,
      sequence: step.sequence,
      clientToken: plan.clientToken,
    });
    if (outcome.targetTitle) {
      plan.targetTitle = outcome.targetTitle;
    }
    document
      .querySelectorAll(".plan-step.guided")
      .forEach((item) => item.classList.remove("guided"));
    button.closest(".plan-step")?.classList.add("guided");
    showToast(outcome.message);
  } catch (error) {
    showToast(`Guide recusado: ${String(error)}`);
  } finally {
    planExecuting = false;
    refreshExecUi();
  }
}

async function hideGuideOverlay(): Promise<void> {
  if (!isTauri) return;
  try {
    await invoke<boolean>("hide_overlay");
    document
      .querySelectorAll(".plan-step.guided")
      .forEach((item) => item.classList.remove("guided"));
    showToast("Overlay ocultado.");
  } catch (error) {
    showToast(`Não foi possível ocultar o overlay: ${String(error)}`);
  }
}

async function executePlanStepClick(
  button: HTMLButtonElement,
  step: PlanStepEvent,
): Promise<void> {
  if (!isTauri || !currentPlan || planExecuting) return;
  if (executionMode !== "background" && executionMode !== "drive") {
    showToast("Ative Background ou Drive para executar passos; Guide apenas destaca.");
    return;
  }
  if (button.dataset.executed === "true") return;
  const plan = currentPlan;
  const confirmRisk = button.dataset.armed === "true";
  const confirmationToken = confirmRisk ? armedExecToken : null;
  // Starting any execution disarms every pending step so only one approval
  // can be pending at a time; the clicked button's state was captured above.
  disarmExecButtons(true);
  planExecuting = true;
  refreshExecUi();
  try {
    const outcome = await invoke<ExecuteOutcome>("execute_plan_step", {
      planId: plan.planId,
      sequence: step.sequence,
      clientToken: plan.clientToken,
      confirmRisk,
      confirmationToken,
    });
    if (outcome.targetTitle) {
      plan.targetTitle = outcome.targetTitle;
    }
    if (outcome.status === "needs_confirmation") {
      planExecuting = false;
      refreshExecUi();
      disarmExecButtons();
      armedExecButton = button;
      armedExecToken = outcome.confirmationToken ?? null;
      button.dataset.armed = "true";
      button.classList.add("arm");
      button.textContent =
        step.risk === "destructive"
          ? "Confirmar destrutiva"
          : step.risk === "sensitive"
            ? "Confirmar sensível"
            : "Confirmar execução";
      button.disabled =
        executionMode !== "background" && executionMode !== "drive";
      showToast(
        `Confirmação obrigatória: ${outcome.message} — clique novamente para confirmar.`,
      );
      execArmTimer = window.setTimeout(() => {
        disarmExecButtons();
        refreshExecUi();
      }, 4500);
      return;
    }
    if (outcome.status === "executed") {
      planExecuting = false;
      planCycleAvailable = true;
      button.dataset.executed = "true";
      button.classList.remove("arm");
      button.classList.add("executed");
      button.textContent = "Executado";
      button.disabled = true;
      button.closest(".plan-step")?.classList.add("executed");
      refreshExecUi();
      showToast(
        `Passo ${step.sequence} executado em ${outcome.durationMs} ms (${outcome.inputEvents} eventos de input).`,
      );
      scheduleAutoReplan(lastPlanGoal, outcome);
      return;
    }
    showToast(outcome.message || `Status da execução: ${outcome.status}`);
  } catch (error) {
    disarmExecButtons();
    planExecuting = false;
    refreshExecUi();
    showToast(`Execução recusada: ${String(error)}`);
  } finally {
    planExecuting = false;
    refreshExecUi();
  }
}



function setPlanRunningUi(running: boolean): void {
  planRunning = running;
  planBtn.disabled = running;
  planEmptyCta.disabled = running;
  planCancelBtn.disabled = !running;
  planShotSwitch.disabled = running;
  const label = planBtn.querySelector("span");
  if (label) {
    label.textContent = running ? "Gerando plano..." : "Plano DeepSeek";
  }
  if (running) {
    currentPlan = null;
    disarmExecButtons();
    refreshExecUi();
    planState.className = "plan-state running";
    planState.textContent = "Planejando";
    planEmpty.hidden = true;
    planResult.hidden = true;
    planResult.dataset.ok = "true";
    planSteps.innerHTML = "";
    planNarrative.textContent = "";
    planSummary.innerHTML = "";
    planHint.textContent = "Streaming do plano DeepSeek · classificando ações...";
  }
}

function finishPlanUi(status: "done" | "error", hint: string): void {
  planRunning = false;
  planBtn.disabled = false;
  planEmptyCta.disabled = false;
  planCancelBtn.disabled = true;
  planShotSwitch.disabled = false;
  const label = planBtn.querySelector("span");
  if (label) {
    label.textContent = "Plano DeepSeek";
  }
  planState.className = `plan-state ${status === "done" ? "done" : "error"}`;
  planState.textContent = status === "done" ? "Concluído" : "Erro";
  planHint.textContent = hint;
}

function renderPlanError(message: string): void {
  planResult.hidden = false;
  planResult.dataset.ok = "false";
  planNarrative.textContent = message;
  planSummary.innerHTML = "";
  planNarrative.className = "plan-error";
}

function renderPlanOutcome(outcome: PlanOutcome, clientToken: string): void {
  disarmExecButtons();
  planCycleAvailable = false;
  currentPlan =
    outcome.ok && !outcome.cancelled && outcome.steps.length > 0
      ? {
          planId: outcome.planId,
          clientToken,
          steps: outcome.steps,
          targetTitle: outcome.targetTitle,
        }
      : null;
  const executablePlan = currentPlan !== null;
  planNarrative.className = "plan-narrative";
  planSteps.innerHTML = "";
  for (const step of outcome.steps) {
    appendPlanStep(step, executablePlan);
  }
  const counts = { allow: 0, confirm: 0, block: 0 };
  for (const step of outcome.steps) {
    if (step.verdict === "allow") counts.allow += 1;
    else if (step.verdict === "confirm") counts.confirm += 1;
    else counts.block += 1;
  }
  planResult.hidden = false;
  planResult.dataset.ok = String(outcome.ok);
  if (!outcome.ok) {
    planNarrative.className = "plan-error";
    planNarrative.textContent = outcome.error ?? "Falha ao gerar o plano.";
  } else {
    planNarrative.className = "plan-narrative";
    planNarrative.textContent = outcome.narrative.trim()
      ? truncateText(outcome.narrative.trim(), 2400)
      : "O modelo não retornou texto narrativo — apenas o plano JSON.";
  }

  const chips: string[] = [
    `<span class="meta-chip">${outcome.steps.length} passos</span>`,
    `<span class="meta-chip mint">${counts.allow} permitidos</span>`,
    `<span class="meta-chip amber">${counts.confirm} confirmação</span>`,
    `<span class="meta-chip">${counts.block} bloqueados</span>`,
    `<span class="meta-chip">${outcome.screenshotAttached ? "com frame" : "sem frame"}</span>`,
    `<span class="meta-chip">${outcome.durationMs} ms</span>`,
    `<span class="meta-chip">${escapeHtml(outcome.model)}</span>`,
  ];
  if (outcome.cancelled) chips.push('<span class="meta-chip amber">cancelado</span>');
  if (outcome.truncated) chips.push('<span class="meta-chip amber">truncado no limite</span>');
  if (outcome.stoppedByCallback) chips.push('<span class="meta-chip">parado pela UI</span>');
  if (outcome.finishReason) {
    chips.push(`<span class="meta-chip">finish: ${escapeHtml(outcome.finishReason)}</span>`);
  }
  if (outcome.targetTitle) {
    chips.push(`<span class="meta-chip">alvo: ${escapeHtml(outcome.targetTitle)}</span>`);
  }
  planSummary.innerHTML = chips.join("");

  if (!outcome.ok) {
    finishPlanUi("error", outcome.error ?? "Falha ao gerar plano dry-run.");
  } else if (outcome.cancelled) {
    finishPlanUi(
      "done",
      `Plano cancelado · ${outcome.steps.length} passo(s) recebidos · nada foi executado`,
    );
  } else if (outcome.truncated) {
    finishPlanUi(
      "done",
      `Plano truncado no limite · ${outcome.steps.length} passo(s) · nada foi executado`,
    );
  } else {
    finishPlanUi(
      "done",
      `Plano concluído em ${outcome.durationMs} ms · ${outcome.steps.length} passo(s) · nada foi executado`,
    );
  }
  refreshExecUi();
}

async function setupPlanEvents(): Promise<void> {
  if (!isTauri || planEventsReady) return;
  planEventsReady = true;
  try {
    await listen<PlanStepEvent>("plan://step", (event) => {
      const step = event.payload;
      if (!planRunning || activePlanToken === null || step.clientToken !== activePlanToken) {
        return;
      }
      const duplicate = Array.from(planSteps.children).some(
        (child) => (child as HTMLElement).dataset.sequence === String(step.sequence),
      );
      if (duplicate) return;
      appendPlanStep(step);
      planHint.textContent = `Recebendo plano em streaming... ${planSteps.children.length} passo(s)`;
    });
    planEventsAttached = true;
    refreshExecUi();
  } catch (error) {
    planEventsReady = false;
    planEventsAttached = false;
    showToast(`Não foi possível assinar eventos do plano: ${String(error)}`);
  }
}

function generateUiClientToken(): string {
  const cryptoApi = globalThis.crypto;
  if (cryptoApi && typeof cryptoApi.getRandomValues === "function") {
    const bytes = new Uint8Array(16);
    cryptoApi.getRandomValues(bytes);
    const hex = Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
    return `ui-${hex}`;
  }
  return `ui-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

async function runPlan(continueCycle = false): Promise<void> {
  if (planRunning) return;
  if (planExecuting) {
    showToast("Aguarde a execução da ação aprovada terminar antes de gerar um novo plano.");
    return;
  }
  if (privacyState.privateMode) {
    showToast("Modo privado ativo: desative o modo privado para gerar planos.");
    return;
  }
  if (!isTauri) {
    showToast("O plano DeepSeek só funciona dentro do app Tauri no Windows.");
    return;
  }
  const goal = promptInput.value.trim();
  if (!goal) {
    showToast("Digite um objetivo no compositor acima antes de gerar o plano.");
    promptInput.focus();
    return;
  }
  if (continueCycle) {
    if (planCycleAvailable && lastPlanGoal && goal !== lastPlanGoal) {
      showToast("Continue o ciclo com o mesmo objetivo do último plano ou gere um novo plano.");
      promptInput.focus();
      return;
    }
    if (!planShotSwitch.checked) {
      showToast(
        "Ative 'Anexar frame da tela (opt-in)' para continuar o ciclo com um frame novo.",
      );
      planShotSwitch.focus();
      return;
    }
  }
  const token = generateUiClientToken();
  activePlanToken = token;
  if (!continueCycle) {
    lastPlanGoal = goal;
  }
  setPlanRunningUi(true);
  try {
    const outcome = await invoke<PlanOutcome>("run_dry_run_plan", {
      goal,
      includeScreenshot: planShotSwitch.checked,
      continueCycle,
      clientToken: token,
    });
    activePlanToken = null;
    renderPlanOutcome(outcome, token);
  } catch (error) {
    activePlanToken = null;
    currentPlan = null;
    renderPlanError(String(error));
    finishPlanUi("error", `Falha no plano: ${String(error)}`);
    refreshExecUi();
  } finally {
    activePlanToken = null;
  }
}

function idlePlanHint(): string {
  if (appInfo && !appInfo.apiKeyPresent) {
    return "Chave DeepSeek ausente — defina DEEPSEEK_API_KEY antes de gerar o plano";
  }
  return "Usa o pedido escrito no campo acima";
}

function restorePlanHint(): void {
  if (planRunning) {
    planHint.textContent = `Recebendo plano em streaming... ${planSteps.children.length} passo(s)`;
  } else {
    planHint.textContent = idlePlanHint();
  }
}

async function cancelPlan(): Promise<void> {
  if (!isTauri) return;
  planCancelBtn.disabled = true;
  planHint.textContent = "Cancelando plano...";
  try {
    const cancelled = await invoke<boolean>("cancel_dry_run");
    if (!cancelled) {
      if (planRunning) planCancelBtn.disabled = false;
      restorePlanHint();
      showToast("Nenhum plano em execução para cancelar.");
    }
  } catch (error) {
    if (planRunning) planCancelBtn.disabled = false;
    restorePlanHint();
    showToast(`Falha ao cancelar: ${String(error)}`);
  }
}

function renderUiaSnapshot(snapshot: AccessibilitySnapshot): void {
  uiaMeta.hidden = false;
  const chips: string[] = [
    `<span class="meta-chip">${snapshot.elements.length} elementos</span>`,
    `<span class="meta-chip">${snapshot.totalVisited} visitados</span>`,
    `<span class="meta-chip">${snapshot.durationMs} ms</span>`,
    `<span class="meta-chip">${escapeHtml(snapshot.targetTitle || "alvo sem título")}</span>`,
  ];
  if (snapshot.truncated) {
    chips.push('<span class="meta-chip amber">truncado no limite</span>');
  }
  uiaMeta.innerHTML = chips.join("");

  if (snapshot.elements.length === 0) {
    uiaList.hidden = true;
    uiaList.innerHTML = "";
    uiaEmpty.hidden = false;
    uiaEmpty.textContent =
      "A árvore do alvo não retornou elementos dentro do limite de profundidade/nós.";
    return;
  }

  uiaEmpty.hidden = true;
  uiaList.hidden = false;
  uiaList.innerHTML = snapshot.elements
    .map((element) => {
      const name = element.isPassword
        ? "campo protegido"
        : element.name || "(sem nome)";
      const bounds = element.bounds
        ? `${element.bounds.x},${element.bounds.y} · ${element.bounds.width}×${element.bounds.height}`
        : "sem bounds";
      const flags = [
        element.enabled ? "" : "desabilitado",
        element.offscreen ? "fora da tela" : "",
        element.isPassword ? "senha" : "",
      ]
        .filter(Boolean)
        .join(" · ");
      const patterns = element.patterns.length
        ? element.patterns
            .map((pattern) => `<span class="uia-pattern">${escapeHtml(pattern)}</span>`)
            .join("")
        : '<span class="uia-pattern none">sem padrões</span>';
      return `
        <div class="uia-element ${element.isPassword ? "password" : ""}">
          <div class="uia-element-top">
            <span class="uia-role">${escapeHtml(element.controlType)}</span>
            <span class="uia-id">${escapeHtml(element.automationId)}</span>
          </div>
          <strong class="uia-name">${escapeHtml(truncateText(name, 120))}</strong>
          <span class="uia-bounds">${escapeHtml(bounds)}${flags ? ` · ${escapeHtml(flags)}` : ""}</span>
          <div class="uia-patterns">${patterns}</div>
        </div>
      `;
    })
    .join("");
}

async function inspectUia(): Promise<void> {
  if (!isTauri) {
    showToast("UI Automation só funciona dentro do app Tauri no Windows.");
    return;
  }
  const label = uiaBtn.querySelector("span");
  const original = label?.textContent ?? "Inspecionar alvo (UIA)";
  uiaBtn.disabled = true;
  if (label) label.textContent = "Lendo árvore...";
  try {
    const snapshot = await invoke<AccessibilitySnapshot>("get_uia_snapshot", {
      refresh: true,
    });
    renderUiaSnapshot(snapshot);
    showToast(
      `UI Automation: ${snapshot.elements.length} elementos visitados em ${snapshot.durationMs} ms.`,
    );
  } catch (error) {
    uiaMeta.hidden = true;
    uiaList.hidden = true;
    uiaList.innerHTML = "";
    uiaEmpty.hidden = false;
    uiaEmpty.textContent = `Falha ao ler acessibilidade: ${String(error)}`;
    showToast(`UI Automation recusado: ${String(error)}`);
  } finally {
    uiaBtn.disabled = false;
    if (label) label.textContent = original;
  }
}

async function bootstrap(): Promise<void> {
  try {
    const info = isTauri
      ? await invoke<AppInfo>("get_app_info")
      : mockAppInfo();
    renderAppInfo(info);
  } catch (error) {
    renderAppInfo(mockAppInfo());
    showToast(`Não foi possível ler o estado do app: ${String(error)}`);
  }
  void refreshOcmRuntime(false);
  void loadPrivacyState();
  void loadAppSettings();
  void loadOnboardingStatus();
  void loadMcpStatus();
  void setupGlobalStopEvents();
  void setupVoiceEvents();
  void setupVoiceModelEvents();
  void loadVoiceStatus();
  void loadVoiceSettings();
  void setupPerceptionEvents().then(restorePerception);
  void setupPlanEvents().then(() => {
    refreshExecUi();
  });
}

sendBtn.addEventListener("click", () => void runDryRun());
previewSwitch.addEventListener("click", () => void togglePreview());
ocmCheckBtn.addEventListener("click", () => void refreshOcmRuntime(true));
ocmInstallBtn.addEventListener("click", () => void installOpenCodeRuntime());
secretSaveBtn.addEventListener("click", () => void saveDeepSeekKey());
secretClearBtn.addEventListener("click", () => void clearDeepSeekKey());
voiceBtn.addEventListener("click", () => void toggleVoiceCapture());
voiceStopBtn.addEventListener("click", () => void stopVoiceCapture());
sttSaveBtn.addEventListener("click", () => void saveSttKey());
sttClearBtn.addEventListener("click", () => void clearSttKey());
voiceModeSelect.addEventListener("change", () => {
  void updateVoiceSettingsFromControls();
});
voicePartialToggle.addEventListener("change", () => {
  void updateVoiceSettingsFromControls();
});
voiceOfflineModel.addEventListener("change", () => {
  if (!voiceModelDownloadBusy) {
    voiceModelProgressState = null;
    hideVoiceModelProgress();
  }
  void updateVoiceSettingsFromControls();
});
voiceModelDownloadBtn.addEventListener("click", () => void downloadVoiceModel());
sttKeyInput.addEventListener("keydown", (event) => {
  if (event.key === "Enter") {
    event.preventDefault();
    void saveSttKey();
  }
});
privacyToggle.addEventListener("click", () => void togglePrivateMode());
privacyAppAdd.addEventListener("click", () => void addExcludedApp());
privacyAppInput.addEventListener("keydown", (event) => {
  if (event.key === "Enter") {
    event.preventDefault();
    void addExcludedApp();
  }
});
secretKeyInput.addEventListener("keydown", (event) => {
  if (event.key === "Enter") {
    event.preventDefault();
    void saveDeepSeekKey();
  }
});
ocmRunBtn.addEventListener("click", () => void runOcmCommand());
ocmArgsInput.addEventListener("input", () => {
  if (ocmApprovalToken) {
    disarmOcmApproval();
    ocmOutput.hidden = true;
  }
});
onboardingCompleteBtn.addEventListener("click", () => void completeOnboarding());
onboardingDismissBtn.addEventListener("click", () => dismissOnboardingForSession());
onboardingPrivacyLink.addEventListener("click", (event) => {
  event.preventDefault();
  if (onboardingBusy) return;
  dismissOnboardingForSession();
  openSettings();
});
settingsBtn.addEventListener("click", () => openSettings());
settingsCloseBtn.addEventListener("click", () => closeSettings());
settingsBackdrop.addEventListener("click", (event) => {
  if (event.target === settingsBackdrop) {
    closeSettings();
  }
});
permissionRefreshBtn.addEventListener("click", () => void loadAgentTargets(true));
permissionAllowAllBtn.addEventListener("click", () => void selectAllowAllApps());
permissionDenyAllBtn.addEventListener("click", () => void selectSpecificApps());
document.addEventListener("keydown", (event) => {
  if (event.defaultPrevented || event.isComposing) return;
  if (event.key === "Escape") {
    if (!settingsBackdrop.hidden) {
      event.preventDefault();
      closeSettings();
      return;
    }
    if (onboardingBackdrop.hidden || onboardingBusy) return;
    event.preventDefault();
    dismissOnboardingForSession();
    return;
  }
  if (event.key !== "Tab") return;
  if (!settingsBackdrop.hidden) {
    trapSettingsFocus(event);
    return;
  }
  if (onboardingBackdrop.hidden) return;
  trapOnboardingFocus(event);
});
mcpStartBtn.addEventListener("click", () => void controlMcpServer("start"));
mcpStopBtn.addEventListener("click", () => void controlMcpServer("stop"));
mcpPresetBtn.addEventListener("click", () => void generateOcmPreset());
mcpPresetRevealBtn.addEventListener("click", () => revealFullOcmPreset());
ocmProfileSelect.addEventListener("change", () => disarmProfileApproval());
ocmProfileTask.addEventListener("input", () => disarmProfileApproval());
ocmProfileRunBtn.addEventListener("click", () => void runOcmProfile());
ocmNativeRunBtn.addEventListener("click", () => void runOcmNative());
ocmProjectLaunchBtn.addEventListener("click", () => void launchOcmProject());
ocmProjectDir.addEventListener("keydown", (event) => {
  if (event.key === "Enter") {
    event.preventDefault();
    void launchOcmProject();
  }
});
liveBtn.addEventListener("click", () => void togglePerception());
planBtn.addEventListener("click", () => void runPlan());
planCancelBtn.addEventListener("click", () => void cancelPlan());
planCycleBtn.addEventListener("click", () => void runPlan(true));
planAutoSwitch.addEventListener("change", () => {
  void toggleAutoReplan(planAutoSwitch.checked);
});
overlayHideBtn.addEventListener("click", () => void hideGuideOverlay());
uiaBtn.addEventListener("click", () => void inspectUia());

promptInput.addEventListener("keydown", (event) => {
  if (event.key === "Enter" && !event.shiftKey) {
    event.preventDefault();
    void runDryRun();
  }
});

planEmptyCta.addEventListener("click", () => {
  if (planBtn.disabled) {
    showToast(
      privacyState.privateMode
        ? "Modo privado ativo: desative o modo privado para gerar planos."
        : planRunning || planExecuting
          ? "Aguarde o plano atual terminar."
          : "Digite um objetivo no compositor acima antes de gerar o plano.",
    );
    if (!privacyState.privateMode && !planRunning && !planExecuting) {
      promptInput.focus();
    }
    return;
  }
  planBtn.click();
});

promptInput.addEventListener("input", updatePromptCount);
updatePromptCount();

document.querySelectorAll<HTMLButtonElement>(".mode-btn").forEach((button) => {
  button.addEventListener("click", () => {
    if (button.disabled) return;
    const mode = button.dataset.mode;
    if (mode !== "preview" && mode !== "guide" && mode !== "background" && mode !== "drive") return;
    if (mode === executionMode) {
      showToast("Este modo já está ativo.");
      return;
    }
    void setExecutionMode(mode);
  });
});

const THEME_TOGGLE_ID = "theme-toggle-btn";

function setupThemeToggle(): void {
  const toggleBtn = document.getElementById(THEME_TOGGLE_ID) as HTMLButtonElement | null;
  if (!toggleBtn) return;
  let theme: ThemeName = readStoredTheme();
  const syncThemeUi = (): void => {
    const dark = theme === "dark";
    toggleBtn.setAttribute("aria-pressed", String(dark));
    const label = dark ? "Ativar tema claro" : "Ativar tema escuro";
    toggleBtn.setAttribute("aria-label", label);
    toggleBtn.title = label;
  };
  applyTheme(theme);
  syncThemeUi();
  toggleBtn.addEventListener("click", () => {
    theme = theme === "dark" ? "light" : "dark";
    applyTheme(theme);
    persistTheme(theme);
    syncThemeUi();
  });
}

const SIDEBAR_COLLAPSED_STORAGE_KEY = "multidive.sidebarCollapsed";

function readSidebarCollapsed(): boolean {
  try {
    return window.localStorage.getItem(SIDEBAR_COLLAPSED_STORAGE_KEY) === "1";
  } catch {
    return false;
  }
}

function persistSidebarCollapsed(collapsed: boolean): void {
  try {
    window.localStorage.setItem(SIDEBAR_COLLAPSED_STORAGE_KEY, collapsed ? "1" : "0");
  } catch {
    // Armazenamento indisponível: mantém o estado apenas em memória.
  }
}

function setupSidebarCollapse(): void {
  const shell = appShell ?? document.querySelector<HTMLElement>(".shell");
  const collapseBtn =
    document.getElementById("sidebar-collapse-btn") as HTMLButtonElement | null;
  if (!shell || !collapseBtn) return;
  let collapsed = readSidebarCollapsed();
  const applySidebarCollapsed = (next: boolean, persist: boolean): void => {
    collapsed = next;
    shell.classList.toggle("sidebar-collapsed", collapsed);
    collapseBtn.setAttribute("aria-expanded", String(!collapsed));
    const label = collapsed ? "Expandir menu lateral" : "Minimizar menu lateral";
    collapseBtn.setAttribute("aria-label", label);
    collapseBtn.title = label;
    if (persist) persistSidebarCollapsed(collapsed);
  };
  applySidebarCollapsed(collapsed, false);
  collapseBtn.addEventListener("click", () => applySidebarCollapsed(!collapsed, true));
}

setupThemeToggle();
setupSidebarCollapse();

void bootstrap();
