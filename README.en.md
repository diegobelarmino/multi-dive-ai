# MultiDive AI

[Português](README.md) | **English**

A lightweight desktop agent for **Windows**, built with **Rust + Tauri 2 + WebView2**,
inspired by the real-time experience of OpenAI Skydive. It controls the desktop by text
or voice, watches the screen continuously, acts safely, and talks to cloud models such as
**DeepSeek** — while also controlling **opencode-master**.

> **Clean-room:** this project is written from scratch. We studied the architecture of
> existing open-source projects only as inspiration for ideas; no code from them is copied.
> See [`docs/CLEAN-ROOM.md`](docs/CLEAN-ROOM.md).

## Goals

- **Windows first:** native capture (Windows Graphics Capture + fallback), UI Automation,
  SendInput with focus/occlusion guards, tray, global hotkey and transparent overlay.
- **Lightweight and fast:** Rust core, Tauri 2 + WebView2 UI, no Electron or bundled Python;
  small installer and low memory footprint.
- **Cloud and local models:** DeepSeek (`deepseek-flash`) as default provider,
  OpenAI-compatible gateways, Ollama/LM Studio; local or cloud voice.
- **Safe by default:** Preview/Dry-run default, confirmations for destructive/sensitive
  actions, double-Esc stop, user input always wins, Windows Credential Manager/DPAPI for
  secrets, fail-closed policy.
- **opencode-master integration:** typed OCM CLI bridge, OpenCode/OCM window automation and
  bidirectional MCP.
- **Ready for macOS and Linux:** portable core with OS APIs behind `mda-platform` traits;
  Windows is the MVP, native ports follow later.

## Stack

| Layer | Technology |
| --- | --- |
| Desktop app | Tauri 2 + WebView2 (Windows), future WKWebView/WebKitGTK |
| Frontend | Vite + plain TypeScript + custom CSS (no heavy framework) |
| Core | Rust workspace (`mda-core`, `mda-safety`, `mda-provider`, `mda-session`, `mda-mcp`, `mda-ocm`, `mda-platform`, `mda-win`) |
| Windows | `windows` crate: WGC/D3D11, UI Automation, SendInput, WASAPI, WIC |
| Models | DeepSeek Chat Completions SSE (`deepseek-flash`, vision, thinking off); HTTP/SSE clients on `ureq` + rustls (blocking) and `reqwest` + rustls/tokio (cancellable async for the plan) |
| Voice | WASAPI + optional local STT (Whisper/ONNX) or DeepSeek ASR |
| MCP | Local stdio/HTTP server with bearer token and the same safety gate |
| Secrets | Windows Credential Manager / DPAPI; `DEEPSEEK_API_KEY` env also supported |

## Current status (work in progress)

