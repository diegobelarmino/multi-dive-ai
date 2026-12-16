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
│  Main window + floating HUD + transparent overlay            │
├──────────────────────────────────────────────────────────────┤
│  src-tauri/ (Tauri 2 + WebView2)                             │
│  IPC commands, tray, hotkeys, windows, session state         │
├──────────────────────────────────────────────────────────────┤
│  crates/mda-core                                             │
│  Actions, model responses, normalized 0..1000 coords, parser │
├───────────────────┬──────────────┬──────────────┬────────────┤
│ mda-safety        │ mda-provider │ mda-ocm      │ mda-platform│
│ risk/rules        │ DeepSeek SSE │ OCM CLI/preset│ OS traits  │
├───────────────────┴──────────────┴──────────────┴────────────┤
│ mda-session · planner prompt + streaming dry-run loop        │
├──────────────────────────────────────────────────────────────┤
│ mda-mcp · local MCP server (JSON-RPC, loopback HTTP/stdio)   │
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
- **Voice STT** (`stt.rs`): `SttConfig`/`SttProvider` with OpenAI (default:
  `https://api.openai.com/v1/audio/transcriptions`, model `whisper-1`,
  `Authorization: Bearer`) and ElevenLabs (`https://api.elevenlabs.io/v1/speech-to-text`,
  model `scribe_v1`, `xi-api-key`). Provider via `MDA_STT_PROVIDER`, optional overrides
  `STT_API_URL`/`STT_MODEL`; key precedence `STT_API_KEY` →
  `OPENAI_API_KEY`/`ELEVENLABS_API_KEY` → Windows vault (`MultiDiveAI/SttApiKey`). Key
  validated (8–512 chars, no whitespace/control), never logged/echoed (`Debug` redacts);
  URL policy HTTPS remote/loopback-only HTTP, rejects userinfo/query/fragment, redirects
  disabled, 10 s connect / 30 s total timeout, 4 MiB request / 512 KiB response / 4 KiB
  error body caps, sanitized errors (including GitHub tokens); multipart and parser are
  pure, empty transcript rejected and capped at 4000 chars; multipart/WAV buffers zeroized.
  Tests use local TCP mock servers (no real API calls).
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

### `mda-mcp` — local MCP server
- Transport/UI-agnostic JSON-RPC 2.0 core: `initialize` (protocol `2025-06-18`, name
  `multidive-ai`), `ping`, `tools/list`, `tools/call` and notifications; the Tauri app
  implements `AgentBackend`.
- Tools: `observe` (mode, perception, target and plan summary with no secrets/tokens),
  `screenshot` (fresh in-memory capture, respects private mode and excluded apps, never
  logged/cached/persisted), `act` (executes only a step of a plan created/approved in the
  UI through the same `execute_plan_step`; plans generated via MCP `run_goal` are dry-run
  only and `act` refuses them — the UI does not load MCP-origin plans, so executing via MCP
  requires generating the plan from the MultiDive AI UI and holding the UI-issued
  `clientToken`; no confirmation
  fields and never self-confirms — sensitive/destructive returns `needs_confirmation` with
  the token/nonce removed and confirmation happens only in the UI; only clears pending
  when plan/sequence/nonce match; Preview/Guide/Blocked/private mode stay blocked),
  `run_goal` (dry-run planning only, executes nothing, tags origin MCP and returns a
  non-secret `clientToken`), `status` (read-only, no secrets/tokens) and `stop` (triggers
  global stop).
- Loopback HTTP/1.1 transport (`http://127.0.0.1:<ephemeral port>/mcp`) with validated
  bearer token (16+ chars, constant-time compare, never logged/echoed/exposed in status),
  1 MiB body / 8 KiB header caps, a 5 s `CONNECTION_DEADLINE` bounding connection reads
  (headers/body) with 2 s socket read/write timeouts, `Cache-Control: no-store` +
  `X-Content-Type-Options: nosniff`, no permissive CORS and parse-error handling (401
  before routing, consistent 404/405/400).
- `dispatch_request` checks shutdown before dispatching the handler and suppresses the
  response (503) if shutdown is observed during the call; an already-dispatched backend
  call is not bounded by the 5 s deadline — it runs in a detached worker with its own
  limits (e.g. `run_goal` uses the provider's 60 s timeout; execution is bounded by action
  limits) and may outlive `stop_mcp_server` up to that limit.
- Connections are served on bounded concurrent worker threads (max 8 active; beyond that
  the accept loop returns a static 503 JSON response with the hardening headers); the
  accept loop is non-blocking with 10 ms shutdown polling, worker panics are isolated with
  `catch_unwind` (closing only that connection) and socket configuration errors close that
  connection; `LoopbackHttpServer::drop` signals shutdown and joins only the accept thread,
  detaching in-flight workers; `stop_mcp_server` is async and drops the server in
  `spawn_blocking`.
- `serve_stdio` exists as a line-delimited stdio library, but the app's transport is HTTP;
  it is not exposed as a Tauri command.

