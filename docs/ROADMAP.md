# Roadmap — MultiDive AI

Status: **Phase 0 complete; Phase 1 complete (implementation + deterministic fixtures/latency
instrumentation); Phase 2 complete (implementation; real hooks and desktop injection still
need manual Windows validation); Phase 3 (voice) not started; Phase 4 complete; Phase 5
partial (NSIS/MSI bundle and dependency policy checks done; signing, review/approval, budgets and Windows beta
pending)** - real Windows capture and a persistent change-gated loop are
validated on a 1920×1080 desktop (WGC + D3D11 with GDI fallback, 1280×720 JPEG; release
steady-state capture 3 ms + encode 6 ms, heartbeat emitting correctly). The DeepSeek
dry-run planner streams over real HTTP/SSE (`mda-provider` + `mda-session`) into the Tauri
UI with opt-in screenshots and safety classification. Plan generation never executes
anything; separately, **Guide** highlights a planned step on the native click-through
overlay without executing anything, and approved steps of the last plan can be executed
in **Background** (UI Automation patterns, no mouse/keyboard injection) or **Drive**
(SendInput on the foreground target) with per-step approval and backend-enforced
confirmation. First-run onboarding, observe-only low-level hooks, the local MCP server
(`mda-mcp`) and OCM automation/preset helpers are implemented. The main window visual
redesign (collapsible sidebar) and the floating minimized HUD are implemented; automated
tests remain pure and real desktop/UIA/SendInput/hook behavior and real HUD visibility/
click-through/transparency/Drive interaction require manual validation.

## Phase 0 — Foundation
- [x] Workspace Rust + Tauri 2 + Vite/TypeScript scaffold
- [x] Bilingual docs (README/ARCHITECTURE) + clean-room record + NOTICE
- [x] `mda-core`: actions, normalized coordinates, model response parser
- [x] `mda-safety`: Windows-focused risk rules and fail-closed gate
- [x] `mda-provider`: DeepSeek config/payload, multimodal validation, incremental SSE parser
- [x] `mda-ocm`: strict allow-list bridge design for opencode-master CLI
- [x] `mda-platform`: OS abstraction traits (Windows-first, portable seams)
- [x] Elegant Tauri UI shell (dashboard, composer, model/safety/OCM cards)

## Phase 1 — Windows perception & dry-run
- [x] `mda-win`: Windows Graphics Capture + D3D11 staging + pure-Rust JPEG (`jpeg-encoder`); automatic GDI `BitBlt` fallback
- [x] `mda-win`: change gate (sampled-luma diff + heartbeat), latest-frame-wins `FrameRing` and BGRA→RGB downscale (pure logic + tests)
- [x] UI "Capturar tela agora" preview with backend/resolution/latency chips and in-memory base64 frame
- [x] Persistent WGC/D3D11 session + change-gated loop (~4 fps, latest-frame-wins draining, heartbeat) with GDI fallback; `stream_probe` validated in debug and release
- [x] Tauri perception controller (`start_perception`/`stop_perception`/status/latest frame, `perception://frame` + `perception://ended` events) and UI "Iniciar percepção" live preview with per-frame telemetry
- [x] UI Automation bounded snapshots (`mda-win/src/uia.rs`: BFS depth 1–6 / up to 200 nodes, password fields expose no name/id, `ValuePattern.CurrentValue` never read, cached in memory per target/plan with invalidation on target change) and UI "Inspecionar alvo (UIA)" card
- [x] Native overlay controller: transparent always-on-top overlay window positioned on the target's monitor, click-through (`set_ignore_cursor_events`), `overlay://annotations`/`overlay://clear` events, `show_guide_step`/`hide_overlay`/`get_overlay_payload`, rings/click ripples/text notes rendered by `src/overlay.ts` (bounded, in-memory, no capture)
- [x] Dry-run loop with DeepSeek `deepseek-flash` streaming over SSE (real HTTP/SSE transport)
- [x] `mda-provider` streaming clients: blocking `DeepSeekClient` (`ureq` 2 + rustls) and cancellable async `DeepSeekAsyncClient` (`reqwest` 0.12 rustls + tokio, abort flags polled at least every 25 ms, stalled-mock cancel tests <450 ms); shared HTTPS remote / loopback-only HTTP policy, no redirects, wall-clock deadline (60 s in Tauri), 2 MiB response and 1 MiB SSE buffer caps, sanitized/truncated errors, local TCP mock tests
- [x] `mda-session`: strict planner prompt + `build_dry_run_messages`, `PlannerTransport` (with `flush_trailing` so interrupted streams never synthesize trailing actions), `run_dry_run`/`run_dry_run_messages` (incremental `ActionStreamParser` + `SafetyGate` classification, 24 steps / 48k stream chars / 4000 goal chars bounds, never injects input)
- [x] Tauri plan commands (`run_dry_run_plan`/`cancel_dry_run`, single-flight registration kept alive by the session worker, session worker ↔ async network task over `mpsc`, `plan://step` events correlated by `planId`/`clientToken`, early cancel without upload, `PlanOutcome`) and UI "Plano DeepSeek" card with token-filtered/deduplicated streaming steps, safety verdicts, cancel and opt-in screenshot (off by default: fresh capture with the main window and floating HUD hidden, no frame cache, memory-only)
- [x] Plan approval + approved execution path: completed plan stored in memory, per-step "Executar" button, Preview/Guide/Background/Drive modes, backend-enforced two-step confirmation, target-bound execution (see Phase 2)
- [x] Human-in-the-loop replanning cycle: **Continuar ciclo** sends the same goal + fresh opt-in frame + up to 24 executed steps to DeepSeek for the next plan without repeating actions; persisted **Replanejar ao executar (contínuo)** toggle generates the next plan automatically after each explicitly approved execution; every step still requires approval (autonomous no-click loop remains intentionally unimplemented)
- [x] Multi-monitor plan contract: target-monitor selection (center → overlap → primary), target-monitor screenshot, stored `PlanMonitor` geometry validated by Guide/preview/execution (new plan required if monitor moves/resizes)
- [x] Persisted settings (`%APPDATA%\MultiDiveAI\settings.json`): excluded processes and auto-replan preference (private mode intentionally not persisted)
- [x] Windows fixture integration tests + continuous latency instrumentation: synthetic-BGRA deterministic fixtures (`crates/mda-win/tests/pipeline_fixture.rs`: change gate, JPEG bounds/determinism, frame ring, latency stats/eviction) and bounded `LatencyWindow`/`LatencySummary` (`recent_capture_ms`, `recent_encode_ms`, `recent_tick_ms`, `recent_emit_interval_ms`) in `StreamStats` — real Windows desktop capture/UIA/SendInput validation is still manual and tracked separately

