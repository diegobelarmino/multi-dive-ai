# MultiDive AI — Agent Guide

MultiDive AI is a Windows-first desktop agent written in Rust + Tauri 2 + WebView2.
The product UI and end-user docs are bilingual (Portuguese and English). Source identifiers,
code comments, commit messages, and technical docs are in English unless noted.

## Working agreement

- **Architecture first:** keep OS-specific code behind the traits in `crates/mda-platform`.
  Never import Windows APIs into `mda-core`, `mda-safety`, `mda-provider`, or `mda-ocm`.
- **Windows is the primary target**, but do not add Windows-only assumptions to shared code;
  Tauri/WebView2 and the core must stay portable to macOS and Linux.
- **Clean-room:** do not copy source code, prompts, assets, or documentation text from the
  reference projects listed in `NOTICE` / `docs/CLEAN-ROOM.md`. We implement our own code.
- **Safety is fail-closed:** destructive or sensitive actions require confirmation unless the
  user explicitly opted out; Preview/Dry-run is the default for new sessions/CLI.
- **No secrets in repo/logs/config:** keys come from `DEEPSEEK_API_KEY` or the OS credential
  store; redact output; never commit `.env` or credential files.
- **DeepSeek screen model is `deepseek-flash`** (vision). `deepseek-v4-pro` is text-only and
  must not be used to plan screen actions. Streaming requests send
  `thinking: { "type": "disabled" }`.
- **DeepSeek transport (`mda-provider/src/client.rs` and `client_async.rs`):** two clients
  with the same URL/model policy, byte limits and sanitized errors: blocking
  `DeepSeekClient` (`ureq` 2 + rustls, `new`/`with_timeout`/`stream_chat`) and cancellable
  async `DeepSeekAsyncClient` (`reqwest` 0.12 rustls + tokio) used by the Tauri plan.
  The async `stream_chat` takes `user_cancel` and `session_stop` (`AtomicBool`) and must
  keep polling both at least every 25 ms while waiting for headers, chunks or an error
  body, dropping the in-flight response promptly. `StreamAction::{Continue,Stop}` and
  `StreamChunk` callbacks are shared. `DEEPSEEK_API_KEY` (env) wins; when absent, the Tauri
  app falls back to `WindowsSecretStore` (Windows Credential Manager target
  `MultiDiveAI/DeepSeekApiKey`, `mda-win/src/secret.rs`) via
  `from_env_with_stored_key`. `save_deepseek_api_key`/`clear_deepseek_api_key`/
  `get_secret_status` never return or log the key value; keys are trimmed, bounded
  (8–512 chars) and rejected for empty/whitespace/control input. Enforce HTTPS for remote
  hosts and plain HTTP only for loopback (`127.0.0.1`/`localhost`/`[::1]`); keep redirects
  disabled; keep response/SSE bounds (2 MiB / 1 MiB) and the wall-clock deadline (60 s in
  Tauri); sanitize and truncate errors so keys, `Bearer` tokens and `sk-...` never leak.
- **Dry-run planner (`mda-session` + Tauri):** `run_dry_run`/`run_dry_run_messages` stream
  into `ActionStreamParser` and classify each action with `SafetyGate` only — dry-run must
  never inject input or execute actions. In Tauri, the async network task feeds chunks over
  an `mpsc` channel to the blocking session worker; keep the single-flight registration
  guard alive until that worker finishes, set `session_stop` on terminal `Done`/`Ask` or
  callback stop, and keep the `flush_trailing` contract (interrupted transports return
  `false` so trailing actions are never synthesized). Correlate `plan://step` events and
  `PlanOutcome.steps` by `planId` + per-run `clientToken`, and check cancellation before
  capture, during/after capture and before sending so an early cancel uploads nothing.
  Screenshot attachment is opt-in and off by default (`include_screenshot.unwrap_or(false)`):
  when enabled it is a fresh capture taken while the app's main window is hidden behind an
  RAII reveal guard (always restores show+focus). There is no frame cache — perception keeps
  only the latest event for the UI (cleared on stop) — and frames stay in memory (never
  logged, cached or persisted). Keep the 24-step / 48k stream-char / 4000 goal-char bounds
  and `cancel_dry_run` working. Replanning cycles (`run_dry_run_plan` with
  `continue_cycle=true`) require the same trimmed goal as the stored plan, an opt-in fresh
  screenshot and at least one executed step; only executed steps are summarized (bounded to
  24, truncated) in the history messages, and the previous plan is still cleared/validated
  as before. Cycles never bypass per-step approval or execute anything; the persisted
  `auto_replan` toggle only schedules the next cycle after a step is explicitly executed
  (same goal, opt-in fresh screenshot, Background/Drive mode, key present). Tests use local
  TCP mock servers / fake transports, not the real API.