### `mda-ocm` — opencode-master bridge
- Typed wrapper around the `ocm` CLI with an allow-list for read/management commands
  (`doctor`, `list`, `models`, `tools`, `skills`, `rules`, `mcp`, `memory`,
  `sessions`, `instincts`, `worktree`, `agentshield`, `canvas`, `secrets exec`).
- Higher-impact operations require explicit two-step approval (`run_ocm_command`:
  single-use 10 s nonce bound to the exact args; redacted output; `secrets reveal`/
  `--reveal`/`--value*` always denied).
- `classify_args` is fail-closed: unknown commands are `Denied`; mixed commands (`rules`,
  `skills`, `mcp`, `worktree`) are `Allow` only when bare or with a safe read subcommand
  (`SAFE_READ_SUBCOMMANDS`) and every trailing token in `SAFE_READ_FLAGS`; anything else
  (other positional/unknown flag) becomes `RequiresApproval`. `READ_ONLY_COMMANDS` are
  `Allow` only when bare or with only `SAFE_READ_FLAGS`; any other argument requires
  approval.
- Pure automation helpers: `OcmAutomationProfile` enum (`orchestrate`/`plan`) and
  `build_ocm_slash_command` (rejects control/bidi/format characters, goal capped at 1000
  chars); `validate_project_dir_raw`/`resolve_project_dir` (absolute local-drive path,
  rejects UNC/device/control/overlong; strips the Windows verbatim prefix
  `\\?\C:\...` -> `C:\...`, rejects `\\?\UNC\...`/`\\?\Volume{...}` and re-validates that
  the canonical path is a local absolute non-UNC path); `validate_mcp_loopback_url` (http scheme, lowercase
  `127.0.0.1`/`localhost`/`[::1]` host, port 1..65535, exact `/mcp` path, no
  userinfo/query/fragment); `validate_mcp_token` (16..=512, no whitespace/control/quotes);
  `build_ocm_mcp_preset` for server `multidive` with `Authorization: Bearer <token>` and a
  redacted `Debug` that never prints the token, plus `redact_ocm_mcp_config_json`. Task
  validation also rejects Unicode `U+2028`/`U+2029` separators and invisible/bidi `Cf`
  format ranges (listed in `is_unsafe_task_char`, including `U+13440..=U+13455`).
- The UI/backend use these helpers for the window profile (typing `/orchestrate`/`/plan` +
  Enter in Drive mode, with two-step confirmation) and for the OCM preset of the local MCP
  server.

### `mda-platform` — portability
Traits for:
- `ScreenCapture` (WGC + D3D11/WIC on Windows; ScreenCaptureKit on macOS; PipeWire portal or X11 on Linux)
- `InputDriver` (SendInput on Windows; CGEvent on macOS; XTest/portals on Linux)
- `Accessibility` (UIA on Windows; AX on macOS; AT-SPI on Linux)
- `AudioCapture` / `Transcription` (WASAPI implemented by `WasapiCapture` in `mda-win`; CoreAudio/PulseAudio and local transcription in the future)
- `Overlay` (transparent Tauri/WebView2 window; future WKWebView/WebKitGTK)
- `SecretStore` (Credential Manager/DPAPI; Keychain; libsecret)
- `InputMonitor` (keyboard/mouse hooks for double-Esc and takeover)

### `mda-win` — capture and approved execution
- Capture: WGC + D3D11 with GDI fallback, in-memory JPEG, change gate and frame ring
  (details in the crate implementation and tests). `LatencyWindow`/`LatencySummary`
  (bounded window, capacity 64 in the loop) populate
  `StreamStats.recent_capture_ms`, `recent_encode_ms`, `recent_tick_ms` and
  `recent_emit_interval_ms` (with `serde(default)` for compatibility). Deterministic
  fixtures in `crates/mda-win/tests/pipeline_fixture.rs` cover the change gate
  (first/changed/unchanged/heartbeat across resolutions), bounded JPEG encoding/determinism,
  frame ring and latency stats/eviction with synthetic BGRA frames; real capture/WGC/GDI
  remains unautomated and requires a real desktop.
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
  `WindowFromPoint(x, y)` (root ancestor equals target) before injecting. Cursor placement
  uses `SendInput` with `MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`
  (not `SetCursorPos`) so app-generated moves carry the injected flag and are ignored by
  the takeover hook. Takeover is cleared once before `activate_target` (never after
  activation or inside the action loop), so physical input during the activation retry
  window (up to ~800 ms) still aborts; double-Esc within 600 ms (polled via
  `GetAsyncKeyState`), physical keyboard/mouse input (takeover flag), focus takeover or
  target loss abort and release modifiers. `execute_action_sequence` uses the same path
  (clears before activation and checks abort between actions; used by the OCM profile
  type+Enter flow).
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
- `audio.rs`: `WasapiCapture` implements `mda-platform::AudioCapture` with shared-mode
  WASAPI capture on the default capture endpoint (`eCapture`/`eConsole`), COM init/uninit
  (`CoInitializeEx`/`CoUninitialize`, tolerating an already-changed mode), float32/PCM16 and
  `WAVE_FORMAT_EXTENSIBLE` support (`resolve_input_format`), mix-format validation
  (`resolve_mix_format` checks `nBlockAlign`/`nAvgBytesPerSec` and packet byte length is
  checked before slicing), downmix to mono and a `StreamingResampler` that preserves
  fractional phase and filter history across packets (causal 3-tap low-pass
  `0.25, 0.5, 0.25` when downsampling) to 16 kHz mono `i16`; pure helpers `rms_level`
  (0–100) and `encode_wav_pcm16` (44-byte RIFF/WAVE). Off Windows it is an `Unsupported`
  stub. Tests are pure (no real microphone capture).