## Phase 2 — Live control & safety
- [x] `mda-win/src/input.rs` foreground executor: `ExternalTarget` observation (own process/invisible/empty title/shell classes rejected), target activation re-validated by exact HWND/foreground, SendInput Click/DoubleClick/RightClick/Move/Type (Unicode)/Key/Hotkey (modifiers + held-key cleanup)/Scroll/Wait, `WindowFromPoint` guard, double-Esc poll (600 ms) and foreground takeover abort; pure validation/mapping tests only (no real SendInput in automated tests)
- [x] Drive approval UI: Preview/Drive sync, per-step "Executar", backend-issued single-use nonce for sensitive/destructive (5 s TTL, two clicks), fresh `SafetyGate` re-evaluation, target snapshot bound to handle+PID, executed steps cannot rerun, new plan invalidates old plan; `set_preview_mode` refused during execution
- [x] System tray (Mostrar / Parar plano-percepção / Sair; close-to-tray) and global stop hotkey `Ctrl+Alt+Q` via `RegisterHotKey` (`mda-win/src/hotkey.rs`) cancelling the dry-run, stopping perception and clearing the overlay
- [x] Keyboard/mouse low-level hooks (observe-only `WH_KEYBOARD_LL`/`WH_MOUSE_LL` on a dedicated message-loop thread, never suppress input, injected events including lower-integrity flags ignored, double-Esc 600 ms ignores keyboard auto-repeat/key-up required and is dispatched to a bounded worker, registration/teardown serialized by mutex, global takeover flag checked in Drive/Background; registration failure non-fatal and surfaced in `AppInfo`/onboarding). Real hook behavior still needs manual Windows desktop validation.
- [x] DeepSeek API key in Windows Credential Manager (`mda-win/src/secret.rs`, `save_deepseek_api_key`/`clear_deepseek_api_key`/`get_secret_status`, env fallback, validation/redaction, UI card)
- [x] Background UIA patterns (`mda-win/src/uia.rs` + Tauri `execution_mode`): Click via Invoke/Toggle/SelectionItem/ExpandCollapse, RightClick via ExpandCollapse, Scroll via ScrollPattern, Wait interruptible; target handle + PID + bounds revalidated before pattern calls, password/disabled/offscreen/cross-process elements rejected, unsupported actions (DoubleClick/Type/Key/Hotkey/Move/Done/Ask) rejected before COM; no SendInput/SetCursorPos/SetForegroundWindow
- [x] Guide mode (Preview/Guide/Background/Drive): highlights the selected plan step on the native overlay with a ring/label or text note, never executes or injects input; blocked steps stay disabled; overlay hides on mode change/new plan
- [x] Target preview before execution (`preview_plan_step` shows the approved step on the click-through overlay from any mode, bound to planId/clientToken/target, without executing)
- [x] App exclusion by process name + private-window mode (blocks plan/capture/perception/UIA/overlay/execution, stops perception, clears target/caches/plan; excluded apps never become targets)
- [x] Guided first-run onboarding checklist + runtime status (execution mode, DeepSeek key presence/source, global hotkey, hooks status, privacy/exclusions link; completion persisted as `onboardingCompleted` in settings, session-only dismiss; Windows needs no OS capture/accessibility prompt in this build)
- [x] Main window UI redesign: dark premium palette, 220px sidebar with active nav, responsive two-column content grid (1280×720–1920×1080/DPI), standardized cards/controls, restyled onboarding and updated overlay palette; all 110 original IDs/handlers/IPC preserved plus `prompt-count` (0/2000) and `plan-empty-cta`; compact roadmap feature detail hidden but kept in the DOM
- [x] Collapsible sidebar (`#sidebar-collapse-btn`, 68px icon-only `.shell.sidebar-collapsed`, `aria-expanded`/`aria-label`, UI-only `localStorage["multidive.sidebarCollapsed"]`, hidden ≤900px)
- [x] Floating minimized HUD: new `hud` Tauri window (`hud.html`/`src/hud.ts`/`src/hud.css`, Vite multi-entry; 480×88 transparent, non-focusable, always-on-top, skipTaskbar, hidden on idle, top-right of primary monitor with 24px margin), derived `HudState`/`hud://state` with no second engine or polling, label-checked `get_hud_state`/`hud_stop`/`hud_show_main`, redacted/truncated text without nonces/clientTokens/secrets, executable-only progress, disabled Pause, click-through during `executing`, hidden in private mode and during opt-in plan capture (`WindowRevealGuard` + leaf `hud_window_sync` mutex), `hud` in `default` capability with `core:default` only; pure HUD tests added; real HUD visibility/click-through/transparency/Drive interaction still requires manual Windows validation (non-focusable = mouse-only controls; terminal states stay until next plan/stop/private mode)