- **Multi-monitor plan contract:** `run_dry_run_plan` selects the monitor containing the
  target window (center → largest overlap → primary), captures the opt-in screenshot from
  **that** monitor and stores its exact geometry in `StoredPlan.monitor` (`PlanMonitor`:
  id + x/y/width/height). Guide/preview overlay and `execute_plan_step` must resolve the
  stored monitor via `resolve_plan_monitor` and refuse with a new-plan error if the id or
  geometry changed; planner coordinates are normalized against that monitor (not always
  the primary). `mda-session` prompt text reflects the target monitor.
- **Settings persistence:** `PrivacyState` loads/saves `PersistedSettings` at
  `%APPDATA%\MultiDiveAI\settings.json` (or XDG/HOME fallback) containing only
  `excluded_processes` (normalized/deduped; invalid entries dropped on load) and
  `auto_replan`; private mode is intentionally not persisted. `set_excluded_apps` and
  `set_auto_replan` persist; failures are surfaced as command errors.
- **Approved execution (`mda-win/src/input.rs`, `uia.rs` + Tauri):** `run_dry_run_plan`
  itself never injects input; execution is the separate `execute_plan_step` command and
  only works in executable modes (`ExecutionMode::{Preview,Guide,Background,Drive}`;
  `set_execution_mode` validates the string, `set_preview_mode(true/false)` is the
  Preview/Drive alias; Preview and Guide keep `SafetyGate.preview_only=true` and refuse
  execution). Never weaken these invariants: fresh `SafetyGate` re-evaluation,
  `Blocked`/`Done`/`Ask` never executed, backend-enforced two-step confirmation (single-use
  nonce, 5 s TTL) for sensitive/destructive — `confirmRisk=true` alone must stay rejected,
  target snapshot (handle + PID + window bounds) must match the current external foreground
  target (otherwise require a new plan), and plan/execution are serialized by
  `ExecutionState.phase`. **Drive** additionally keeps exact foreground HWND +
  `WindowFromPoint` checks, modifier cleanup, and abort on double-Esc (600 ms) or focus
  takeover. **Background** (`uia.rs`) must stay injection-free: no `SendInput`,
  `SetCursorPos` or `SetForegroundWindow`; it revalidates target handle + PID + bounds
  before pattern calls, rejects points outside the target bounds and
  DoubleClick/Type/Key/Hotkey/Move/Done/Ask before COM, rejects
  password/disabled/offscreen/cross-process elements (including as scroll candidates),
  and only uses Invoke/Toggle/SelectionItem/ExpandCollapse/Scroll patterns plus an
  interruptible Wait; click/right-click ancestor fallback only walks upward while each
  ancestor passes the same checks.
  Snapshots are bounded (depth 1–6, ≤200 nodes, names/ids truncated), never read
  `ValuePattern.CurrentValue` and never expose password field names/ids; cached snapshots
  are invalidated when the target or plan changes. **Guide** (`show_guide_step`) only
  highlights a step of the last completed plan on the native overlay using the matching
  `planId`/`clientToken`, computes the target monitor/annotation without injecting input,
  keeps `Blocked` steps non-selectable in the UI, and hides the overlay on mode change,
  new plan or `hide_overlay`; the overlay window must stay click-through
  (`set_ignore_cursor_events`), non-activating, and carry no frames/persistence. A new
  plan invalidates the old plan and clears UIA/overlay caches; mode changes must be refused
  during execution and preserve custom sensitive terms. **Global controls:** `Ctrl+Alt+Q`
  is registered through `RegisterHotKey` in `mda-win/src/hotkey.rs`; the tray menu
  (Mostrar / Parar plano-percepção / Sair) and the hotkey call `trigger_global_stop`, which
  cancels the active dry-run, stops continuous perception, clears the overlay and emits
  `app://global-stop` (it never injects input); closing the main window hides it to the
  tray instead of quitting. Hotkey registration failure is non-fatal and surfaced as
  `global_hotkey` in `AppInfo`. **Privacy:** `privacy.private_mode` must block
  planning/capture/perception/UIA/overlay/execution, cancel the active dry-run, stop
  perception and clear the target/caches/last plan; excluded processes (normalized
  lowercase executable names, no paths, max 64/80 chars, deduped by stem) suppress the
  foreground target in the tracker and clear target/caches/overlay when matched; apps with
  unobservable process names are not assumed excluded. `preview_plan_step` only renders an
  already-approved, non-blocked, non-executed plan step on the overlay (same
  planId/clientToken/target binding as Guide) and never executes. Tests must remain pure
  (point mapping, key/hotkey parsing, snapshot limits/mapping, guide monitor
  selection/annotation mapping, secret-key validation, cycle-history bounds/gating,
  exclusion normalization/matching, invalid target/action rejection before
  injection/COM, foreground observation never own process); do not add automated tests
  that inject real SendInput, register real global hotkeys, write real OS credentials or
  drive real UIA actions; actual Windows injection is validated manually only.

