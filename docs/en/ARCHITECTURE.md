# Architecture — MultiDive AI

## Overview

MultiDive AI is a **lightweight** desktop agent written in **Rust**, with a
**Tauri 2 + WebView2** shell and a **Windows-first** target. It follows the public
interaction principles of OpenAI Skydive — continuous screen awareness, voice/text
control, fast action execution, visible feedback, and instant user takeover — while
working with cloud models such as **DeepSeek** and optional local models.

The project is a clean-room implementation. Reference projects were studied only for
architectural, safety, and UX ideas.

## Principles

1. **Windows first, portable by design.** OS calls live behind traits in `mda-platform`;
   the core does not depend on Windows APIs.
2. **Lightweight by default.** No Electron or bundled Python. Vite/TypeScript on WebView2,
   Rust core, optional heavy local features behind Cargo features.
3. **Fail-closed safety.** Preview/Dry-run default, confirmation for sensitive/destructive
   actions, double-Esc stop, and user input always interrupts the agent.
4. **Real-time streaming.** Change-gated capture, partial transcripts, and commands executed
   while the model is still writing.
5. **Privacy.** Frames and audio stay in memory by default; no upload without explicit
   consent; keys are never stored in plaintext in the repository.

## Layers

```text
┌──────────────────────────────────────────────────────────────┐
│  src/ (Vite + TypeScript)                                    │
│  Main window + transparent overlay + settings                │
├──────────────────────────────────────────────────────────────┤
│  src-tauri/ (Tauri 2 + WebView2)                             │
│  IPC commands, tray, hotkeys, windows, session state         │
├──────────────────────────────────────────────────────────────┤
│  crates/mda-core                                             │
│  Actions, model responses, normalized 0..1000 coords, parser │
├───────────────────┬──────────────┬──────────────┬────────────┤
│ mda-safety        │ mda-provider │ mda-ocm      │ mda-platform│
│ risk/rules        │ DeepSeek SSE │ OCM CLI bridge│ OS traits  │
├───────────────────┴──────────────┴──────────────┴────────────┤
│ mda-session · planner prompt + streaming dry-run loop        │
└──────────────────────────────────────────────────────────────┘
```

### `mda-core`
- Shared types: `Action`, `ActionKind`, `ModelResponse`, `Point`.
- Resolution/DPI-independent 0..1000 normalized coordinates.
- Action parser for JSON/fenced blocks and bounds validation.

### `mda-safety`
- Local deny rules (destructive commands, credentials, Windows patterns such as
  `del /s /q`, `format`, `powershell -enc`, `rm -rf`).
- Severity `Ok | Sensitive | Destructive | Blocked` and confirmable actions.
- `SafetyGate`: batch → (allowed, held), fail-closed confirmation without an approver.
- Optional risk decider with timeout and local heuristic fallback.

### `mda-provider`
- OpenAI-compatible client with incremental SSE streaming.
- **DeepSeek**:
  - base `https://api.deepseek.com`;
  - `deepseek-flash` (V4.1-Flash-1214) is the vision/planner model;
  - `deepseek-v4-pro` is rejected for screen planning (text-only);
  - `thinking: { "type": "disabled" }` for predictable latency;
  - multimodal payload with `image_url` JPEG/PNG data URI.
- **Real HTTP/SSE clients** (`client.rs` and `client_async.rs`):
  - `DeepSeekClient` (blocking, `ureq` 2 + rustls) is kept for synchronous use and its
    tests; `DeepSeekAsyncClient` (`reqwest` 0.12 rustls + tokio) drives the Tauri dry-run
    plan so the stream can be dropped on cancel/stop.
  - Both: `Authorization: Bearer` from `DEEPSEEK_API_KEY`, `StreamAction::{Continue,Stop}`
    and `StreamChunk` callbacks.
  - The async client takes `user_cancel` and `session_stop` (`AtomicBool`) and checks
    both at least every 25 ms while waiting for headers, chunks or an error body,
    dropping the in-flight response (stalled loopback mock tests prove cancel returns
    in <450 ms).
  - URL policy: HTTPS for remote hosts; plain HTTP only on loopback (`127.0.0.1`,
    `localhost`, `[::1]`); redirects disabled.
  - Limits: wall-clock deadline equal to the client timeout (60 s in Tauri; provider
    default 90 s), 2 MiB response bytes and 1 MiB SSE buffer; error body capped at 4 KiB
    and 300 chars; sanitized errors (key, `Bearer` and `sk-...` redacted).
  - Tests use a local TCP mock server.