- `secret.rs`: `WindowsSecretStore` implements `mda-platform::SecretStore` over Windows
  Credential Manager for `MultiDiveAI/DeepSeekApiKey` and `MultiDiveAI/SttApiKey`
  (`SecretKind::SttApiKey`). `validate_api_key`/`validate_stt_api_key` trim and bound the
  key (8–512 chars, no whitespace/control); values are never logged or returned to the
  frontend.
- `hooks.rs`: installs observe-only `WH_KEYBOARD_LL`/`WH_MOUSE_LL` hooks on a dedicated
  message-loop thread; every path calls `CallNextHookEx` and never suppresses input, skips
  `code < 0` and ignores injected events (including `LLKHF_INJECTED`/`LLKHF_LOWER_IL_INJECTED`/
  `LLMHF_INJECTED`/`LLMHF_LOWER_IL_INJECTED`). `DoubleEscapeTracker` is pure (600 ms) and
  ignores keyboard auto-repeat while Escape is held (requires key-up/re-press); registration
  and teardown are serialized by a registration mutex. Each registration has an owner
  id/generation and a per-registration thread liveness flag (cleared when the hook thread
  exits), so a stale guard cannot clear a newer registration or post `WM_QUIT` to a
  dead/reused thread id; explicit hook/hotkey guard teardown runs on
  `tauri::RunEvent::Exit`, and `hooks_ready` is set only if the guard was actually stored
  (poisoned mutex fails closed). Physical input sets the global takeover flag (cleared
  before activation in Drive and after validation in Background; both check takeover in
  their abort paths). The double-Esc callback
  is dispatched to a bounded worker (`try_send` channel), never on the hook thread, with
  `catch_unwind`; registration failure is non-fatal and surfaced in `AppInfo`/onboarding.
  Existing double-Esc polling and `Ctrl+Alt+Q` remain. Automated tests are pure — real
  hooks, double-Esc and takeover still require manual Windows desktop validation.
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
   main window and the floating HUD during a fresh capture (an RAII guard restores
   show+focus and resyncs the HUD without focusing it on success, error, cancel or drop)
   and uses that JPEG in memory only. There is no frame cache:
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
   and `clientToken` (a per-run token generated by the frontend, or a random non-secret
   `plan-<hex>` backend fallback when omitted; the UI filters events by token and
   deduplicates by sequence); the command resolves to `PlanOutcome` (steps,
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
   apps, the auto-replan toggle and `onboardingCompleted` are persisted to
   `%APPDATA%\MultiDiveAI\settings.json` (private mode is intentionally not persisted;
   legacy JSON missing the key defaults to `false`). In continuous mode, after an approved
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
5. In Drive, physical keyboard/mouse input, double-Esc (600 ms) or focus takeover aborts
   and releases modifiers; in Background, physical keyboard/mouse input or double-Esc
   interrupts clicks/scroll/wait and the target is revalidated by handle/PID/bounds. A step executed while the plan changed returns an error asking for a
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

### UI (light-default theme), collapsible sidebar and floating HUD

1. **Main window with light-default theme and compact layout:** light is the default
   (`<html data-theme="light">`; `:root` tokens: background `#f4f7fb`, surface `#ffffff`,
   border `#dce5f0`, text `#0f1b2d`, muted `#5c6e86`), with dark as an override
   `html[data-theme="dark"]` preserving the dark navy premium palette (background
   `#080E1B`, sidebar `#0B1424`, surface `#111C30`, border `#243651`, primary `#0878F9`,
   cyan `#34D9E8`, success `#16C784`, warning `#F5B942`, danger `#F05D67`, text `#F1F5FC`,
   muted `#91A1B8`). `#theme-toggle-btn` toggles light/dark, updates
   `aria-pressed`/`aria-label` and persists only `localStorage["multidive.theme"]`
   (`"dark"` selects dark, anything else = light; UI-only preference). The layout is
   compact and minimalist: 220px sidebar with active navigation, two-column content grid
   responsive from 1280×720 to 1920×1080/DPI, standardized cards/controls, compact spacing,
   hidden verbose prose/notes and a height-aware compact media query
   (`@media (min-width: 1101px) and (max-height: 940px)`); onboarding and overlay follow
   the same theme. Visual QA screenshots (light/dark at 1920×1080, 1366×768 and 1280×720)
   showed no horizontal overflow, collapsed STT details and the voice panel hidden at idle;
   1920×1080 and 1600×900 fit without scroll and 1366×768 has minimal scroll. The **O que
   já está pronto nesta build** (Roteiro) section, sidebar Roteiro link and
   feature-grid/engine-pill UI were removed; `get_app_info` still returns `features` (API
   unchanged) and the `voice` feature status is `"ready"` on Windows (`"partial"`
   off-Windows). IPC commands and original IDs/handlers are preserved except the
   intentionally removed elements; `#prompt-count` (0/2000 counter), `#plan-empty-cta`
   ("Gerar plano agora", same plan flow) and the theme/sidebar/voice IDs are additive
   (`#voice-btn`, `#voice-panel`, `#voice-status-text`, `#voice-level`,
   `#voice-level-fill`, `#voice-timer`, `#voice-stop-btn`, `#voice-transcript`,
   `<details class="stt-config">` with `#stt-provider-label`/`#stt-key-state`/
   `#stt-key-input`/`#stt-save-btn`/`#stt-clear-btn`/`#stt-output`).
   `#sidebar-collapse-btn` toggles `.shell.sidebar-collapsed` (68px icon-only sidebar;
   labels, build-meta and preview pill content hidden), updates `aria-expanded`/`aria-label`,
   and persists only in `localStorage["multidive.sidebarCollapsed"]` (UI preference, not
   security state); the button is hidden at ≤900px where the sidebar becomes horizontal.
2. **`hud` window:** `hud.html` + `src/hud.ts` + `src/hud.css` (Vite multi-entry,
   producing `dist/hud.html`), configured in `src-tauri/tauri.conf.json` as 480×88,
   transparent, `decorations=false`, always-on-top, `skipTaskbar`, `visible=false` and
   `focus=false`. It is hidden while idle and non-focusable (`set_focusable(false)`, never
   `set_focus`); the backend positions it top-right of the primary monitor with a 24px
   margin (`hud_top_right_position`/`sync_hud_window`). The `default` capability includes
   `hud` with `core:default` only; CSP is unchanged.
3. **Derived state, no second engine:** `current_hud_state`/`derive_hud_state` compute the
   camelCase `HudState` (`status`, `title`, `detail`, `goal`, `planId`, `totalSteps`,
   `completedSteps`, `currentStep`, `progressPercent`, `pauseSupported`, `mode`,
   `privateMode`, `updatedAtMs`) from `AppState`/`last_plan`/phase and transient
   overrides; there is no polling and no new capture. `emit_hud_state` emits
   `hud://state` via `emit_to("hud", ...)` (global `emit` fallback) on real transitions
   (`planning`, `executing`, `awaiting_approval`, `completed`, `error`, `stopped`,
   `idle`, private mode, mode changes, global stop, cancel). `get_hud_state` is read-only;
   `hud_stop` and `hud_show_main` accept only `hud`/`main` webviews
   (`ensure_hud_or_main_webview`): the former reuses `trigger_global_stop` (which already
   emits the updated state), the latter shows/focuses the main window
   (`show_main_window`).
4. **HUD security/UX rules:** the HUD never confirms sensitive/destructive actions (every
   step still requires explicit UI approval) and carries no nonces, `clientToken` or
   secrets; text passes through `redact_sensitive` and is truncated (≤140 detail / ≤120
   goal). Progress uses executable steps only (`completed_executable`/`total_executable`,
   excluding `Blocked`/`Done`/`Ask`: `Some(100)` when all are done, `None` when there are
   none) while `totalSteps`/`completedSteps` stay real plan counts. `pauseSupported` is
   always `false` (Pause is disabled, no pause backend); Stop uses global stop and Expand
   shows main. During `executing` the HUD is click-through
   (`set_ignore_cursor_events(true)`) so Drive clicks pass to the target, becoming
   interactive again in `planning`/`awaiting_approval`/`completed`/`error`/`stopped`;
   stop alternatives remain `Ctrl+Alt+Q`, tray and main window. In private mode the HUD is
   hidden (state becomes `idle` with `privateMode=true`, no goal or plan) and overrides
   are discarded; changing mode clears the pending-confirmation override; global stop
   while idle does not pop the HUD. The `hud.ts` frontend uses `textContent` only,
   discards out-of-order states by `updatedAtMs`, and shows the demo preview only outside
   Tauri.
5. **Opt-in capture without HUD:** `WindowRevealGuard::hide` hides `main` and `hud`, sets
   `hud_capture_suppressed`, and serializes suppression/visibility with the leaf
   `hud_window_sync` mutex (never holding locks across emits or window getters that block
   on the main thread); `reveal`/`Drop` restore the main window and resync the HUD without
   focusing it, so the HUD never appears in frames sent to DeepSeek. Known LOW
   limitations: the non-focusable HUD leaves its buttons mouse-only (keyboard users use
   the main window/tray/hotkey); terminal HUD states stay visible until the next
   plan/stop/private mode; not all legacy custom commands are webview-label-gated
   (pre-existing); real visibility, click-through, transparency and Drive interaction
   require manual Windows desktop validation.

### Onboarding, OCM automation and MCP (Phase 2/4)

1. **Onboarding:** `get_onboarding_status` and `set_onboarding_completed` (main window
   only) return execution mode, DeepSeek key presence/source, global shortcut, hook status
   (`hooksReady`/`hooksDetail`) and persist the `completed` flag. The UI
   shows a first-run dialog (`role="dialog"`, `aria-modal`) with a checklist and a link to
   privacy/exclusions; **Concluir configuração** persists completion via the backend,
   **Agora não**/`Escape` only dismiss for the session; reopening the key/mode card
   refreshes the checklist. It is not an OS permission prompt — Windows needs no separate
   capture/accessibility prompt in this build.
2. **OCM profile:** `run_ocm_window_profile` (main window) accepts only
   `orchestrate`/`plan` (plus optional task without control/bidi/format characters), builds
   the slash command and only types in **Drive** mode into the last external foreground
   window. `type` and `Enter` pass through a fresh `SafetyGate`; `Blocked` never runs;
   sensitive/destructive returns `needs_confirmation` with a backend-issued single-use 5 s
   nonce bound to the command, profile and exact target snapshot (invalid/expired attempts
   fail). Pending state is cleared on mode change, private mode or global stop; takeover is
   checked between typing and Enter; the excluded-apps list is checked before
   `evaluate_profile_confirmation` (excluded targets fail closed before any confirmation
   nonce is issued) and re-checked immediately before typing
   (`ensure_ocm_target_not_excluded`).
3. **Project launcher:** `launch_ocm_project` (main window) validates an absolute local
   directory (rejects UNC/device/control), strips the Windows verbatim prefix
   `\\?\C:\...` -> `C:\...`, rejects `\\?\UNC\...`/`\\?\Volume{...}` and re-validates the
   canonical local non-UNC path, refuses private mode and spawns `MDA_OPENCODE_BIN` or
   `opencode` directly, shell-free, with no args and the project directory as
   `current_dir`; the runner is injectable for pure tests (no real process is spawned in
   tests).
4. **MCP server:** `start_mcp_server`/`stop_mcp_server`/`get_mcp_server_status` (main
   window only); start is idempotent, generates a 32-byte random hex token held in session
   memory only, binds an ephemeral port on `127.0.0.1` and stops the server on stop/drop.
   Status exposes `running`/`port`/`url`/`tokenConfigured`, never the token. MCP `act`
   calls the same `execute_plan_step` with no confirmation fields, refuses plans created
   via MCP `run_goal` (`PlanOrigin::Mcp`; the UI does not load MCP-origin plans, so executing
   via MCP requires generating the plan in the MultiDive AI UI and holding its UI-issued
   `clientToken`), removes `confirmationToken` from the response and, on `needs_confirmation`,
   clears the plan's
   pending nonce only when plan/sequence/nonce match; `run_goal` only plans in dry-run and
   returns a non-secret correlation `clientToken` (random fallback fails closed if the RNG
   fails); `screenshot` respects private mode and stays memory-only; `observe`/`status`
   expose no secrets/tokens. Nonce-bearing outcomes (`ExecuteOutcome`, `StepDecision`,
   `OcmCommandOutcome`) redact the token in `Debug`.
5. **OCM preset:** `get_ocm_mcp_preset` (main window) requires a running server and returns
   the remote config JSON for server `multidive` with `Authorization: Bearer <token>` plus a
   structurally redacted version; the UI shows the redacted version by default and the
   full config only after clicking **Revelar preset completo (contém token)** with a secret
   warning; the full JSON is held only in a JS variable and cleared/hidden on error or when
   the server stops; the token is never logged or stored.

### Voice: WASAPI + STT (Phase 3 partial)

1. **Audio capture:** `crates/mda-win/src/audio.rs` (`WasapiCapture`, shared-mode WASAPI
   capture on the default `eCapture`/`eConsole` endpoint, 16 kHz mono PCM16, streaming
   resampler with preserved phase/filter history, `rms_level`, `encode_wav_pcm16`) feeds a
   single-flight `mda-voice-capture` thread bounded to 30 s. The pure `VoiceVad` uses level
   threshold 12, minimum speech 250 ms, trailing silence 1200 ms and no-speech timeout
   15 s; the worker emits `voice://level` (~60 ms) with `{ level, capturedMs }`. Audio stays
   in memory only; samples and WAV are zeroized after use and nothing is persisted. Off
   Windows `WasapiCapture` returns `Unsupported`.
2. **Configuration and STT:** `resolve_voice_stt_config` uses `SttConfig`
   (`mda-provider::stt`) with provider `openai` (default) or `elevenlabs`
   (`MDA_STT_PROVIDER`, overrides `STT_API_URL`/`STT_MODEL`) and key precedence
   `STT_API_KEY` → `OPENAI_API_KEY`/`ELEVENLABS_API_KEY` → Windows Credential Manager
   `MultiDiveAI/SttApiKey`. The key is validated (8–512 chars, no whitespace/control),
   never echoed/logged and redacted in `Debug`; multipart upload follows HTTPS
   remote/loopback-only HTTP, rejects userinfo/query/fragment, redirects disabled, 10 s
   connect / 30 s total timeout, 4 MiB/512 KiB/4 KiB caps, sanitized errors and empty
   transcript rejection/4000-char cap.
3. **Commands and events:** `get_voice_status`, `save_stt_api_key`, `clear_stt_api_key`,
   `start_voice_capture` and `stop_voice_capture` are all `ensure_main_webview` and return
   camelCase `VoiceStatus` (`status/detail/sttConfigured/sttProvider/sttSource/capturing/
   lastTranscript/maxDurationMs/error`); `voice://state`, `voice://level` and
   `voice://transcript` (`{text,isFinal,error}`) are emitted only to `main` via `emit_to`
   (no global broadcast). `stop_voice_capture` is soft stop (transcribes collected audio);
   global stop and private mode perform a hard cancel (stop the microphone, clear state and
   suppress the transcript).
4. **Privacy and cancellation:** private mode blocks start, clears the last transcript and
   cancels; excluded foreground is rechecked every ~500 ms during capture and cancels/
   discards without transcribing; the worker checks cancel/private before and after
   starting the microphone; a new capture clears `lastTranscript`. On app exit
   (`RunEvent::Exit`), `shutdown_voice_capture`/`take_voice_capture_for_shutdown` join a
   listening worker but detach a worker in `processing` (`shutdown_should_join`), whose late
   result is discarded; a drop guard clears ownership on panic. An in-flight STT request
   cannot be interrupted on cancel/exit — the worker is detached and the result ignored.
5. **UI and flow:** `#voice-btn` toggles capture; the compact `#voice-panel` shows status,
   real level meter, timer `capturedMs/maxDurationMs`, stop and transcript; the collapsible
   `<details class="stt-config">` block sits inside Model & Provider with password input/
   save/clear/output. The frontend ignores voice events/transcript in private mode, clears
   transcript/UI on private mode, hides stale `lastTranscript` while listening/processing,
   shows the backend detail/hint for private/missing STT and disables the mic in private
   mode; the browser mock never pretends to be listening or configured; everything uses
   `textContent`. The final transcript fills the prompt input and invokes the existing
   dry-run flow (`runPlan()`) only when not in private mode and not busy; planning never
   executes and every step still requires UI approval.
6. **Validation:** automated tests are pure (audio helpers, STT config/URL/key/multipart/
   parser/errors with local mock TCP servers, pure VAD/state/redaction/shutdown tests in
   Tauri; no real microphone or real provider call). Real WASAPI microphone capture, real
   STT provider upload/transcription, privacy/exclusion transitions during listening/
   processing and exit during transcription still require manual Windows desktop
   validation.

## Security and privacy

- Mutating OCM commands require human two-step confirmation in the main UI (single-use
  10 s nonce bound to args; `run_ocm_command` only accepts calls from the `main` window;
  confirmation is a UX/consent barrier, not an OS sandbox against malicious local code),
  output is always redacted, `secrets reveal`/`--value` stay denied.
- Local MCP server: loopback only, mandatory session bearer token (constant-time compare;
  401 before revealing routes), no permissive CORS, `Cache-Control: no-store`,
  `X-Content-Type-Options: nosniff`, 1 MiB body / 8 KiB header caps, a 5 s connection-read
  deadline (headers/body; 2 s socket timeout), parse errors handled; the token is never
  logged, echoed or returned by status. `dispatch_request` checks shutdown before the
  handler and suppresses the response if shutdown is observed in flight; an
  already-dispatched backend call is not bounded by the 5 s deadline (its own limits: 60 s
  provider timeout in `run_goal`, action limits for execution) and may outlive
  `stop_mcp_server` up to that limit. MCP cannot confirm sensitive/destructive actions
  (`act` refuses `PlanOrigin::Mcp` plans, removes the token and clears the pending nonce
  only when plan/sequence/nonce match; `confirm_risk`/`confirmation_token` are rejected by
  the schema) — an external model/agent never approves itself.
- OCM profile and project launcher: main window only, blocked in private mode; profile is
  Drive-only with a fresh `SafetyGate`, 5 s nonce bound to command/profile/target, an
  excluded-apps check before confirmation (no nonce for an excluded target) and a re-check
  before typing, and a takeover check between typing and Enter;
  launcher is shell-free, arg-free and validates an absolute local directory (verbatim
  prefix stripped; `\\?\UNC\...`/device rejected).
- Threat model, trust boundaries and residual risks: [`docs/THREAT-MODEL.md`](../THREAT-MODEL.md).
- The model can never approve itself; confirmation comes from the user/UI.
- Password fields and destructive shell text are blocked; `Preview` and `Guide` execute
  nothing; `Background` uses UIA patterns only with no input injection (rejecting
  DoubleClick and offscreen/hidden elements); `Guide` only draws annotations on a
  click-through overlay; `Drive` requires explicit consent for SendInput on the foreground
  target.
- Approved execution is fail-closed: backend-enforced two-step confirmation (single-use
  nonce, 5 s) for sensitive/destructive, fresh `SafetyGate` re-evaluation, binding to the
  target (handle + PID + bounds), `WindowFromPoint` for clicks/scroll in Drive, modifier
  cleanup, and interruption by double-Esc within 600 ms, physical keyboard/mouse input
  (takeover cleared before target activation) or focus takeover. Background
  revalidates handle/PID/bounds, rejects password/disabled/cross-process elements and does
  not activate the window. UIA snapshots never read values or password names/ids. Blocked
  never runs; the app itself and the shell are never targets.
- Keys only in env or OS store; CLI output redacted; audit logs contain no secrets.
  The Model & Provider card saves/removes the DeepSeek key in Windows Credential Manager
  (`save_deepseek_api_key`/`clear_deepseek_api_key`/`get_secret_status`), never returns
  the value to the UI and keeps `DEEPSEEK_API_KEY` with precedence when set. The **Voz /
  STT** block saves/removes the voice key under target `MultiDiveAI/SttApiKey`
  (`save_stt_api_key`/`clear_stt_api_key`), with precedence `STT_API_KEY` →
  `OPENAI_API_KEY`/`ELEVENLABS_API_KEY` → vault, the same validation (8–512 chars, no
  whitespace/control), never returns the value to the UI, and voice errors are sanitized
  (including GitHub tokens).
- Voice: microphone audio stays in memory only and is sent to the configured STT provider
  over HTTPS (or loopback if `STT_API_URL` points to a local gateway), with multipart/WAV
  buffers zeroized; private mode blocks start, clears the last transcript and hard-cancels,
  global stop cancels without transcribing, an excluded foreground app is rechecked every
  ~500 ms and cancels/discards without transcribing, and exit detaches an in-flight
  processing worker (result discarded). Voice commands are main-window only and `voice://*`
  events are delivered only to `main`; the transcript (up to 4000 chars) is shown in the
  UI/prompt and only reaches DeepSeek when a dry-run plan is generated. An in-flight STT
  request is not interruptible on cancel/exit — its result is ignored.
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
- Floating HUD and sidebar: the HUD only projects sanitized state (no nonces, `clientToken`
  or secrets), confirms nothing, is hidden in private mode and during opt-in plan
  screenshots, is non-focusable and becomes click-through during `executing`;
  `hud_stop`/`hud_show_main` enforce the `hud`/`main` webview label, the `default`
  capability includes `hud` with `core:default` only, and CSP is unchanged. The collapsed
  sidebar preference lives only in `localStorage["multidive.sidebarCollapsed"]` (UI) and
  never grants permissions or execution.
- No persistent screen or audio recording: frames and voice audio stay in memory only,
  with no frame cache and no transcript persistence. The dry-run plan uses an opt-in
  screenshot (off by default, fresh capture with the window hidden), has no frame cache,
  and sanitizes/truncates provider errors. The theme preference lives only in
  `localStorage["multidive.theme"]` (light default; `"dark"` selects dark) and the sidebar
  preference in `localStorage["multidive.sidebarCollapsed"]`; neither is security state.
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
  OCM approval, `set_preview_mode`, onboarding (persistence/`onboardingCompleted` and
  legacy JSON), OCM profile (nonce bound to command/profile/target, pending cleanup,
  mode/private-mode blocking, takeover), project launcher (injectable runner, no real
  process) and MCP server (idempotent start, token-free status, `act` never self-confirms
  and refuses `PlanOrigin::Mcp` plans, dry-run `run_goal`, pending match by
  plan/sequence/nonce, redacted `Debug` for nonce-bearing outcomes, fail-closed client
  token, redacted preset) and HUD (pure derivation of
  idle/planning/executing/awaiting/completed/error/stopped states, privacy, override
  clearing on mode/private mode, idle global stop, executable-only progress,
  redaction/text bounds, camelCase serialization, 24px positioning and
  visibility/click-through predicates), plus pure voice tests (VAD, level/privacy-recheck
  throttles, error sanitization incl. GitHub, shutdown join/detach decision, panic cleanup
  guard, private/excluded/duplicate preflight, status/config error reporting and camelCase
  `VoiceStatus`/event contracts).
- `mda-win::audio`: pure WAV PCM16 helpers (header + samples), RMS 0–100, mono downmix,
  linear and streaming resampler (phase/length/continuity across packets), float32/PCM16/
  extensible format classification/validation and packet conversion to 16 kHz; off
  Windows an `Unsupported` stub (no real microphone capture).
- `mda-provider::stt`: provider/key/precedence/override resolution, key validation without
  echo, HTTPS/loopback URL policy, OpenAI/ElevenLabs multipart framing, parsing/transcript
  cap and local mock TCP servers for both providers, sanitized errors without key echo and
  the 512 KiB response cap (no real API calls).
- `mda-win::secret`/`hotkey`/`hooks`: DeepSeek and STT key validation (length/characters),
  `MultiDiveAI/DeepSeekApiKey` and `MultiDiveAI/SttApiKey` targets, global hotkey label,
  pure `DoubleEscapeTracker`/takeover flag and stale-owner/
  thread-liveness semantics; tests never write
  real credentials, register real OS hotkeys or install real hooks (real hook/double-Esc/
  takeover behavior requires manual desktop validation). `mda-provider` tests the
  stored-key fallback vs `DEEPSEEK_API_KEY`.
- `mda-mcp`: pure JSON-RPC tests (`initialize`/`ping`/`tools/list`/`tools/call`/
  notifications), six-tool schemas (`act` rejects confirmation fields), loopback HTTP server
  with token (401/404/405/400, body/header caps, deadline, security headers, concurrent
  requests while a backend call is blocked, 8-connection limit with 503, worker panic
  isolation and drop shutdown) and `serve_stdio`; no real input is triggered.
- `mda-ocm`: pure profile helpers (fail-closed allow-list with no non-read positional/
  flag, control/bidi rejection including `U+13440..=U+13455`, 1000-char bound),
  project directory (absolute local, no UNC/device, verbatim prefix stripped), strict
  loopback MCP URL, header-safe token and JSON preset with structural redaction/`Debug`.
- `mda-win` fixtures: `pipeline_fixture.rs` with synthetic BGRA frames covers the change
  gate, JPEG, frame ring and latency (no real screen capture).
- Verification run in this cycle: `cargo test --workspace` (294 passed, 0 failed, 1 ignored
  — pre-existing `tests::capture_command_works_on_a_real_desktop` real-desktop capture test
  requiring an interactive Windows desktop), `cargo clippy --workspace --all-targets
  -- -D warnings` and `cargo fmt --all -- --check` clean, and `npm run build` (tsc + Vite,
  emitting `dist/index.html`, `dist/hud.html` and `dist/overlay.html`) passed. `npm run
  tauri build` was verified on the earlier tree (HEAD 081c922: release `multidive.exe` +
  NSIS 3.59 MiB and MSI 5.24 MiB; smoke opened the main window with HUD and overlay hidden
  at idle) and was not re-run in this pass. `cargo deny
  check` (cargo-deny 0.22.3) and `cargo audit` (cargo-audit 0.23.0: 0 vulnerabilities
  across 426 dependencies) were verified earlier (all checks ok) and remain unchanged (no
  `Cargo.lock`/dependency version changes); they stay wired into CI. Installer signing and
  manual real-desktop validation (WGC/GDI/UIA/SendInput/hooks, the real floating HUD:
  visibility/click-through/transparency/Drive interaction, and voice: real WASAPI
  microphone capture + real STT provider upload/transcription) have not been run.
- Privacy: process-exclusion normalization/dedup (no path, limits), matching with/without
  `.exe` and rejection of excluded targets; `ExternalTarget` exposes `process_name` (pure
  test).
- Integration: fake provider + fake desktop; Windows window fixture for capture/UIA/SendInput.
- Windows CI: type-check + platform tests on a real desktop when enabled.
- Frontend: `tsc --noEmit` + Vite build; manual visual smoke.
- Security: `cargo audit`/`cargo deny` verified locally on 2026-12-16 (cargo-deny 0.22.3:
  advisories, bans, licenses and sources ok; cargo-audit 0.23.0: 0 vulnerabilities across
  426 dependencies) and wired into CI; dedicated risk-rule and privilege review still
  pending in this cycle. Threat model and deny config in
  [`docs/THREAT-MODEL.md`](../THREAT-MODEL.md) and `deny.toml`.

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
- Floating HUD: the window is non-focusable, so its buttons are mouse-only (keyboard users
  use the main window, tray or `Ctrl+Alt+Q`); terminal states stay visible until the next
  plan/stop/private mode; not all legacy custom commands are webview-label-gated
  (pre-existing). Real visibility, transparency, click-through and Drive interaction on the
  primary monitor require manual Windows desktop validation.
- Voice: real WASAPI microphone capture (default endpoint formats, level/VAD/soft stop),
  real STT provider upload/transcription (OpenAI/ElevenLabs or loopback gateway),
  private-mode/excluded-app switches during listening/processing and exit during
  transcription require manual validation; the chosen provider receives the recorded audio
  and an in-flight STT request is not interrupted on cancel (result discarded).

Portuguese version: [`docs/ARCHITECTURE.md`](../ARCHITECTURE.md).