## Layout

- `src/` — Vite + TypeScript frontend (main window; `overlay.ts`/`overlay.css` render
  Guide annotations from `overlay://annotations` and `get_overlay_payload`)
- `src-tauri/` — Tauri 2 application shell, IPC commands, capabilities, icons
- `crates/mda-core` — shared actions/responses/types and action parser
- `crates/mda-safety` — risk policy, Windows-oriented deny/confirm rules, confirmation types
- `crates/mda-provider` — DeepSeek/OpenAI-compatible payloads, incremental SSE parser
  and the HTTP/SSE streaming clients (`client.rs`: blocking `DeepSeekClient`;
  `client_async.rs`: cancellable `DeepSeekAsyncClient`; shared URL policy,
  byte/deadline limits, error sanitization)
- `crates/mda-session` — strict planner prompt, `build_dry_run_messages`,
  `PlannerTransport` trait (`flush_trailing`) and `run_dry_run`/`run_dry_run_messages`
  dry-run orchestrator (parser + safety classification, bounded steps/stream; never
  injects input)
- `crates/mda-ocm` — allow-listed, redacted bridge to the opencode-master `ocm` CLI
- `crates/mda-platform` — portable traits for capture, input, accessibility, audio, overlay,
  secret storage and process integration
- `crates/mda-win` — Windows perception and input backend: WGC + D3D11 staging, GDI
  fallback, persistent change-gated capture loop (`run_capture_stream`), BGRA→JPEG
  downscale, luma-thumbnail change gate and latest-frame-wins ring buffer (pure pipeline
  logic stays platform-independent and unit-tested); `input.rs` provides
  `ExternalTarget`/`external_foreground_target` and the approved SendInput executor
  `execute_action` (target activation, foreground/point guards, double-Esc + takeover
  abort; pure validation/mapping tests only); `uia.rs` provides bounded UI Automation
  snapshots (`snapshot_target`, `examples/uia_probe.rs`) and the Background-mode executor
  `execute_action_background` (control patterns only, no input injection); `secret.rs`
  implements `WindowsSecretStore` over Windows Credential Manager; `hotkey.rs` registers
  the global stop hotkey via `RegisterHotKey` with a dedicated message-loop thread
- `docs/` — architecture, clean-room record and roadmap (PT + EN where applicable)

## opencode-master usage

The global `opencode-master` (OCM 0.10.0) is installed in OpenCode. Use its agents and
skills when developing:

- `/orchestrate <task>` for multi-step work; `/plan` before major features; `/tdd` for logic.
- `architect` for boundaries/ADRs, `planner` for phased plans, `implementer`/`tdd-guide` for
  changes, `test-runner` for real checks, `rust-reviewer` and `security-reviewer` for reviews.
- The app's own bridge lives in `crates/mda-ocm`; keep its command allowlist strict and
  never expose secret values.

## Verification

- Rust: `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings`.
- Frontend: `npm run build` (`tsc --noEmit` + Vite build when configured).
- After UI/Tauri changes: `npm run tauri build` on Windows when the toolchain is available.
- Never claim a check passed unless you ran it and saw the result.