- Chunk-safe SSE parser; actions are extracted and executed as soon as complete.
- Ollama/LM Studio are OpenAI-compatible; future model catalog filters
  `input_modalities` containing `"image"`.

### `mda-session` — dry-run loop
- Strict system prompt and `build_dry_run_messages(goal, screenshot_jpeg, history)`
  (goal capped at 4000 chars; optional JPEG as data URI).
- `PlannerTransport` abstracts the transport (in Tauri, an `mpsc` channel transport
  receives chunks from the network task; tests use a fake transport). `flush_trailing()`
  lets an interrupted transport return `false`, so pending parser actions are never
  synthesized after a cancel/stop.
- `run_dry_run` (and `run_dry_run_messages`, with prebuilt messages) consumes chunks as
  they stream, ignores reasoning deltas, feeds `ActionStreamParser`, and evaluates every
  action with `SafetyGate`, recording `DryRunStep { sequence, action, risk, verdict }`.
- Bounds: 24 steps and 48k stream chars; stops on `done`/`ask`, limits, callback
  `false`/cancel, or `[DONE]`. It never injects desktop input.

### `mda-ocm` — opencode-master bridge
- Typed wrapper around the `ocm` CLI with an allow-list for read/management commands
  (`doctor`, `list`, `models`, `tools`, `skills`, `rules`, `mcp`, `memory`,
  `sessions`, `instincts`, `worktree`, `agentshield`, `canvas`, `secrets exec`).
- Higher-impact operations require explicit two-step approval (`run_ocm_command`:
  single-use 10 s nonce bound to the exact args; redacted output; `secrets reveal`/`--value`
  always denied).
- App automation profile to open OpenCode/OCM and run `/orchestrate`, `/plan`, etc.
- Bidirectional MCP: MultiDive exposes `observe/act/run/stop` to OCM agents and can
  delegate tasks to OCM via CLI/MCP.

### `mda-platform` — portability
Traits for:
- `ScreenCapture` (WGC + D3D11/WIC on Windows; ScreenCaptureKit on macOS; PipeWire portal or X11 on Linux)
- `InputDriver` (SendInput on Windows; CGEvent on macOS; XTest/portals on Linux)
- `Accessibility` (UIA on Windows; AX on macOS; AT-SPI on Linux)
- `AudioCapture` / `Transcription` (WASAPI/CoreAudio/PulseAudio via `cpal`)
- `Overlay` (transparent Tauri/WebView2 window; future WKWebView/WebKitGTK)
- `SecretStore` (Credential Manager/DPAPI; Keychain; libsecret)
- `InputMonitor` (keyboard/mouse hooks for double-Esc and takeover)

### `mda-win` — capture and approved execution
- Capture: WGC + D3D11 with GDI fallback, in-memory JPEG, change gate and frame ring
  (details in the crate implementation and tests).
- `input.rs`: `ExternalTarget` (handle, PID, title and window rectangle) and
  `external_foreground_target()`, which ignores the app itself, invisible/untitled windows
  and the shell classes (`Progman`, `WorkerW`, `Shell_TrayWnd`). `same_window` requires
  equal handle, PID and bounds (a moved/resized window invalidates the plan).
- `execute_action(action, target, monitor)`: validates action/fields/keys **before** any
  injection; maps normalized 0..1000 coordinates using the monitor origin/size; supports
  Click, DoubleClick, RightClick, Move, Type (UTF-16 Unicode), Key, Hotkey (named keys,
  F1–F24, letters/digits including Shift for uppercase/punctuation, ctrl/shift/alt/win
  modifiers with cleanup), Scroll (wheel; negative = down) and Wait (0–5000 ms in slices).
  `Done`/`Ask`/unknown actions are rejected before activation.
