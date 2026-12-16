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
- Higher-impact operations require explicit approval; output is redacted.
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
2. Screenshot is **opt-in** (switch off by default): when enabled, it reuses the live
   perception JPEG while the loop is running; otherwise it takes a fresh one-shot
   capture. It never falls back to a stopped session's cached frame; `stop_perception`
   and worker exit clear the cached frame/event from memory.
3. Prompt + history + goal (+ JPEG) go to `POST /chat/completions` as an SSE stream
   through `DeepSeekAsyncClient` (`thinking` disabled, 60 s deadline, 2 MiB/1 MiB caps,
   sanitized errors). The key comes from `DEEPSEEK_API_KEY` only. Cancellation is checked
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
6. No input is injected into the desktop and frames are never logged or persisted.

## Security and privacy

- The model can never approve itself; confirmation comes from the user/UI.
- Password fields and destructive shell text are blocked; `Preview` never injects input;
  `Drive` requires explicit consent.
- Keys only in env or OS store; CLI output redacted; audit logs contain no secrets.
  Today the dry-run plan reads `DEEPSEEK_API_KEY` only; the Credential Manager/DPAPI UI
  remains a future step.
- Screen/audio not recorded by default; optional transcript/summary retention for local
  diagnostics only. The dry-run plan uses an opt-in screenshot (off by default), keeps
  frames in memory only, and sanitizes/truncates provider errors.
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
  and dry-run loop with a fake transport.
- Integration: fake provider + fake desktop; Windows window fixture for capture/UIA/SendInput.
- Windows CI: type-check + platform tests on a real desktop when enabled.
- Frontend: `tsc --noEmit` + Vite build; manual visual smoke.
- Security: `cargo audit`/`cargo deny`, dedicated risk-rule and privilege review.

## Known risks

- Windows capture/overlay/input vary across GPU/Chromium apps, DPI and elevated privileges;
  WGC + fallback + real-window tests are mandatory.
- Cloud latency (DeepSeek) is variable; mitigate with change-gated capture, downscale,
  instant local commands, incremental streaming, and a local fast decider. The dry-run
  plan enforces a 60 s deadline and byte limits; long streams are truncated.
- Porting macOS/Linux is not just recompiling: capture, permissions, accessibility and input
  injection need native per-OS backends (see `docs/ROADMAP.md`).

Portuguese version: [`docs/ARCHITECTURE.md`](../ARCHITECTURE.md).
