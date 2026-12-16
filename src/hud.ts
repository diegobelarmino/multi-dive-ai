import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

/**
 * Minimized floating HUD state emitted by the backend on `hud://state`.
 * Known statuses: idle | planning | executing | awaiting_approval | completed |
 * error | stopped (other backend statuses are rendered with the neutral style).
 */
interface HudState {
  status: string;
  title: string;
  detail: string;
  goal: string | null;
  planId: number | null;
  totalSteps: number;
  completedSteps: number;
  currentStep: number | null;
  progressPercent: number | null;
  pauseSupported: boolean;
  mode: string;
  privateMode: boolean;
  updatedAtMs: number;
}

const KNOWN_STATUSES = new Set([
  "idle",
  "planning",
  "executing",
  "awaiting_approval",
  "completed",
  "error",
  "stopped",
]);

const STATUS_FALLBACK_TITLES: Record<string, string> = {
  idle: "Aguardando",
  planning: "Planejando",
  executing: "Executando",
  awaiting_approval: "Aguardando aprovação",
  completed: "Concluído",
  error: "Erro",
  stopped: "Parado",
};

const PREVIEW_STATE: HudState = {
  status: "executing",
  title: "Executando",
  detail: "Abrindo o navegador... (2/5)",
  goal: "Abrir o navegador e pesquisar sobre Rust",
  planId: null,
  totalSteps: 5,
  completedSteps: 2,
  currentStep: 3,
  progressPercent: 40,
  pauseSupported: false,
  mode: "drive",
  privateMode: false,
  updatedAtMs: Date.now(),
};

const PAUSE_UNSUPPORTED_TITLE =
  "Pausar não é suportado neste modo — use Parar para interromper";
const PAUSE_UNAVAILABLE_TITLE =
  "Pausar ainda não está disponível — use Parar para interromper";

const pill = document.getElementById("hud-pill");
const titleEl = document.getElementById("hud-title");
const detailEl = document.getElementById("hud-detail");
const progressEl = document.getElementById("hud-progress");
const progressFillEl = document.getElementById("hud-progress-fill");
const pauseBtn = document.getElementById("hud-pause-btn") as HTMLButtonElement | null;
const stopBtn = document.getElementById("hud-stop-btn") as HTMLButtonElement | null;
const expandBtn = document.getElementById("hud-expand-btn") as HTMLButtonElement | null;

let lastRenderKey = "";
let lastRenderedUpdatedAtMs = 0;
let stopPending = false;
let showMainPending = false;

function hasTauri(): boolean {
  return "__TAURI_INTERNALS__" in window;
}

function normalizeStatus(raw: unknown): string {
  if (typeof raw !== "string") return "idle";
  const value = raw.trim().toLowerCase();
  if (KNOWN_STATUSES.has(value)) return value;
  return /^[a-z][a-z_]{0,31}$/.test(value) ? value : "idle";
}

function cleanText(raw: unknown, fallback: string, maxLength: number): string {
  const source = typeof raw === "string" ? raw : "";
  const collapsed = source.replace(/\s+/g, " ").trim();
  const text = collapsed || fallback;
  return text.length > maxLength ? `${text.slice(0, maxLength - 1)}…` : text;
}

function normalizePercent(raw: unknown): number | null {
  if (typeof raw !== "number" || !Number.isFinite(raw)) return null;
  return Math.min(100, Math.max(0, raw));
}

function normalizeState(raw: unknown): HudState {
  const record = (raw && typeof raw === "object" ? raw : {}) as Record<string, unknown>;
  const status = normalizeStatus(record.status);
  const title = cleanText(record.title, STATUS_FALLBACK_TITLES[status] ?? "MultiDive AI", 96);
  const detail = cleanText(record.detail, "", 220);
  const currentStep =
    typeof record.currentStep === "number" && Number.isFinite(record.currentStep)
      ? record.currentStep
      : null;
  return {
    status,
    title,
    detail,
    goal: typeof record.goal === "string" ? record.goal : null,
    planId:
      typeof record.planId === "number" && Number.isFinite(record.planId) ? record.planId : null,
    totalSteps:
      typeof record.totalSteps === "number" && Number.isFinite(record.totalSteps)
        ? record.totalSteps
        : 0,
    completedSteps:
      typeof record.completedSteps === "number" && Number.isFinite(record.completedSteps)
        ? record.completedSteps
        : 0,
    currentStep,
    progressPercent: normalizePercent(record.progressPercent),
    pauseSupported: record.pauseSupported === true,
    mode: typeof record.mode === "string" ? record.mode : "",
    privateMode: record.privateMode === true,
    updatedAtMs:
      typeof record.updatedAtMs === "number" && Number.isFinite(record.updatedAtMs)
        ? record.updatedAtMs
        : 0,
  };
}

function shortError(error: unknown): string {
  const raw =
    error instanceof Error
      ? error.message
      : typeof error === "string"
        ? error
        : "Não foi possível ler o estado do HUD.";
  const normalized = raw.replace(/\s+/g, " ").trim();
  if (!normalized) return "Não foi possível ler o estado do HUD.";
  return normalized.length > 120 ? `${normalized.slice(0, 117)}...` : normalized;
}

function updatePauseButton(pauseSupported: boolean): void {
  if (!pauseBtn) return;
  // Pausa ainda não tem comando no backend: mantém o controle sempre desabilitado
  // e explica o motivo no tooltip (o botão Parar continua sendo a ação real).
  pauseBtn.disabled = true;
  pauseBtn.setAttribute("aria-disabled", "true");
  pauseBtn.title = pauseSupported ? PAUSE_UNAVAILABLE_TITLE : PAUSE_UNSUPPORTED_TITLE;
}