- Execution: restores if minimized, calls `SetForegroundWindow` with retries (up to
  800 ms) and requires `GetForegroundWindow` to match the target HWND exactly; re-verifies
  the foreground HWND between phases, typing chunks and waits; clicks/scroll verify
  `WindowFromPoint(x, y)` (root ancestor equals target) before injecting. Double-Esc
  within 600 ms (polled via `GetAsyncKeyState`), focus takeover or target loss abort and
  release modifiers.
- Tests are pure (point mapping, key/hotkey parsing, invalid target/action rejection
  before injection, foreground observation never returns own process); real SendInput
  injection is not exercised by automated tests.
- `uia.rs` — **UI Automation (Background mode)**:
  - `snapshot_target(target, max_depth, max_nodes)`: bounded BFS (depth 1–6, up to 200
    nodes; Tauri passes 4/80; names/ids truncated at 120/80 chars) over the target's
    ControlView tree; never reads `ValuePattern.CurrentValue`; password fields only expose
    `isPassword = true` with no name/id. Cached in memory per target/plan and invalidated
    when the target or plan changes.
  - `execute_action_background(action, target, monitor)`: never calls `SendInput`,
    `SetCursorPos` or `SetForegroundWindow`. Revalidates handle + PID + bounds before any
    pattern call and rejects DoubleClick/Type/Key/Hotkey/Move/Done/Ask before COM (use
    Drive; DoubleClick has no faithful UIA pattern). Supports Click (Invoke → Toggle →
    SelectionItem → ExpandCollapse), RightClick (ExpandCollapse when collapsed), Scroll
    (vertical ScrollPattern: ~5% per notch, clamped 0-100, with increment fallback) and
    Wait (0-5000 ms in 25 ms slices) interruptible by double-Esc. Blank areas never fall
    back to the root/window element; the point must lie inside the target bounds and
    ancestor fallback only walks upward while each ancestor passes the same checks.
    Password, disabled, offscreen/hidden or cross-process elements are rejected (including
    as scroll candidates). Pure tests cover limits, control-type/pattern mapping,
    smallest-containing-element selection and invalid target/action rejection before COM;
    real Background actions still need manual verification against real apps.
- `secret.rs`: `WindowsSecretStore` implements `mda-platform::SecretStore` over Windows
  Credential Manager (target `MultiDiveAI/DeepSeekApiKey`). `validate_api_key` trims and
  bounds the key (8–512 chars, no whitespace/control); values are never logged or returned
  to the frontend.
- `hotkey.rs`: registers `Ctrl+Alt+Q` via `RegisterHotKey` on a dedicated message-loop
  thread (`GetMessageW`); dropping the handle unregisters it. Registration failure (taken
  shortcut or non-Windows) is returned to the caller and never crashes the app. The Tauri
  app wires this callback, the tray icon (Show / Stop plan-perception / Quit) and
  close-to-tray for the main window; `trigger_global_stop` cancels the active dry-run,
  stops perception, clears the overlay and emits `app://global-stop` (never injects input).

## Session flow

1. User types or speaks; partial STT may start interpretation before speech ends.
2. Continuous capture keeps a change-gated ring buffer (e.g. 4 fps, JPEG q70–82,
   longest side 1280–1440); instant local commands run without a model call.
3. The planner (`deepseek-flash`) receives frames + context + history and streams a
   response with one action per line/tool call.
4. Every action passes `mda-safety` (rules + risk + confirmation when needed); completed
   commands execute immediately and a fresh frame feeds back into the model.
5. Any user input cancels the current batch; double-Esc stops everything.
6. Overlay draws rings/targets/annotations; the bar shows narration, status and Stop.

### Dry-run plan flow (Phase 1, implemented)

1. The user types a goal and clicks **Plano DeepSeek** — nothing is sent automatically.
2. Screenshot is **opt-in** (switch off by default). When enabled, the app hides its own
   main window during a fresh capture (an RAII guard restores show+focus on success,
   error, cancel or drop) and uses that JPEG in memory only. There is no frame cache:
   perception keeps only the latest event for the UI (cleared on stop), and an old frame
   is never reused.
