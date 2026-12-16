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
  previewOnly: boolean;
  features: FeatureView[];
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
const ocmTag = byId<HTMLSpanElement>("ocm-tag");
const ocmDot = byId<HTMLSpanElement>("ocm-dot");
const ocmDetail = byId<HTMLSpanElement>("ocm-detail");
const ocmCheckBtn = byId<HTMLButtonElement>("ocm-check-btn");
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

let perceptionRunning = false;
let perceptionEventsReady = false;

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
    previewOnly: true,
    features: [
      { id: "safety", label: "Safety gate fail-closed", status: "ready", detail: "Regras de risco, bloqueio de comandos destrutivos e confirmação humana." },
      { id: "provider", label: "DeepSeek vision payload + SSE", status: "ready", detail: "Payload multimodal, thinking desligado e decoder SSE incremental testados." },
      { id: "ocm", label: "Ponte opencode-master", status: "ready", detail: "Allowlist, execução sem shell e redação de segredos no CLI ocm." },
      { id: "capture", label: "Captura WGC/D3D11 + loop change-gated", status: "ready", detail: "Sessão WGC persistente (~4 fps, change gate + heartbeat) e captura sob demanda com fallback GDI; frames JPEG 1280 px apenas em memória." },
      { id: "input", label: "UI Automation + SendInput", status: "next", detail: "Próxima fase: ações em background e Drive com interrupção do usuário." },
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
  return risk;
}

function applyPreviewState(previewOnly: boolean): void {
  previewSwitch.setAttribute("aria-checked", String(previewOnly));
  sidebarPill.classList.toggle("live", !previewOnly);
  const strong = sidebarPill.querySelector("strong");
  const span = sidebarPill.querySelector("span");
  if (strong) strong.textContent = previewOnly ? "Preview ativo" : "Execução real";
  if (span) {
    span.textContent = previewOnly
      ? "Nada é executado sem aprovação"
      : "Executor de desktop entra na Fase 1";
  }
  if (appInfo) appInfo.previewOnly = previewOnly;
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

  keyState.textContent = info.apiKeyPresent ? "Configurada" : "Não configurada";
  keyState.className = `key-state ${info.apiKeyPresent ? "ok" : "warn"}`;
  modelTag.textContent = info.apiKeyPresent ? "Pronto" : "Falta a chave";
  modelTag.className = `tag ${info.apiKeyPresent ? "ok" : "amber-tag"}`;
  providerNote.innerHTML = info.apiKeyPresent
    ? "Chave detectada no ambiente ou cofre do Windows. O app nunca exibe o valor; logs e saídas do OCM são redigidos."
    : "Defina <code>DEEPSEEK_API_KEY</code> ou salve a chave no Windows Credential Manager/DPAPI. O app não lê nem grava a chave em arquivos do repositório.";

  applyPreviewState(info.previewOnly);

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
    allowed: "Permitido pela política — executor real chega na Fase 1",
  };
  sessionState.textContent = stateByStatus[result.status] ?? "Aguardando seu comando";
}

async function togglePreview(): Promise<void> {
  if (!appInfo) return;
  const current = previewSwitch.getAttribute("aria-checked") === "true";
  const next = !current;
  try {
    const enabled = isTauri
      ? await invoke<boolean>("set_preview_mode", { enabled: next })
      : next;
    applyPreviewState(enabled);
    showToast(
      enabled
        ? "Preview ativado: nada será executado no desktop."
        : "Preview desativado: ações seguras passariam pela política. O executor real ainda não está conectado.",
    );
  } catch (error) {
    showToast(`Não foi possível alterar o modo: ${String(error)}`);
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
  void setupPerceptionEvents().then(restorePerception);
}

sendBtn.addEventListener("click", () => void runDryRun());
previewSwitch.addEventListener("click", () => void togglePreview());
ocmCheckBtn.addEventListener("click", () => void checkOcm());
captureBtn.addEventListener("click", () => void captureScreen());
liveBtn.addEventListener("click", () => void togglePerception());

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
    showToast("Preview é o único modo conectado nesta build de fundação.");
  });
});

void bootstrap();
