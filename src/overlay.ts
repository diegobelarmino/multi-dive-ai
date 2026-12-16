import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

interface OverlayAnnotation {
  kind: "ring" | "click_ripple" | "text" | string;
  point?: { x: number; y: number };
  label?: string | null;
  text?: string | null;
}

interface OverlayPayload {
  title?: string;
  sequence?: number;
  annotations: OverlayAnnotation[];
}

const root = document.getElementById("overlay-root");
const empty = document.getElementById("overlay-empty");

function normalizePoint(point: { x: number; y: number } | undefined): { x: number; y: number } | null {
  if (!point) return null;
  const x = Math.min(1000, Math.max(0, Number(point.x)));
  const y = Math.min(1000, Math.max(0, Number(point.y)));
  if (!Number.isFinite(x) || !Number.isFinite(y)) return null;
  return { x, y };
}

function clearAnnotations(): void {
  root
    ?.querySelectorAll(".overlay-marker, .overlay-label, .overlay-note")
    .forEach((node) => node.remove());
}

/**
 * Render annotations using normalized 0..1000 coordinates relative to the
 * overlay viewport. The native overlay positions itself over the target monitor.
 */
export function renderAnnotations(annotations: OverlayAnnotation[]): void {
  if (!root) return;
  clearAnnotations();
  if (annotations.length === 0) {
    empty?.classList.remove("visible");
    return;
  }
  empty?.classList.remove("visible");
  const { clientWidth, clientHeight } = root;

  for (const annotation of annotations) {
    const point = normalizePoint(annotation.point);
    if (!point) continue;
    const left = (point.x / 1000) * clientWidth;
    const top = (point.y / 1000) * clientHeight;
    const labelText = annotation.label ?? annotation.text ?? "";

    if (annotation.kind === "text") {
      if (!labelText) continue;
      const note = document.createElement("div");
      note.className = "overlay-note";
      note.textContent = labelText;
      note.style.left = `${left}px`;
      note.style.top = `${top}px`;
      root.appendChild(note);
      continue;
    }

    const marker = document.createElement("div");
    marker.className = `overlay-marker ${annotation.kind}`;
    marker.style.left = `${left}px`;
    marker.style.top = `${top}px`;
    root.appendChild(marker);

    if (labelText) {
      const label = document.createElement("div");
      label.className = "overlay-label";
      label.textContent = labelText;
      label.style.left = `${left}px`;
      label.style.top = `${top}px`;
      root.appendChild(label);
    }
  }
}

async function initTauriOverlay(): Promise<void> {
  if (!("__TAURI_INTERNALS__" in window)) return;
  try {
    await listen<OverlayPayload>("overlay://annotations", (event) => {
      renderAnnotations(event.payload?.annotations ?? []);
    });
    await listen<unknown>("overlay://clear", () => {
      renderAnnotations([]);
    });
    const pending = await invoke<OverlayPayload | null>("get_overlay_payload");
    if (pending) {
      renderAnnotations(pending.annotations ?? []);
    }
  } catch (error) {
    console.warn("MultiDive overlay bridge unavailable:", String(error));
  }
}

// Expose a small global for manual previewing during development.
declare global {
  interface Window {
    multidiveOverlay?: {
      render: typeof renderAnnotations;
      show: () => void;
      hide: () => void;
    };
  }
}

window.multidiveOverlay = {
  render: renderAnnotations,
  show: () => {
    empty?.classList.add("visible");
    renderAnnotations([]);
  },
  hide: () => {
    empty?.classList.remove("visible");
    renderAnnotations([]);
  },
};

void initTauriOverlay();