3. Prompt + history + goal (+ JPEG) go to `POST /chat/completions` as an SSE stream
   through `DeepSeekAsyncClient` (`thinking` disabled, 60 s deadline, 2 MiB/1 MiB caps,
   sanitized errors). The key comes from `DEEPSEEK_API_KEY` (precedence) or, when absent,
   from Windows Credential Manager via `resolve_deepseek_config`. Cancellation is checked
   before capture, during/after capture, and before sending; cancelling before send
   returns a cancelled `PlanOutcome` with no upload.
4. The network task runs on the async runtime and sends chunks over an `mpsc` channel to
   the session worker (`run_dry_run_messages` on a blocking thread). `ActionStreamParser`
   processes the stream incrementally and each action is classified by `SafetyGate` in
   dry-run mode (`preview_only=false` only keeps classification informative; nothing
   executes).
5. Each step is emitted as a `plan://step` event to the UI list, tagged with `planId`
   and `clientToken` (a per-run token generated by the frontend, which filters events by
   token and deduplicates by sequence); the command resolves to `PlanOutcome` (steps,
   narrative truncated at 4000 chars, finish reason, truncated and cancelled flags). A
   terminal `Done`/`Ask` or callback stop sets `session_stop`, dropping the network
   response in ~25 ms; `run_dry_run_plan` is single-flight (the guard is only released
   when the session worker finishes) and `cancel_dry_run` stops the active plan.
6. No input is injected into the desktop during planning and frames are never logged or
   persisted (there is no frame cache).
7. **Replanning cycle:** `run_dry_run_plan(..., continueCycle=true)` requires the same goal
   as the stored plan, a fresh opt-in screenshot and at least one already-executed step;
   the history (up to 24 executed steps, summarized/truncated) is inserted before the
   current request so the model continues without repeating actions. The previous plan is
   still validated and replaced; every new step still requires explicit approval.

### Approved execution flow (Phase 2, partial)

1. A completed, non-cancelled plan is stored in memory only (`StoredPlan`: id, token,
   goal, steps, approved target, `PlanMonitor`). `PlanMonitor` is chosen from the target
   center (largest overlap/primary fallback), the opt-in screenshot captures that monitor,
   and coordinates/overlay/execution require exact id + geometry (otherwise a new plan is
   required). A new plan clears the previous one; plan generation and execution are
   serialized by `ExecutionState.phase` (idle/planning/executing, RAII guard). Excluded
   apps and the auto-replan toggle are persisted to `%APPDATA%\MultiDiveAI\settings.json`
   (private mode is intentionally not persisted). In continuous mode, after an approved
   step is executed the frontend schedules `run_dry_run_plan(continueCycle=true)` with the
   same goal and a fresh frame.
2. `execute_plan_step(planId, sequence, clientToken, confirmRisk, confirmationToken)` only
   accepts **Background** or **Drive** mode (never Preview/Guide), a non-empty token and the
   idle phase. It validates plan id/token, an existing, non-executed,
   non-`Blocked`/`Done`/`Ask` step, re-evaluates the action with the current `SafetyGate`,
   and requires the saved target (handle + PID + bounds) to still be the current external
   target; otherwise a new plan is required. Only the primary monitor is used.
   `set_execution_mode` switches Preview/Guide/Background/Drive under the phase lock and is
   refused during execution; `set_preview_mode` remains the Preview/Drive alias; Preview and
   Guide keep `SafetyGate.preview_only=true`.
3. Blocked never runs. `Allow` runs on the explicit **Executar** click.
   Sensitive/destructive returns `needs_confirmation` with a 128-bit OS-random single-use
   nonce issued by the backend (5 s TTL, one per plan, bound to sequence+nonce; a failed
   attempt invalidates the nonce); the second click sends `confirmRisk=true` plus the valid
   nonce and consumes it. `confirmRisk=true` alone is rejected — the two-step confirmation
   is enforced by the backend, not only the UI.
