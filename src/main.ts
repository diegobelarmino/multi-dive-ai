import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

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

interface PrivacyStatus {
  privateMode: boolean;
  excludedProcesses: string[];
}

interface AppSettingsStatus {
  autoReplan: boolean;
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

interface CapturePreview {
  monitorId: string;
  width: number;
  height: number;
  sourceWidth: number;
  sourceHeight: number;
  backend: string;
  durationMs: number;
  jpegBytes: number;
  dataUrl: string;
}

interface MonitorView {
  id: string;
  name: string | null;
  x: number;
  y: number;
  width: number;
  height: number;
  primary: boolean;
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
const ocmArgsInput = byId<HTMLInputElement>("ocm-args");
const ocmRunBtn = byId<HTMLButtonElement>("ocm-run-btn");
const ocmOutput = byId<HTMLPreElement>("ocm-output");
const featureGrid = byId<HTMLDivElement>("feature-grid");
const toast = byId<HTMLDivElement>("toast");
const captureBtn = byId<HTMLButtonElement>("capture-btn");
const captureImage = byId<HTMLImageElement>("capture-image");
const capturePlaceholder = byId<HTMLDivElement>("capture-placeholder");
const captureMeta = byId<HTMLDivElement>("capture-meta");
const liveBtn = byId<HTMLButtonElement>("live-btn");
const liveBtnLabel = byId<HTMLSpanElement>("live-btn-label");
const liveState = byId<HTMLSpanElement>("live-state");
const liveStatusText = byId<HTMLSpanElement>("live-status-text");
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
let executionMode: ExecutionMode = "preview";
let planCycleAvailable = false;
let lastPlanGoal = "";
let privacyState: PrivacyStatus = { privateMode: false, excludedProcesses: [] };
let autoReplanEnabled = false;
let autoReplanTimer: number | undefined;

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
      { id: "input", label: "Execução aprovada: Drive SendInput + Background UIA", status: "ready", detail: "Drive injeta input no alvo em primeiro plano (HWND exato, WindowFromPoint, Esc 2×/troca de foco). Background usa UI Automation (Invoke/Toggle/Selection/Expand/Scroll) sem mover o mouse. Guide destaca o passo num overlay click-through sem executar nada." },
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

function mockOcm(): OcmCheck {
  return {
    available: false,
    detail: "Modo navegador (sem Tauri): o CLI ocm só é verificado dentro do app desktop.",
    versionLine: null,
    exitCode: null,
  };
}

function showToast(message: string): void {
  toast.textContent = message;
  toast.classList.add("show");
  window.clearTimeout(toastTimer);
  toastTimer = window.setTimeout(() => toast.classList.remove("show"), 2600);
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
    if (status.privateMode) {
      document
        .querySelectorAll(".plan-step.guided")
        .forEach((item) => item.classList.remove("guided"));
      void restorePerception();
    }
    renderPrivacyState();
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

function renderAppInfo(info: AppInfo): void {
  appInfo = info;
  byId("chip-model").textContent = info.model;
  byId("chip-key").textContent = info.apiKeyPresent
    ? `${info.provider} API · chave detectada`
    : `${info.provider} API · configure a chave`;
  const chipDot = byId("chip-dot");
  chipDot.classList.toggle("warn", !info.apiKeyPresent);
  byId("info-model").textContent = info.model;
  byId("info-screen-model").textContent = info.screenModel;
  byId("info-base-url").textContent = info.baseUrl;
  byId("engine-pill").textContent = info.engine;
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

  featureGrid.innerHTML = info.features
    .map(
      (feature) => `
        <div class="feature" data-status="${feature.status}">
          <span class="feature-dot" aria-hidden="true"></span>
          <div>
            <strong>${escapeHtml(feature.label)}</strong>
            <p>${escapeHtml(feature.detail)}</p>
          </div>
        </div>`,
    )
    .join("");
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

async function checkOcm(): Promise<void> {
  ocmCheckBtn.disabled = true;
  ocmTag.textContent = "Verificando";
  ocmTag.className = "tag muted";
  ocmDetail.textContent = "Executando ocm version com saída redigida...";
  try {
    const result = isTauri ? await invoke<OcmCheck>("check_ocm") : mockOcm();
    ocmTag.textContent = result.available ? "Online" : "Offline";
    ocmTag.className = `tag ${result.available ? "ok" : "muted"}`;
    ocmDot.className = `status-dot ${result.available ? "" : "warn"}`;
    ocmDetail.textContent = result.versionLine
      ? `${result.versionLine} — ${result.detail}`
      : result.detail;
  } catch (error) {
    ocmTag.textContent = "Offline";
    ocmTag.className = "tag error";
    ocmDot.className = "status-dot error";
    ocmDetail.textContent = `Falha ao chamar o CLI ocm: ${String(error)}`;
  } finally {
    ocmCheckBtn.disabled = false;
  }
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

function renderCaptureMeta(monitor: MonitorView | null, preview: CapturePreview): void {
  const backendLabel = preview.backend === "wgc" ? "WGC · D3D11" : "GDI · fallback";
  const monitorLabel = monitor
    ? `${preview.monitorId}${monitor.name ? ` (${monitor.name.replace(/^[\\\\.]+/, "")})` : ""}`
    : preview.monitorId;
  captureMeta.hidden = false;
  captureMeta.innerHTML = `
    <span class="meta-chip ${preview.backend === "wgc" ? "mint" : "amber"}">${escapeHtml(backendLabel)}</span>
    <span class="meta-chip">${escapeHtml(monitorLabel)}</span>
    <span class="meta-chip">${preview.sourceWidth}×${preview.sourceHeight} → ${preview.width}×${preview.height}</span>
    <span class="meta-chip">${preview.durationMs} ms</span>
    <span class="meta-chip">${formatBytes(preview.jpegBytes)} JPEG</span>
  `;
}

async function captureScreen(): Promise<void> {
  captureBtn.disabled = true;
  const labelSpan = captureBtn.querySelector("span");
  const originalLabel = labelSpan?.textContent ?? "Capturar tela agora";
  if (labelSpan) labelSpan.textContent = "Capturando...";
  try {
    if (!isTauri) {
      showToast("A captura nativa WGC/GDI só funciona dentro do app Tauri no Windows.");
      return;
    }
    let monitor: MonitorView | null = null;
    try {
      const monitors = await invoke<MonitorView[]>("list_displays");
      monitor =
        monitors.find((item) => item.primary) ?? monitors[0] ?? null;
    } catch {
      monitor = null;
    }
    const preview = await invoke<CapturePreview>("capture_screen_preview", {
      monitorId: monitor?.id ?? null,
      maxEdge: 1280,
      quality: 78,
    });
    captureImage.src = preview.dataUrl;
    captureImage.hidden = false;
    capturePlaceholder.hidden = true;
    renderCaptureMeta(monitor, preview);
    showToast(
      `Captura ${preview.backend.toUpperCase()} em ${preview.durationMs} ms (${preview.width}×${preview.height}).`,
    );
  } catch (error) {
    showToast(`Falha na captura: ${String(error)}`);
  } finally {
    captureBtn.disabled = false;
    if (labelSpan) labelSpan.textContent = originalLabel;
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

const REASON_LABELS: Record<string, string> = {
  first: "primeiro frame",
  changed: "mudança detectada",
  heartbeat: "heartbeat",
  stopped: "parada",
  error: "erro",
};

function reasonLabel(reason: string): string {
  return REASON_LABELS[reason] ?? reason;
}

function applyPerceptionState(running: boolean, text?: string): void {
  perceptionRunning = running;
  liveBtn.classList.toggle("running", running);
  liveBtn.setAttribute("aria-pressed", String(running));
  liveBtnLabel.textContent = running ? "Parar percepção" : "Iniciar percepção";
  liveState.classList.remove("error");
  liveState.classList.toggle("running", running);
  liveState.textContent = running ? "Ao vivo" : "Parada";
  if (text !== undefined) {
    liveStatusText.textContent = text;
  } else if (!running) {
    liveStatusText.textContent =
      "Percepção contínua parada · 4 fps change-gated · heartbeat 2 s";
  }
}

function renderPerceptionFrame(frame: PerceptionFrameEvent): void {
  captureImage.src = frame.dataUrl;
  captureImage.hidden = false;
  capturePlaceholder.hidden = true;

  const backendText = frame.backend === "wgc" ? "WGC · D3D11" : "GDI · fallback";
  const stats = frame.stats;
  captureMeta.hidden = false;
  captureMeta.innerHTML = `
    <span class="meta-chip ${frame.backend === "wgc" ? "mint" : "amber"}">${backendText}</span>
    <span class="meta-chip">${escapeHtml(frame.monitorId)}</span>
    <span class="meta-chip">${frame.sourceWidth}×${frame.sourceHeight} → ${frame.width}×${frame.height}</span>
    <span class="meta-chip">#${frame.seq} · ${escapeHtml(reasonLabel(frame.reason))}</span>
    <span class="meta-chip">capture ${frame.captureMs} ms · encode ${frame.encodeMs} ms</span>
    <span class="meta-chip">${stats.framesEmitted}/${stats.framesSeen} emitidos · ${stats.framesSkipped} ignorados</span>
    <span class="meta-chip">diff ${frame.diff}</span>
    <span class="meta-chip">${formatBytes(frame.jpegBytes)} JPEG</span>
  `;

  liveState.classList.remove("error");
  liveState.classList.add("running");
  liveState.textContent = "Ao vivo";
  liveBtn.classList.add("running");
  liveBtn.setAttribute("aria-pressed", "true");
  liveBtnLabel.textContent = "Parar percepção";
  perceptionRunning = true;
  liveStatusText.textContent =
    `#${frame.seq} ${reasonLabel(frame.reason)} · diff ${frame.diff} · ` +
    `${stats.framesSeen} amostras · ${stats.framesEmitted} frames emitidos · ` +
    `${stats.framesSkipped} ignorados · tick médio ${stats.avgTickMs.toFixed(1)} ms`;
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
      document
        .querySelectorAll(".plan-step.guided")
        .forEach((item) => item.classList.remove("guided"));
      if (planRunning) {
        planHint.textContent = "Parada global recebida — cancelando plano...";
      }
      void restorePerception();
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
    await listen<PerceptionFrameEvent>("perception://frame", (event) => {
      renderPerceptionFrame(event.payload);
    });
    await listen<PerceptionEnded>("perception://ended", (event) => {
      const ended = event.payload;
      void invoke<PerceptionStatus>("get_perception_status")
        .then((status) => {
          // Ignore a late `ended` event if a newer session is already running.
          if (status.running) return;
          if (ended.ok) {
            const summary = ended.summary;
            applyPerceptionState(
              false,
              summary
                ? `Sessão encerrada · ${summary.framesEmitted}/${summary.framesSeen} frames emitidos em ${(summary.durationMs / 1000).toFixed(1)} s`
                : "Percepção contínua parada",
            );
          } else {
            applyPerceptionState(false, ended.error ?? "Falha na captura contínua");
            liveState.classList.add("error");
            liveState.textContent = "Erro";
            showToast(`Percepção parada: ${ended.error ?? "erro desconhecido"}`);
          }
        })
        .catch(() => {
          applyPerceptionState(false);
        });
    });
  } catch (error) {
    perceptionEventsReady = false;
    showToast(`Não foi possível assinar eventos de percepção: ${String(error)}`);
  }
}

async function restorePerception(): Promise<void> {
  if (!isTauri) return;
  try {
    const status = await invoke<PerceptionStatus>("get_perception_status");
    if (status.running) {
      applyPerceptionState(
        true,
        `Sessão ativa · ${status.fps} fps · ${status.backend ?? "iniciando"} · change gate ${status.changeThreshold} · heartbeat ${status.heartbeatMs} ms`,
      );
      const latest = await invoke<PerceptionFrameEvent | null>("get_latest_frame");
      if (latest) {
        renderPerceptionFrame(latest);
      }
    } else if (status.lastError) {
      liveState.classList.add("error");
      liveState.textContent = "Erro";
      liveStatusText.textContent = status.lastError;
    } else if (status.stats) {
      liveStatusText.textContent =
        `Última sessão: ${status.stats.framesEmitted}/${status.stats.framesSeen} frames emitidos · tick médio ${status.stats.avgTickMs.toFixed(1)} ms`;
    }
  } catch (error) {
    showToast(`Não foi possível ler o estado da percepção: ${String(error)}`);
  }
}

async function togglePerception(): Promise<void> {
  if (!isTauri) {
    showToast("A percepção contínua só funciona dentro do app Tauri no Windows.");
    return;
  }
  liveBtn.disabled = true;
  try {
    if (perceptionRunning) {
      const status = await invoke<PerceptionStatus>("stop_perception");
      applyPerceptionState(
        false,
        status.stats
          ? `Percepção contínua parada · ${status.stats.framesEmitted}/${status.stats.framesSeen} frames emitidos · ${status.stats.framesSkipped} ignorados`
          : "Percepção contínua parada",
      );
      return;
    }
    applyPerceptionState(true, "Iniciando sessão WGC/D3D11 e aguardando o primeiro frame...");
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
      applyPerceptionState(
        status.running,
        `Sessão ativa · ${status.fps} fps · change gate ${status.changeThreshold} · heartbeat ${status.heartbeatMs} ms`,
      );
    } catch (error) {
      applyPerceptionState(false, `Falha ao iniciar: ${String(error)}`);
      liveState.classList.add("error");
      liveState.textContent = "Erro";
      showToast(`Falha ao iniciar percepção: ${String(error)}`);
    }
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
  if (armedExecButton) {
    armedExecButton.classList.remove("arm");
    armedExecButton.dataset.armed = "false";
    delete armedExecButton.dataset.confirmationToken;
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
              : `Drive ativo · alvo: ${target} · aprovação por passo · Esc 2× ou troca de foco interrompem.`;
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
  const confirmationToken = confirmRisk
    ? button.dataset.confirmationToken ?? null
    : null;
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
      button.dataset.armed = "true";
      button.dataset.confirmationToken = outcome.confirmationToken ?? "";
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
    planHint.textContent = "Streaming de deepseek-flash · classificando ações...";
  }
}

function finishPlanUi(status: "done" | "error", hint: string): void {
  planRunning = false;
  planBtn.disabled = false;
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

async function runPlan(continueCycle = false): Promise<void> {
  if (planRunning) return;
  if (planExecuting) {
    showToast("Aguarde a execução da ação aprovada terminar antes de gerar um novo plano.");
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
  const token = `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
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
  void checkOcm();
  void loadPrivacyState();
  void loadAppSettings();
  void setupGlobalStopEvents();
  void setupPerceptionEvents().then(restorePerception);
  void setupPlanEvents().then(() => {
    refreshExecUi();
  });
}

sendBtn.addEventListener("click", () => void runDryRun());
previewSwitch.addEventListener("click", () => void togglePreview());
ocmCheckBtn.addEventListener("click", () => void checkOcm());
secretSaveBtn.addEventListener("click", () => void saveDeepSeekKey());
secretClearBtn.addEventListener("click", () => void clearDeepSeekKey());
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
captureBtn.addEventListener("click", () => void captureScreen());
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

document.querySelectorAll<HTMLButtonElement>(".quick-chip").forEach((chip) => {
  chip.addEventListener("click", () => {
    const prompt = chip.dataset.prompt ?? "";
    promptInput.value = prompt;
    promptInput.focus();
    void runDryRun(prompt);
  });
});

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


void bootstrap();
