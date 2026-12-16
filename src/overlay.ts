interface OverlayAnnotation {
  kind: "ring" | "arrow" | "text" | "click_ripple";
  point?: { x: number; y: number };
  from?: { x: number; y: number };
  to?: { x: number; y: number };
  text?: string;
  label?: string;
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

/**
 * Render annotations using normalized 0..1000 coordinates relative to the
 * overlay viewport. The native overlay positions itself over the target monitor.
 */
export function renderAnnotations(annotations: OverlayAnnotation[]): void {
  if (!root) return;
  root.querySelectorAll(".overlay-marker, .overlay-label").forEach((node) => node.remove());
  if (annotations.length === 0) {
    empty?.classList.remove("visible");
    return;
  }
  empty?.classList.remove("visible");
  const { clientWidth, clientHeight } = root;

  for (const annotation of annotations) {
    const point = normalizePoint(annotation.point ?? annotation.to);
    if (!point) continue;
    const left = (point.x / 1000) * clientWidth;
    const top = (point.y / 1000) * clientHeight;

    const marker = document.createElement("div");
    marker.className = "overlay-marker";
    marker.style.left = `${left}px`;
    marker.style.top = `${top}px`;
    root.appendChild(marker);

    const labelText = annotation.label ?? annotation.text;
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

// Tauri event hook is added when the native overlay controller is wired in
// Phase 1. Expose a small global for manual previewing during development.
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