4. Execution runs on a blocking thread: **Drive** calls `execute_action` (SendInput);
   **Background** calls `execute_action_background` (UIA patterns, no mouse movement or
   keyboard injection; keyboard/movement steps are disabled in the UI and rejected by the
   backend). An executed step cannot run again and the result returns `ExecuteOutcome`
   (`executed`|`needs_confirmation`, message, duration, target title, input events, token).
   Executor errors become UI messages.
5. In Drive, double-Esc (600 ms) or focus takeover aborts and releases modifiers; in
   Background, double-Esc interrupts clicks/scroll/wait and the target is revalidated by
   handle/PID/bounds. A step executed while the plan changed returns an error asking for a
   new plan. The UI execution bar shows mode-specific hints and the sidebar pill shows
   Preview/Guide/Background/Drive active. The "Árvore acessível do alvo" card calls
   `get_uia_snapshot(refresh?)` on demand (snapshot cached in memory and invalidated when
   the target/plan changes; no values or frames are logged).
6. In **Guide**, `show_guide_step(planId, sequence, clientToken)` validates mode, phase and
   token, converts the step into a normalized annotation (ring/ripple at the approved point
   or a text note at the target center), requires the current target to still be the same
   window approved in the plan (handle + PID + bounds; otherwise asks for a new plan),
   positions the overlay on the primary monitor (same normalized space as the planner /
   screenshot), and shows the click-through, non-focusable `overlay` window
   (`set_ignore_cursor_events`), emitting `overlay://annotations`. `src/overlay.ts` draws the ring, ripple or note without
   capturing the screen; nothing is injected or executed. `hide_overlay`, mode change (which
   also clears pending confirmations), new plan, target change/closure or stop clear the
   overlay.

## Security and privacy

- Mutating OCM commands require human two-step confirmation in the main UI (single-use
  10 s nonce bound to args; `run_ocm_command` only accepts calls from the `main` window;
  confirmation is a UX/consent barrier, not an OS sandbox against malicious local code),
  output is always redacted, `secrets reveal`/`--value` stay denied.
- The model can never approve itself; confirmation comes from the user/UI.
- Password fields and destructive shell text are blocked; `Preview` and `Guide` execute
  nothing; `Background` uses UIA patterns only with no input injection (rejecting
  DoubleClick and offscreen/hidden elements); `Guide` only draws annotations on a
  click-through overlay; `Drive` requires explicit consent for SendInput on the foreground
  target.
- Approved execution is fail-closed: backend-enforced two-step confirmation (single-use
  nonce, 5 s) for sensitive/destructive, fresh `SafetyGate` re-evaluation, binding to the
  target (handle + PID + bounds), `WindowFromPoint` for clicks/scroll in Drive, modifier
  cleanup, and interruption by double-Esc within 600 ms or focus takeover. Background
  revalidates handle/PID/bounds, rejects password/disabled/cross-process elements and does
  not activate the window. UIA snapshots never read values or password names/ids. Blocked
  never runs; the app itself and the shell are never targets.
- Keys only in env or OS store; CLI output redacted; audit logs contain no secrets.
  The Model & Provider card saves/removes the DeepSeek key in Windows Credential Manager
  (`save_deepseek_api_key`/`clear_deepseek_api_key`/`get_secret_status`), never returns
  the value to the UI and keeps `DEEPSEEK_API_KEY` with precedence when set.
- Global controls: `Ctrl+Alt+Q` and the tray only cancel the plan, stop perception and
  clear the overlay; neither injects desktop input.
- Privacy: private mode (`set_private_mode`) blocks planning, capture, perception, UIA
  snapshots, overlay and execution, cancels the active dry-run, stops capture, clears
  target/caches and drops the last plan. Excluded apps (`set_excluded_apps`) are
  normalized to lowercase executable names (no path, max 64 items/80 chars, deduped by
  stem) and the tracker suppresses the target when the foreground process matches (clearing
  caches/overlay); `ExternalTarget` now exposes `process_name`.
- Preview: `preview_plan_step` uses the same click-through overlay and plan/token/target
  binding as Guide, from any mode; it never executes or injects input and respects private
  mode/blocked/executed steps.