- **Phase 0 complete:** Rust core, fail-closed safety gate, DeepSeek payload/SSE, allow-listed/redacted OCM bridge, elegant Tauri UI, CI, NSIS (~3.6 MiB) and MSI (~5.2 MiB) installers.
- **Phase 1 complete (implementation):** real **Windows Graphics Capture + D3D11** capture with **GDI** fallback, **persistent WGC session** and **change-gated loop (~4 fps + heartbeat)** validated on a 1920×1080 desktop; release steady-state capture ~3 ms + encode ~6 ms per emitted frame (~1 ms average tick). The UI includes on-demand preview and **live continuous perception** with telemetry (`StreamStats` includes bounded recent-latency windows for capture, encode, tick and emit interval), all in memory. Deterministic fixture tests (`crates/mda-win/tests/pipeline_fixture.rs`) cover the change gate, JPEG encoding, frame ring and latency stats with synthetic frames; real capture/WGC/GDI remains manually validated on a desktop.
- **DeepSeek dry-run planner:** real HTTP/SSE transport (`mda-provider` + `mda-session`) streaming `deepseek-flash` through the cancellable async client; the **Plano dry-run com DeepSeek** card shows each step with its safety-gate verdict (`allow`/`confirm`/`block`) and executes nothing during planning, with **opt-in** screenshot (off by default, fresh capture with the main window and HUD hidden), responsive `Cancelar` (the stream is dropped in ~25 ms) and one plan at a time. Cancelling before send uploads nothing; frames are not cached or persisted.
- **DeepSeek key in the Windows vault:** the Model & Provider card saves/removes the key in **Windows Credential Manager** (target `MultiDiveAI/DeepSeekApiKey`) without ever returning it to the UI; `DEEPSEEK_API_KEY` in the environment wins. Keys are validated (8–512 chars, no whitespace/control), redacted from logs/errors and used by the dry-run plan.
- **Replanning cycle:** after executing at least one approved step, **Continuar ciclo** resends the same goal + a fresh opt-in frame + a summary of already-executed steps (up to 24) to `deepseek-flash`, producing the next plan without repeating actions; the persisted **Replanejar ao executar (contínuo)** toggle schedules that next cycle automatically after each approved execution. Every step still requires explicit approval.
- **Multi-monitor and persistence:** plans are bound to the target's monitor (capture, coordinates, overlay and execution use the same geometry; if the monitor moves/resizes, a new plan is required). Excluded apps and the auto-replan preference are saved to `%APPDATA%\MultiDiveAI\settings.json` (private mode is intentionally not persisted).
- **Tray and global shortcut:** the tray icon offers Show, Stop plan/perception and Quit; closing the main window hides it to the tray. `Ctrl+Alt+Q` works while the app is in the background and cancels the active plan, stops continuous perception and clears the overlay.
- **Privacy, exclusions and preview:** the **Privacidade & Exclusões** card toggles private mode (blocks planning, capture, perception, UIA, overlay and execution; stops perception and clears target/caches/plan) and keeps an excluded-executable list (e.g. `notepad.exe`) that can never become a target. Every plan step has **Pré-visualizar**, which highlights it on the overlay from any mode without executing anything.
- **Approved execution (Drive):** in Drive mode each step of the last plan has an **Executar** button; sensitive/destructive steps require two-step confirmation (backend-issued nonce, 5 s), the target is the last external foreground window and is revalidated (handle + PID + bounds), and physical keyboard/mouse input, double-Esc (including during the target activation window) or focus takeover interrupts. Blocked steps never run; nothing runs in Preview.
- **Background with UI Automation:** Background mode runs approved steps without moving the mouse or injecting keyboard input — click via `Invoke`/`Toggle`/`SelectionItem`/`ExpandCollapse`, right-click via `ExpandCollapse`, scroll via `ScrollPattern` and an interruptible `wait`; physical keyboard/mouse input or double-Esc also interrupt. The **Árvore acessível do alvo** card reads a bounded UIA snapshot without exposing passwords or values; double-click, keyboard and movement still require Drive.
- **Guide with native overlay:** Guide mode highlights the chosen step on a transparent always-on-top click-through overlay (`overlay://annotations`), positioned on the primary monitor with a ring/ripple at the point or a text note; nothing is executed or injected, and the overlay closes on mode change, new plan, target change/closure or **Ocultar overlay**.
- **OCM with two-step approval:** the opencode-master card runs allow-listed commands directly (no shell) with redacted output; mutating commands (`rules add`, `skills enable`, `secrets exec`…) return `approval_required` with a single-use 10 s nonce bound to the exact args and only run after confirmation; classification is fail-closed (mixed commands such as `rules`/`skills`/`mcp`/`worktree` are allowed only when bare or with a safe read subcommand and read-only flags; read-only commands only when bare or with read-only flags; any other argument requires approval) and `secrets reveal`/`--reveal` and `--value*` flags stay denied.
- **Onboarding and low-level hooks:** on first run, a guided dialog (`role="dialog"`, `aria-modal`) shows execution mode, DeepSeek key presence/source, global shortcut and hook status; **Concluir configuração** persists `onboardingCompleted` in `%APPDATA%\MultiDiveAI\settings.json` (private mode is still not persisted) and **Agora não**/`Esc` only dismiss for the session. `WH_KEYBOARD_LL`/`WH_MOUSE_LL` hooks are observe-only (never suppress input, ignore injected events including lower-integrity flags, double-Esc within 600 ms ignores keyboard auto-repeat/key-up required and is dispatched on a bounded worker) and set a global takeover flag for Drive/Background; each registration carries an owner/generation and per-thread liveness (a stale teardown cannot clear a newer registration or signal a dead thread) and is torn down on app exit; `Ctrl+Alt+Q` and polling remain. Windows needs no separate OS capture/accessibility prompt in this build; real hook behavior still needs manual desktop validation.
- **Local MCP server and OCM preset:** the **OCM Automação & MCP** card starts/stops a loopback MCP HTTP server (`http://127.0.0.1:<ephemeral port>/mcp`) with a 32-byte bearer token held in session memory only (constant-time compare, never displayed/logged/returned in status), tools `observe`, `screenshot`, `act`, `run_goal`, `status` and `stop`, 1 MiB body / 8 KiB header caps, a 5 s connection-read deadline (headers/body) with a 2 s socket timeout, `Cache-Control: no-store` + `X-Content-Type-Options: nosniff` and no permissive CORS. `run_goal` only creates a dry-run plan (no execution) and returns a non-secret `clientToken`; plans created through MCP are dry-run only and `act` refuses them — the MultiDive UI does not load MCP-origin plans, so to execute them generate the plan from the MultiDive AI UI (UI-created plans can be acted on by a caller holding the UI-issued `clientToken`). `act` only executes steps of plans created/approved in the UI through the same `execute_plan_step`, never self-confirms (sensitive/destructive returns `needs_confirmation` with the token/nonce removed, and confirmation happens only in the MultiDive UI) and clears pending confirmation only when plan/sequence/nonce match. Shutdown is checked before dispatching the handler and the response is suppressed if shutdown is observed during the call; an already-dispatched backend call is not bounded by the 5 s deadline (e.g. `run_goal` uses the provider's 60 s timeout; execution is bounded by action limits) and may outlive `stop_mcp_server` up to that limit. **Gerar preset OCM** (explicit click) shows the structurally redacted OCM/OpenCode JSON for server `multidive` by default, without the token; the full preset with `Authorization: Bearer <token>` appears only after clicking **Revelar preset completo (contém token)**, with a secret warning, is held only in page memory and is cleared/hidden on error or when the server stops.
- **OCM automation and project launcher:** the allow-listed `orchestrate`/`plan` profile types `/orchestrate`/`/plan` (plus optional task) and Enter into the last external foreground window in **Drive** mode only, with a fresh `SafetyGate` on both steps, two-step confirmation (single-use 5 s nonce bound to command/profile/target), blocking in Preview/Guide/Background/private mode, an excluded-apps check before any confirmation nonce is issued and a re-check immediately before typing, plus a takeover check between typing and Enter. **Abrir no OpenCode** launches `MDA_OPENCODE_BIN` or `opencode` without a shell, with the project directory as `current_dir`, main-window only and refused in private mode (strips the Windows verbatim prefix `\\?\C:\...` -> `C:\...` and rejects `\\?\UNC\...`, `\\?\Volume{...}` and UNC/device paths).
- **Redesigned UI and collapsible sidebar:** dark premium palette (background `#080E1B`, sidebar `#0B1424`, surface `#111C30`, border `#243651`, primary `#0878F9`, cyan `#34D9E8`, success `#16C784`, warning `#F5B942`, danger `#F05D67`, text `#F1F5FC`, muted `#91A1B8`), 220px sidebar with active navigation, two-column content grid responsive from 1280×720 to 1920×1080/DPI, standardized cards/controls, restyled onboarding modal and updated overlay palette. All 110 original IDs/handlers and IPC commands are preserved; the prompt counter (`0 / 2000`, `#prompt-count`) and the **Gerar plano agora** CTA (`#plan-empty-cta`) in the empty plan state were added using the same plan flow. Feature detail `<p>` stays in the DOM but is hidden visually in the compact roadmap strip. `#sidebar-collapse-btn` toggles `.shell.sidebar-collapsed` (68px icon-only sidebar; labels, build-meta and compact preview pill hidden), updates `aria-expanded`/`aria-label`, and persists the preference only in `localStorage["multidive.sidebarCollapsed"]` (UI-only); it is hidden at ≤900px where the sidebar becomes horizontal.
- **Minimized floating HUD:** new Tauri `hud` window (`hud.html`, `src/hud.ts`, `src/hud.css`, Vite multi-entry), 480×88, transparent, decorations off, always-on-top, skipTaskbar, hidden while idle and non-focusable (`focusable=false`, never `set_focus`), positioned top-right of the primary monitor with a 24px margin by the backend (`sync_hud_window`). It is only a projection of existing state — no second engine, no polling and no new capture: state derives from `AppState`/`last_plan`/phase and is emitted on `hud://state` (`emit_to("hud", ...)` with global fallback) on real transitions (`planning`/`executing`/`awaiting_approval`/`completed`/`error`/`stopped`/`idle`, private mode, mode changes, global stop, cancel). Commands: `get_hud_state` (read-only camelCase `HudState`: status/title/detail/goal/planId/totalSteps/completedSteps/currentStep/progressPercent/pauseSupported/mode/privateMode/updatedAtMs), `hud_stop` and `hud_show_main` (restricted to `hud`/`main` webviews; the first calls `trigger_global_stop`, the second shows/focuses main). The HUD never confirms sensitive/destructive actions and carries no nonces, `clientToken` or secrets; text is redacted/truncated (≤140 detail / ≤120 goal); progress counts executable work only (excluding `Blocked`/`Done`/`Ask`; 100% when all are done, hidden when there are none) while `totalSteps`/`completedSteps` remain real plan counts; **Pause** stays disabled (`pauseSupported=false`, no pause backend), **Stop** uses global stop (`Ctrl+Alt+Q`/tray/main remain available) and **Expand** shows main. During `executing` the HUD is click-through so Drive clicks pass to the target; during the opt-in plan screenshot it is hidden together with the main window (`WindowRevealGuard` + `hud_capture_suppressed`, serialized by the leaf `hud_window_sync` mutex) so it never appears in frames sent to DeepSeek. In private mode the HUD disappears and stale terminal overrides are cleared; global stop while idle does not pop the HUD. The `default` capability includes `hud` with `core:default` only and CSP is unchanged. Known limitations: HUD buttons are mouse-only (non-focusable window; keyboard users use main/tray/hotkey), terminal HUD states stay visible until the next plan/stop/private mode, and not all legacy custom commands are webview-label-gated (pre-existing); real HUD visibility, click-through, transparency and Drive interaction still require manual desktop validation.
- **Next:** voice, manual real-desktop validation (capture/WGC/GDI/UIA/SendInput/hooks and the real floating HUD: visibility/click-through/transparency/Drive interaction), Authenticode signing + beta, and macOS/Linux ports. The dependency policy (`cargo deny check`/`cargo audit`) was verified locally on 2026-12-16 (cargo-deny 0.22.3: all checks ok; cargo-audit 0.23.0: 0 vulnerabilities across 426 dependencies) and is wired into CI. Verification on the current tree on 2026-12-16: `cargo test --workspace` 258 passed, 1 ignored (manual real-desktop capture); clippy/fmt/`npm run build` (`dist/hud.html` emitted) passed; `npm run tauri build` produced release `multidive.exe` plus NSIS (3.59 MiB) and MSI (5.24 MiB); the release executable smoke opened the main window with HUD and overlay hidden at idle.

## Documentation

- [`docs/en/ARCHITECTURE.md`](docs/en/ARCHITECTURE.md)
- [`docs/CLEAN-ROOM.md`](docs/CLEAN-ROOM.md)
- [`docs/ROADMAP.md`](docs/ROADMAP.md)
- [`docs/THREAT-MODEL.md`](docs/THREAT-MODEL.md)

## Development

```bash
npm install
npm run dev          # Vite on http://localhost:1420
npm run tauri dev    # Tauri app in development
npm test             # Rust workspace tests
npm run build        # Frontend build
npm run tauri build  # Windows installer (NSIS/MSI)
```

## DeepSeek configuration

- Base URL: `https://api.deepseek.com`
- Vision/planner model: **`deepseek-flash`** (V4.1-Flash-1214, images + tool calls + JSON)
- `deepseek-v4-pro` is text-only and is rejected for screen planning.
- Streaming SSE with `thinking: { "type": "disabled" }` for low latency.
- Two real HTTP/SSE clients with the same policy: blocking `DeepSeekClient` (`ureq` 2 + rustls) and async `DeepSeekAsyncClient` (`reqwest` 0.12 rustls + tokio), used by the Tauri plan so the stream is dropped on cancel/stop. HTTPS for remote hosts and HTTP only on loopback, no redirects, 60 s wall-clock deadline per plan, 2 MiB response cap and 1 MiB SSE buffer cap; errors are sanitized and truncated.
- Key: `DEEPSEEK_API_KEY` in the environment (takes precedence) or saved through the **Model & Provider** card in Windows Credential Manager; never in repo files and never returned to the UI.
- **Dry-run plan:** only sends the goal (plus, when the **opt-in** switch is on, a JPEG frame captured on the spot with the main window and HUD hidden) when you click **Plano DeepSeek**. Each planned action passes the safety gate and streams into the step list with risk and verdict; `plan://step` events are correlated per run (`planId`/`clientToken`) and deduplicated by sequence. The plan alone injects nothing into the desktop; cancelling before send uploads nothing. One plan at a time, with `Cancelar`; there is no frame cache and nothing is persisted.

## Modes and approved execution (Guide, Background and Drive)

- The app starts in **Preview** (default): nothing executes on the desktop. Modes are **Preview**, **Guide**, **Background** and **Drive**; switching is explicit and refused while an execution is running. The Preview switch syncs Preview ↔ Drive.
- With a completed plan, each eligible step shows **Executar** (or **Destacar** in Guide); `Done`, `Ask` and `blocked` steps cannot run (blocked never runs). A new plan invalidates the previous one and an executed step cannot run again.
- In **Guide** (executes nothing), **Destacar** calls `show_guide_step` and the app draws the annotation (ring/ripple or note) on the transparent always-on-top click-through overlay positioned on the target monitor; the window neither captures clicks nor activates the target. The overlay is cleared on mode change, new plan or **Ocultar overlay**.
- Sensitive/destructive steps require **two steps**: the first click requests a backend-issued confirmation (128-bit single-use nonce, 5 s TTL; a failed attempt invalidates the nonce); the second click confirms. `confirmRisk` alone is rejected.
- The target is the last external foreground window (kept in memory; never the app itself, invisible windows or the shell), identified by **handle + PID + window rect**: moving/resizing or switching windows/focus requires a new plan.
- In **Drive** (SendInput), execution reactivates and revalidates the exact foreground window, uses only the primary monitor and checks `WindowFromPoint` for clicks/scroll; double-Esc within 600 ms, focus takeover or target loss abort and release modifiers.
- In **Background**, the executor validates the target handle + PID + bounds and uses only UIA patterns (no `SendInput`, `SetCursorPos` or `SetForegroundWindow`), rejecting password fields, disabled/offscreen/cross-process elements, blank areas and double-click/keyboard/movement actions (`double_click`/`type`/`key`/`hotkey`/`move` require Drive; the UI disables those steps in Background and the backend is authoritative). UIA snapshots are bounded (depth/nodes; the UI uses 4/up to 80), never read `ValuePattern.CurrentValue` and hide password names/ids.
- Real injection (SendInput/UIA) runs on Windows only; automated tests cover pure validation/mapping/limits/gating (no real SendInput or UIA actions). Background actions and live UIA patterns still need manual verification against real apps.

## opencode-master integration

`mda-ocm` exposes allow-listed `ocm` CLI commands (`doctor`, `list`, `models`, `skills`,
`rules`, `mcp`, `memory`, `sessions`, `instincts`, `worktree`, `agentshield`, `canvas`,
`tools`, `secrets exec`) with redacted output and no shell. Mutating commands require
two-step explicit confirmation in the UI (`run_ocm_command` issues a single-use 10 s nonce
bound to the exact args; `secrets reveal`/`--value` stay denied).
The app also offers an automation profile to open OpenCode/OCM (project directory via
`MDA_OPENCODE_BIN` or `opencode`, shell-free) and type `/orchestrate`/`/plan` into the
OpenCode window in Drive mode only (fresh `SafetyGate` plus two-step confirmation when the
text is sensitive/destructive). The local MCP server (`mda-mcp`) exposes `observe`,
`screenshot`, `act`, `run_goal`, `status` and `stop` on loopback with a session bearer
token; the **OCM Automação & MCP** card starts/stops the server and generates the
OCM/OpenCode JSON preset for server `multidive` — the redacted preset is shown by default
and the token appears only in the full preset after an explicit click on **Revelar preset
completo (contém token)** with a secret warning; `act` only executes plans created/approved
in the UI (it refuses MCP `run_goal` plans, which are dry-run only and are not loaded by the
UI — to execute via MCP, generate the plan from the MultiDive AI UI) and never confirms
sensitive/destructive actions itself (confirmation happens in the MultiDive UI).

## License and ownership

MIT © 2026 Diego Belarmino. The source code, prompts, UI, tests and documentation in this
repository are our own original clean-room work; see [`LICENSE`](LICENSE),
[`NOTICE`](NOTICE) and [`docs/CLEAN-ROOM.md`](docs/CLEAN-ROOM.md). Third-party names
(DeepSeek, OpenAI, opencode-master, Windows, Tauri, WebView2, etc.) belong to their
respective owners and are used only for identification, without affiliation or
endorsement. Contributions are welcome under [`CONTRIBUTING.md`](CONTRIBUTING.md); see
also [`SECURITY.md`](SECURITY.md).