function syncStopButton(): void {
  if (!stopBtn) return;
  stopBtn.disabled = stopPending;
  if (stopPending) {
    stopBtn.setAttribute("aria-busy", "true");
  } else {
    stopBtn.removeAttribute("aria-busy");
  }
}

function updateProgress(percent: number | null, status: string): void {
  if (!progressEl || !progressFillEl) return;
  if (percent !== null) {
    progressEl.hidden = false;
    progressEl.classList.remove("indeterminate");
    progressFillEl.style.width = `${percent}%`;
    progressEl.setAttribute("aria-valuenow", String(Math.round(percent)));
    progressEl.setAttribute("aria-valuetext", `${Math.round(percent)}%`);
    return;
  }
  if (status === "planning" || status === "executing") {
    progressEl.hidden = false;
    progressEl.classList.add("indeterminate");
    progressFillEl.style.width = "";
    progressEl.removeAttribute("aria-valuenow");
    progressEl.setAttribute("aria-valuetext", "Em andamento");
    return;
  }
  progressEl.hidden = true;
  progressEl.classList.remove("indeterminate");
  progressFillEl.style.width = "0%";
  progressEl.removeAttribute("aria-valuenow");
  progressEl.removeAttribute("aria-valuetext");
}

function renderState(raw: unknown, preview: boolean): void {
  const state = normalizeState(raw);
  // Ignore out-of-order state (e.g. a slower initial get_hud_state invoke
  // resolving after a newer hud://state event); ties are allowed.
  if (!preview && state.updatedAtMs < lastRenderedUpdatedAtMs) return;
  if (state.updatedAtMs > lastRenderedUpdatedAtMs) {
    lastRenderedUpdatedAtMs = state.updatedAtMs;
  }
  const key = JSON.stringify([
    preview ? 1 : 0,
    state.status,
    state.title,
    state.detail,
    state.progressPercent,
    state.pauseSupported,
  ]);
  if (key === lastRenderKey) return;
  lastRenderKey = key;
  if (pill) {
    pill.dataset.status = state.status;
    pill.dataset.preview = preview ? "true" : "false";
  }
  if (titleEl) titleEl.textContent = state.title;
  if (detailEl) detailEl.textContent = state.detail;
  updateProgress(state.progressPercent, state.status);
  updatePauseButton(state.pauseSupported);
  syncStopButton();
}

function renderError(error: unknown): void {
  const detail = shortError(error);
  const key = `error:${detail}`;
  if (key === lastRenderKey) return;
  lastRenderKey = key;
  if (pill) {
    pill.dataset.status = "error";
    pill.dataset.preview = "false";
  }
  if (titleEl) titleEl.textContent = "HUD indisponível";
  if (detailEl) detailEl.textContent = detail;
  if (progressEl) {
    progressEl.hidden = true;
    progressEl.classList.remove("indeterminate");
    progressEl.removeAttribute("aria-valuenow");
    progressEl.removeAttribute("aria-valuetext");
  }
  if (progressFillEl) progressFillEl.style.width = "0%";
  updatePauseButton(false);
  syncStopButton();
}

function showActionError(prefix: string, error: unknown): void {
  if (!detailEl) return;
  const line = `${prefix}: ${shortError(error)}`;
  detailEl.textContent = line.length > 220 ? `${line.slice(0, 219)}…` : line;
  if (pill) {
    pill.dataset.status = "error";
    pill.dataset.preview = "false";
  }
  // Permite que o próximo evento de estado restaure o status e o detalhe reais
  // mesmo se o payload for idêntico ao último renderizado.
  lastRenderKey = "";
  syncStopButton();
}

async function requestStop(): Promise<void> {
  if (!hasTauri() || stopPending) return;
  stopPending = true;
  syncStopButton();
  try {
    await invoke<boolean>("hud_stop");
  } catch (error) {
    showActionError("Falha ao parar", error);
  } finally {
    stopPending = false;
    syncStopButton();
  }
}

async function requestShowMain(): Promise<void> {
  if (!hasTauri() || showMainPending) return;
  showMainPending = true;
  try {
    await invoke<boolean>("hud_show_main");
  } catch (error) {
    showActionError("Falha ao abrir a janela principal", error);
  } finally {
    showMainPending = false;
  }
}

async function initHud(): Promise<void> {
  if (!hasTauri()) {
    // Prévia em navegador comum (QA visual): estado de demonstração explícito.
    renderState(PREVIEW_STATE, true);
    return;
  }
  try {
    await listen<HudState>("hud://state", (event) => {
      const payload: unknown = event.payload;
      if (payload && typeof payload === "object") {
        renderState(payload, false);
      } else {
        renderError("Estado do HUD inválido.");
      }
    });
    const initial = await invoke<HudState>("get_hud_state");
    if (initial && typeof initial === "object") {
      renderState(initial, false);
    } else {
      renderError("Estado do HUD indisponível.");
    }
  } catch (error) {
    renderError(error);
  }
}

stopBtn?.addEventListener("click", () => void requestStop());
expandBtn?.addEventListener("click", () => void requestShowMain());
pill?.addEventListener("click", (event) => {
  const target = event.target;
  if (target instanceof Element && target.closest(".hud-actions")) return;
  void requestShowMain();
});

void initHud();