## Phase 3 — Voice & realtime
- [ ] WASAPI capture + VAD + partial transcripts
- [ ] STT: Windows speech / local optional model + DeepSeek ASR fallback
- [ ] TTS: local/Windows optional + barge-in/ducking
- [ ] Start acting on partial transcript; interrupt with voice/user input

## Phase 4 — opencode-master integration
- [x] `mda-ocm` allow-list, shell-free execution, redacted output, `secrets reveal` denial
- [x] Confirmation flow for mutating OCM commands (`secrets exec`, `rules add`, `skills enable`, …)
- [x] OpenCode/OCM window automation profile (`orchestrate`/`plan` -> `/orchestrate`, `/plan` typed plus Enter into the last external foreground target in Drive only, fresh `SafetyGate` on both actions, backend two-step 5 s nonce bound to command/profile/target, takeover check between type and Enter; shell-free project launcher via `MDA_OPENCODE_BIN` or `opencode` with validated absolute local directory, main-window only, refused in private mode)
- [x] Local MCP server (`mda-mcp`: `initialize`, `ping`, `tools/list`, `tools/call`, notifications; tools `observe`, `screenshot`, `act`, `run_goal`, `status`, `stop`; loopback HTTP with session bearer token, constant-time auth, body/header caps, 5 s connection read/I/O deadline with 2 s socket read/write timeouts and backend calls bounded by their own limits (e.g. 60 s provider timeout in `run_goal`), no-store/nosniff headers; `run_goal` is dry-run only and `act` refuses MCP-created plans and never self-confirms; stdio core library not exposed as a Tauri command)
- [x] OCM preset to connect to MultiDive MCP (main-window-only `get_ocm_mcp_preset` returns config JSON for server `multidive` with `Authorization: Bearer <token>` plus structurally redacted version; UI shows the full token only after an explicit click with a warning; strict loopback URL/token validation)

## Phase 5 — Packaging & hardening
- [x] Tauri Windows bundle NSIS/MSI + generated app icons (release build on 2026-12-16: `multidive.exe` + NSIS 3.59 MiB / MSI 5.24 MiB; release smoke opened main window with HUD/overlay hidden at idle)
- [ ] Authenticode signing + signed updater
- [x] `cargo deny`/`cargo audit` verified locally on 2026-12-16 (cargo-deny 0.22.3: advisories, bans, licenses and sources ok; cargo-audit 0.23.0: 0 vulnerabilities across 426 crate dependencies) and wired into `.github/workflows/ci.yml`
- [ ] Threat model and secret-handling review (`deny.toml` and `docs/THREAT-MODEL.md` added; final review/approval pending)
- [ ] Budgets: installer size, idle memory, first-action latency, capture CPU
- [ ] Beta on Windows 11 + Windows 10

## Later — macOS & Linux port
- [ ] macOS: ScreenCaptureKit, CGEvent/AX, CoreAudio, Keychain, permissions/notarization
- [ ] Linux: PipeWire portal (Wayland) / X11 capture, XTest/AT-SPI, PulseAudio, libsecret, AppImage/deb
- [ ] Shared Tauri frontend and core crates reused unchanged behind `mda-platform` traits