- Screen/audio not recorded by default; optional transcript/summary retention for local
  diagnostics only. The dry-run plan uses an opt-in screenshot (off by default, fresh
  capture with the window hidden), has no frame cache, and sanitizes/truncates provider
  errors.
- One dry-run plan at a time; `Cancelar` signals the transport to stop (the async client
  drops the stream in ~25 ms without waiting on socket/headers) and the active
  registration is released when the session worker finishes, even on error. Cancelling
  before send uploads neither frame nor text.
- Workspace config (`multidive.toml`) cannot change provider, endpoints, safety, or secret
  store — same trust model as Freefall.

## Packaging

- Windows: Tauri bundler producing NSIS (per-user) and MSI/WiX; Authenticode signing;
  optional signed updater; light installer with no extra runtime beyond system WebView2.
- macOS (future): `.app`/`.dmg`, Screen Recording/Accessibility entitlements, notarization,
  WKWebView.
- Linux (future): AppImage/deb, WebKitGTK, X11 first and Wayland via portal.

## Testing

- Rust unit tests: parser, safety rules, DeepSeek payload, incremental SSE, OCM allow-list.
- DeepSeek HTTP/SSE clients (blocking and async) against a local TCP mock server (byte
  limits, deadline, redirects, error sanitization, cancel on a stalled server <450 ms)
  and dry-run loop with a fake transport; `mda-safety` tests `set_preview_only` preserving
  custom sensitive terms.
- Pure `mda-win::input` tests: point mapping, key/hotkey parsing, target binding to
  handle/PID/bounds, invalid action/target rejection before injection, foreground
  observation never own process (no real SendInput).
- Pure `mda-win::uia` tests: snapshot limits, control-type/pattern catalog, smallest
  containing element selection, scroll direction/clamping, unsupported action rejection
  and target validation before COM (no real pattern invocation). The
  `cargo run -p mda-win --example uia_probe` example only reads a real snapshot; live UIA
  actions still need manual verification against real apps.
- Tauri: approval/execution tests (two-step nonce, target, phases, changed plan),
  Preview/Guide/Background/Drive modes, Guide monitor/annotation mapping, cycle history
  (`continueCycle` requires same goal, fresh frame and an executed step; capped at 24),
  OCM approval, and `set_preview_mode`.
- `mda-win::secret`/`hotkey`: key validation (length/characters), DeepSeek-only target,
  global hotkey label; tests never write real credentials or register real OS hotkeys.
  `mda-provider` tests the stored-key fallback vs `DEEPSEEK_API_KEY`.
- Privacy: process-exclusion normalization/dedup (no path, limits), matching with/without
  `.exe` and rejection of excluded targets; `ExternalTarget` exposes `process_name` (pure
  test).
- Integration: fake provider + fake desktop; Windows window fixture for capture/UIA/SendInput.
- Windows CI: type-check + platform tests on a real desktop when enabled.
- Frontend: `tsc --noEmit` + Vite build; manual visual smoke.
- Security: `cargo audit`/`cargo deny`, dedicated risk-rule and privilege review.

## Known risks

- Windows capture/overlay/input vary across GPU/Chromium apps, DPI and elevated privileges;
  WGC + fallback + real-window tests are mandatory. Foreground injection depends on focus/Z
  order: the target is revalidated every phase and the user always wins via double-Esc or
  focus takeover; automated tests do not exercise real SendInput.
- Cloud latency (DeepSeek) is variable; mitigate with change-gated capture, downscale,
  instant local commands, incremental streaming, and a local fast decider. The dry-run
  plan enforces a 60 s deadline and byte limits; long streams are truncated.
- Background automation depends on the UIA patterns each app exposes (not every control
  offers Invoke/Toggle/Scroll); when a pattern is missing, fall back to Drive or generate a
  new plan. Real UIA actions are not covered by automated tests.
- Porting macOS/Linux is not just recompiling: capture, permissions, accessibility and input
  injection need native per-OS backends (see `docs/ROADMAP.md`).

Portuguese version: [`docs/ARCHITECTURE.md`](../ARCHITECTURE.md).
