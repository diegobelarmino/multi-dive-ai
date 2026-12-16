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
└───────────────────┴──────────────┴──────────────┴────────────┘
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
- Chunk-safe SSE parser; actions are extracted and executed as soon as complete.
- Ollama/LM Studio are OpenAI-compatible; future model catalog filters
  `input_modalities` containing `"image"`.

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

## Security and privacy

- The model can never approve itself; confirmation comes from the user/UI.
- Password fields and destructive shell text are blocked; `Preview` never injects input;
  `Drive` requires explicit consent.
- Keys only in env or OS store; CLI output redacted; audit logs contain no secrets.
- Screen/audio not recorded by default; optional transcript/summary retention for local
  diagnostics only.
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
- Integration: fake provider + fake desktop; Windows window fixture for capture/UIA/SendInput.
- Windows CI: type-check + platform tests on a real desktop when enabled.
- Frontend: `tsc --noEmit` + Vite build; manual visual smoke.
- Security: `cargo audit`/`cargo deny`, dedicated risk-rule and privilege review.

## Known risks

- Windows capture/overlay/input vary across GPU/Chromium apps, DPI and elevated privileges;
  WGC + fallback + real-window tests are mandatory.
- Cloud latency (DeepSeek) is variable; mitigate with change-gated capture, downscale,
  instant local commands, incremental streaming, and a local fast decider.
- Porting macOS/Linux is not just recompiling: capture, permissions, accessibility and input
  injection need native per-OS backends (see `docs/ROADMAP.md`).

Portuguese version: [`docs/ARCHITECTURE.md`](../ARCHITECTURE.md).
