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
- **No secrets in repo/logs/config:** the DeepSeek key comes from `DEEPSEEK_API_KEY` or the
  OS credential store; the voice STT key comes from `STT_API_KEY` /
  `OPENAI_API_KEY` / `ELEVENLABS_API_KEY` or the OS credential store
  (`MultiDiveAI/SttApiKey`); redact output; never commit `.env` or credential files.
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
- **Voice capture and STT (`mda-win/src/audio.rs`, `mda-provider/src/stt.rs`, Tauri + UI):**
  `WasapiCapture` implements `mda_platform::AudioCapture` using shared-mode WASAPI on the
  default console capture endpoint (`eCapture`/`eConsole`, COM init/uninit, 32-bit float /
  PCM16 / `WAVE_FORMAT_EXTENSIBLE`); `resolve_mix_format` validates `nBlockAlign` and
  `nAvgBytesPerSec` and packet byte length is checked before slicing. `StreamingResampler`
  keeps fractional phase and filter history across packets with a 3-tap low-pass
  (`0.25, 0.5, 0.25`) when downsampling to 16 kHz mono `i16`; `rms_level` is 0..=100 and
  `encode_wav_pcm16` writes a 44-byte RIFF/WAVE. Non-Windows is an `Unsupported` stub.
  `SttConfig`/`SttProvider` support `openai` (default:
  `https://api.openai.com/v1/audio/transcriptions`, model `whisper-1`,
  `Authorization: Bearer`) and `elevenlabs` (`https://api.elevenlabs.io/v1/speech-to-text`,
  model `scribe_v1`, `xi-api-key`); env `MDA_STT_PROVIDER`, optional `STT_API_URL` and
  `STT_MODEL`; key precedence `STT_API_KEY` -> `OPENAI_API_KEY`/`ELEVENLABS_API_KEY` ->
  Windows Credential Manager target `MultiDiveAI/SttApiKey` (`SecretKind::SttApiKey`).
  Keys follow the 8..=512 validation rules and are never echoed/logged (`Debug` redacts).
  URL policy is HTTPS remote / loopback-only HTTP, rejects userinfo/query/fragment,
  redirects disabled, 10 s connect / 30 s total timeout, 4 MiB request cap, 512 KiB
  response cap, 4 KiB error body cap, sanitized errors (including GitHub tokens). Multipart
  builder and response parsing are pure; empty transcript is rejected and transcript is
  capped at 4000 chars; multipart/WAV buffers are zeroized. Tauri commands
  `get_voice_status`, `save_stt_api_key`, `clear_stt_api_key`, `start_voice_capture`,
  `stop_voice_capture` are all `ensure_main_webview`; `VoiceStatus` is camelCase
  (`status/detail/sttConfigured/sttProvider/sttSource/capturing/lastTranscript/maxDurationMs/error`);
  events `voice://state`, `voice://level` (throttled ~60 ms, `{level,capturedMs}`) and
  `voice://transcript` (`{text,isFinal,error}`) are emitted only to `main` via `emit_to`
  (never global broadcast). Capture is a single-flight worker `mda-voice-capture` bounded
  to 30 s with pure VAD (threshold 12, min speech 250 ms, silence 1200 ms, no-speech
  15 s). Soft stop (`stop_voice_capture`) transcribes the collected audio; hard cancel
  (global stop / private mode) stops the mic, clears state and suppresses the transcript.
  Private mode blocks start and clears the last transcript; excluded foreground is
  rechecked every ~500 ms during capture and cancels/discards without transcription; the
  worker checks cancel/private before and after starting the mic; `lastTranscript` is
  cleared on a new capture. Exit (`RunEvent::Exit`) detaches a worker in `processing`
  (`shutdown_should_join`/`take_voice_capture_for_shutdown`) so quitting never blocks on
  STT; audio samples/WAV are zeroized and a drop guard clears ownership on panic. Audio is
  memory-only (never persisted) and there is no second engine; the final transcript fills
  the prompt input and invokes the existing `runPlan()` DeepSeek dry-run pipeline only
  when not private mode and not busy (planning never executes; approvals still require the
  UI). Automated tests are pure (WAV/RMS/downmix/resampler/mix-format validation;
  STT config/URL/key/multipart/parser/sanitized error with local TCP mock servers; pure
  VAD/voice state/shutdown/redaction tests); never record a real microphone or call a
  real STT provider in automated tests.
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
  when enabled it is a fresh capture taken while the app's main window and the floating HUD
  are hidden behind an RAII reveal guard (always restores show+focus and resyncs the HUD
  without focusing it). There is no frame cache — perception keeps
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
  `excluded_processes` (normalized/deduped; invalid entries dropped on load),
  `auto_replan` and `onboarding_completed`; private mode is intentionally not persisted.
  `set_excluded_apps`, `set_auto_replan` and `set_onboarding_completed` persist; failures
  are surfaced as command errors (and `set_onboarding_completed` rolls back in-memory
  state).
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
  `WindowFromPoint` checks, modifier cleanup, clears the takeover flag before
  `activate_target` (never after activation or inside the action loop, so physical
  keyboard/mouse input or double-Esc during the activation retry window still aborts),
  and aborts on physical input/double-Esc (600 ms) or focus takeover. **Background**
  (`uia.rs`) must stay injection-free: no `SendInput`,
  `SetCursorPos` or `SetForegroundWindow`; it revalidates target handle + PID + bounds
  before pattern calls, rejects points outside the target bounds and
  DoubleClick/Type/Key/Hotkey/Move/Done/Ask before COM, rejects
  password/disabled/offscreen/cross-process elements (including as scroll candidates),
  and only uses Invoke/Toggle/SelectionItem/ExpandCollapse/Scroll patterns plus an
  interruptible Wait (physical keyboard/mouse input or double-Esc abort); click/right-click
  ancestor fallback only walks upward while each ancestor passes the same checks.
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
  that inject real SendInput, register real global hotkeys, install real low-level
  hooks, perform real desktop capture, write real OS credentials or drive real UIA
  actions; actual Windows injection/capture is validated manually only.
- **Local MCP server (`crates/mda-mcp` + Tauri):** transport/UI-agnostic JSON-RPC 2.0
  core (`initialize` protocol `2025-06-18`, `ping`, `tools/list`, `tools/call`,
  notifications) exposing `observe`, `screenshot`, `act`, `run_goal`, `status`, `stop`.
  `LoopbackHttpServer` serves `POST /mcp` on `127.0.0.1` only with
  `Authorization: Bearer <token>` (constant-time compare, min 16 chars, token never
  logged or returned in status), 1 MiB body / 8 KiB header caps, 5 s connection-read
  deadline (`CONNECTION_DEADLINE`, headers/body) with 2 s socket read/write timeouts,
  max 8 workers (503 beyond), `Cache-Control: no-store` +
  `X-Content-Type-Options: nosniff`, and no permissive CORS. `dispatch_request` checks
  shutdown before dispatching the handler and suppresses the response if shutdown is
  observed in flight; an already-dispatched backend call is not bounded by the 5 s
  deadline (own limits: 60 s provider timeout in `run_goal`, action limits in execution)
  and may outlive `stop_mcp_server` up to that limit. `serve_stdio` is
  library-only (not exposed as a Tauri command). Plans store `PlanOrigin { Ui, Mcp }`:
  plans created through MCP `run_goal` (`PlanOrigin::Mcp`) are dry-run only and `act`
  refuses them (`ensure_mcp_act_allowed`); the UI does not load MCP-origin plans, so to
  execute a goal through MCP, generate the plan from the MultiDive AI UI (UI-created plans
  can be acted on if the caller has the UI-issued `clientToken`) — only plans
  created/approved in the UI (`PlanOrigin::Ui`) can be acted on. `act`
  has no confirmation fields and never self-confirms (sensitive/destructive returns
  `needs_confirmation`; only the UI confirms), strips any nonce, and
  `finalize_mcp_act_outcome` clears `pending_confirmation` only when plan_id + sequence
  + nonce match the pending entry. Nonce-bearing outcomes (`ExecuteOutcome`,
  `StepDecision`, `OcmCommandOutcome`) redact tokens in custom `Debug`;
  `normalize_client_token`/`random_client_token` fail closed on RNG failure (no
  predictable `plan-{id}` fallback). `run_goal` is dry-run only; `screenshot` respects
  private mode/excluded foreground and stays in memory. Start/stop/status/preset
  commands are main-window only; the token is generated per start and omitted from
  status responses. Preset UI renders `redactedJson` by default; the full `configJson`
  with the bearer token appears only after an explicit click on "Revelar preset completo
  (contém token)" with a warning, is held only in a JS variable, and is cleared/hidden
  on error or when the server stops.
- **Input hooks (`mda-win/src/hooks.rs`):** observe-only `WH_KEYBOARD_LL`/
  `WH_MOUSE_LL` on a dedicated message-loop thread, always calls `CallNextHookEx`,
  ignores injected events (including lower-integrity flags), uses pure
  `DoubleEscapeTracker` (600 ms, ignores auto-repeat, requires key-up), dispatches the
  callback to a bounded worker under `catch_unwind`, serializes registration and
  teardown with a mutex, and exposes the global takeover flag checked by Drive and
  Background (`takeover_requested`). Each registration carries a unique owner/generation
  id and a per-registration thread liveness flag: a stale guard must never clear a newer
  registration or post `WM_QUIT` to a dead/reused thread id; teardown of the hook and
  hotkey guards runs explicitly on `tauri::RunEvent::Exit`, and `hooks_ready` is set only
  if the guard was actually stored (poisoned mutex fails closed). Registration failure is
  non-fatal and surfaced in `AppInfo`/onboarding (`hooksReady`/`hooksDetail`); the
  `Ctrl+Alt+Q`/Esc polling path remains.
- **Cursor positioning and action sequences (`mda-win/src/input.rs`):** cursor
  placement uses `SendInput` `MOVE|ABSOLUTE|VIRTUALDESK` (not `SetCursorPos`) so
  injected events are flagged and never trip the takeover hook;
  `execute_action_sequence` validates every action before activation, and the shared
  `run_prepared_actions` path clears the takeover flag once before `activate_target`
  (never after activation or inside the action loop, so physical keyboard/mouse input or
  double-Esc during the activation retry window still aborts) and checks abort/foreground
  between actions.
- **Pipeline latency stats (`mda-win/src/pipeline.rs`):** `LatencyWindow`/
  `LatencySummary` (capacity 64 in the capture loop) feed
  `StreamStats.recent_capture_ms`, `recent_encode_ms`, `recent_tick_ms` and
  `recent_emit_interval_ms` (serde default). Deterministic fixtures live in
  `crates/mda-win/tests/pipeline_fixture.rs` (synthetic buffers, no real capture);
  real WGC/GDI capture remains manual.
- **Onboarding:** `get_onboarding_status` and `set_onboarding_completed` (main window
  only) persist `onboardingCompleted` next to `excluded_processes`/`auto_replan`
  (private mode is never persisted); the first-run dialog can be dismissed for the
  current session only, and this Windows build shows no OS capture/accessibility
  prompt.
- **Main window UI, theme, compact layout and collapsible sidebar (`src/`):** light theme
  is the default (`<html data-theme="light">`; light tokens in `:root`: background
  `#f4f7fb`, surface `#ffffff`, border `#dce5f0`, text `#0f1b2d`, muted `#5c6e86`) and
  dark is an override (`html[data-theme="dark"]`) keeping the dark navy palette
  (background `#080E1B`, sidebar `#0B1424`, surface `#111C30`, border `#243651`, primary
  `#0878F9`, cyan `#34D9E8`, success `#16C784`, warning `#F5B942`, danger `#F05D67`,
  text `#F1F5FC`, muted `#91A1B8`). `#theme-toggle-btn` toggles light/dark and persists
  only `localStorage["multidive.theme"]` (`"dark"` selects dark, anything else = light;
  UI-only, never security state). Keep the compact minimalist layout: 220px sidebar with
  active nav, two-column content grid responsive from 1280×720 to 1920×1080/DPI, compact
  spacing, hidden verbose prose/notes, height-aware compact media query
  (`@media (min-width: 1101px) and (max-height: 940px)`), and the standardized
  card/control system; the onboarding modal and overlay palette follow the same theme.
  Visual QA screenshots (light/dark at 1920×1080, 1366×768 and 1280×720) showed no
  horizontal overflow, collapsed STT details and the voice panel hidden at idle;
  1920×1080 and 1600×900 fit without scroll, 1366×768 has minimal scroll. The "O que já
  está pronto nesta build" (Roteiro) section, sidebar Roteiro link and
  feature-grid/engine-pill UI were intentionally removed; `get_app_info` still returns
  `features` (API unchanged) and the `voice` feature status is `"ready"` on Windows
  (`"partial"` off-Windows) with detail about WASAPI 16 kHz mono + configurable STT and
  no persistent recording. All original IDs/handlers/IPC stay intact except the
  intentionally removed features/feature-grid/engine-pill elements; `prompt-count`
  (0/2000 counter), `plan-empty-cta` ("Gerar plano agora", wired to the same plan flow),
  theme/sidebar/voice IDs (`theme-toggle-btn`, `sidebar-collapse-btn`, `voice-btn`,
  `voice-panel`, `voice-status-text`, `voice-level`, `voice-level-fill`, `voice-timer`,
  `voice-stop-btn`, `voice-transcript`, `stt-config`, `stt-provider-label`,
  `stt-key-state`, `stt-key-input`, `stt-save-btn`, `stt-clear-btn`, `stt-output`) are
  additive. `#sidebar-collapse-btn` toggles `.shell.sidebar-collapsed` (68px icon-only
  sidebar; hides labels, build-meta and the compact preview pill), persists the
  preference only in `localStorage["multidive.sidebarCollapsed"]` (UI-only, never
  security state), and updates `aria-expanded`/`aria-label`; the toggle is hidden at
  ≤900px where the sidebar becomes horizontal. Voice UI invariants: `#voice-btn` is the
  mic toggle; compact `#voice-panel` shows status, a level meter fed by real
  `voice://level`, timer `capturedMs/maxDurationMs`, stop and transcript; the
  `<details class="stt-config">` block inside Modelo & Provider holds the password
  `#stt-key-input` with save/clear/output. The frontend ignores voice events/transcripts
  in private mode, clears transcript/UI on private mode, hides stale `lastTranscript`
  while listening/processing, shows the backend detail/hint for private/missing STT and
  disables the mic in private mode; the browser mock never pretends to be listening or
  configured; all UI writes use `textContent` only.
- **Floating minimized HUD (`hud` window + Tauri):** new `hud` window (`hud.html`,
  `src/hud.ts`, `src/hud.css`, Vite multi-entry) is 480×88, transparent, decorations
  off, always-on-top, skipTaskbar, hidden while idle and non-focusable (`focusable=false`,
  never `set_focus`), positioned top-right of the primary monitor with a 24px margin by
  the backend (`sync_hud_window`). It is a projection of existing state, never a second
  engine: no polling and no new capture; state is derived from existing
  `AppState`/`last_plan`/phase and emitted as `hud://state` via `emit_to("hud", ...)`
  (global emit fallback) on real transitions (planning/executing/awaiting_approval/
  completed/error/stopped/idle, private mode, mode changes, global stop, cancel).
  Commands: `get_hud_state` (read-only camelCase `HudState`: status/title/detail/goal/
  planId/totalSteps/completedSteps/currentStep/progressPercent/pauseSupported/mode/
  privateMode/updatedAtMs), `hud_stop` (label-checked hud/main, calls existing
  `trigger_global_stop`), and `hud_show_main` (label-checked hud/main, shows/focuses
  main). Never weaken these invariants: every step still requires explicit UI approval
  (the HUD never confirms sensitive/destructive actions and carries no nonces,
  clientTokens or secrets); text is redacted and truncated (≤140 detail / ≤120 goal);
  progress is computed only from executable work (`completed_executable`/
  `total_executable`, excluding `Blocked`/`Done`/`Ask`; `Some(100)` when all executable
  steps are done, `None` when there are none) while `totalSteps`/`completedSteps` remain
  real plan counts; `pauseSupported` is always `false` (Pause stays disabled, no pause
  backend) and Stop uses global stop while Expand shows main. `hud://state` is hidden in
  private mode (stale terminal overrides cleared on private-mode toggle and the
  pending-confirmation override cleared on mode change; global stop while idle must not
  pop the HUD). `WindowRevealGuard` hides both `main` and
  `hud`, sets `hud_capture_suppressed` and serializes suppression/visibility with the
  leaf `hud_window_sync` mutex (never hold locks across emits or blocking window
  getters) so the HUD never appears in opt-in plan screenshots sent to DeepSeek. During
  `executing` the HUD is click-through (`set_ignore_cursor_events(true)`) so Drive clicks
  pass to the target; stop alternatives remain `Ctrl+Alt+Q`/tray/main. The `default`
  capability includes `hud` with `core:default` only; CSP is unchanged. The HUD frontend
  writes with `textContent` only, guards freshness by `updatedAtMs`, and shows the demo
  preview only outside Tauri. Known LOW limitations to keep documented: the HUD is
  non-focusable so its buttons are mouse-only (keyboard users use main/tray/hotkey),
  terminal HUD states stay visible until the next plan/stop/private mode, and not all
  legacy custom commands are webview-label-gated (pre-existing).
- **OCM automation, preset and launcher (`mda-ocm` + Tauri):** `classify_args` is
  fail-closed: mixed commands (`rules`, `skills`, `mcp`, `worktree`) are `Allow` only
  bare or with a safe read subcommand (`SAFE_READ_SUBCOMMANDS`) whose trailing tokens
  are all `SAFE_READ_FLAGS`; `READ_ONLY_COMMANDS` are `Allow` only bare or with only
  `SAFE_READ_FLAGS`; any other positional/unknown flag => `RequiresApproval`;
  `secrets reveal`/`--reveal`/`--value*` stay `Denied`. Profiles
  `orchestrate`/`plan` build `/orchestrate`/`/plan` plus an optional bounded task
  (≤1000 chars; rejects control, line/paragraph separator and `Cf`/bidi characters,
  including `U+13440..=U+13455`) and type it plus Enter into the last external foreground
  target in **Drive** only; both actions get a fresh `SafetyGate` evaluation,
  sensitive/destructive text requires the backend two-step confirmation (single-use
  nonce, 5 s TTL, bound to exact command/profile/target snapshot), takeover is checked
  between type and Enter, the excluded-apps list is checked before
  `evaluate_profile_confirmation` (excluded targets fail closed before any confirmation
  nonce is issued) and re-checked immediately before typing
  (`ensure_ocm_target_not_excluded`), and it is refused in
  Preview/Guide/Background/private mode. `launch_ocm_project` spawns `MDA_OPENCODE_BIN`
  or `opencode` without a shell in a validated canonical absolute local directory; the
  resolver strips the Windows verbatim prefix (`\\?\C:\...` -> `C:\...`), rejects
  `\\?\UNC\...`, `\\?\Volume{...}` and other device forms, and re-validates a local
  absolute non-UNC path (main window only; private mode refused). `get_ocm_mcp_preset`
  returns config JSON for server `multidive` with `Authorization: Bearer <token>` plus
  a structurally redacted version; the UI shows the redacted JSON by default and the
  full token only after an explicit click on "Revelar preset completo (contém token)"
  with a warning (see MCP bullet for clearing rules). Helpers:
  `validate_mcp_loopback_url`, `validate_mcp_token`, `redact_ocm_mcp_config_json`.
- **Supply chain and threat model:** `deny.toml` configures cargo-deny
  (advisories, licenses, bans, sources) and `docs/THREAT-MODEL.md` records assets,
  trust boundaries, mitigations and residual risks. Verified locally on 2026-12-16:
  cargo-deny 0.22.3 `cargo deny check` passed (advisories, bans, licenses, sources
  ok) and cargo-audit 0.23.0 `cargo audit` reported 0 vulnerabilities across 426
  scanned crate dependencies; both now run in `.github/workflows/ci.yml` (requires
  network/advisory DB). All workspace members declare `publish = false`, so
  `allow-wildcard-paths = true` exempts their path-only internal deps while
  external wildcard requirements remain denied. Never claim a check passed unless
  you ran it and saw the result.

## Layout

- `src/` — Vite + TypeScript frontend (main window with light default/theme toggle,
  compact layout, collapsible sidebar and voice controls; `overlay.ts`/`overlay.css`
  rendering Guide annotations from `overlay://annotations` and `get_overlay_payload`,
  and `hud.ts`/`hud.css` for the floating minimized HUD `hud.html`; Vite multi-entry
  builds `index.html`, `overlay.html` and `hud.html`)
- `src-tauri/` — Tauri 2 application shell, IPC commands, capabilities, icons
- `crates/mda-core` — shared actions/responses/types and action parser
- `crates/mda-safety` — risk policy, Windows-oriented deny/confirm rules, confirmation types
- `crates/mda-provider` — DeepSeek/OpenAI-compatible payloads, incremental SSE parser
  and the HTTP/SSE streaming clients (`client.rs`: blocking `DeepSeekClient`;
  `client_async.rs`: cancellable `DeepSeekAsyncClient`; shared URL policy,
  byte/deadline limits, error sanitization), plus the voice STT client (`stt.rs`:
  OpenAI/ElevenLabs providers, env/key precedence, multipart upload, bounded/sanitized
  errors)
- `crates/mda-session` — strict planner prompt, `build_dry_run_messages`,
  `PlannerTransport` trait (`flush_trailing`) and `run_dry_run`/`run_dry_run_messages`
  dry-run orchestrator (parser + safety classification, bounded steps/stream; never
  injects input)
- `crates/mda-ocm` — allow-listed, redacted bridge to the opencode-master `ocm` CLI,
  plus OCM automation profile, MCP preset and project-directory validation helpers
- `crates/mda-mcp` — transport/UI-agnostic MCP JSON-RPC 2.0 core (`McpHandler`,
  `AgentBackend`, tool schemas), authenticated loopback `LoopbackHttpServer`
  (`POST /mcp` on `127.0.0.1`) and library-only `serve_stdio`
- `crates/mda-platform` — portable traits for capture, input, accessibility, audio, overlay,
  secret storage and process integration
- `crates/mda-win` — Windows perception, input and audio backend: WGC + D3D11 staging,
  GDI fallback, persistent change-gated capture loop (`run_capture_stream`), BGRA→JPEG
  downscale, luma-thumbnail change gate and latest-frame-wins ring buffer (pure pipeline
  logic stays platform-independent and unit-tested); `audio.rs` provides `WasapiCapture`
  (shared-mode WASAPI 16 kHz mono PCM16, stateful streaming resampler, pure
  `rms_level`/`encode_wav_pcm16`/mix-format validation helpers, non-Windows
  `Unsupported` stub); `input.rs` provides
  `ExternalTarget`/`external_foreground_target` and the approved SendInput executors
  `execute_action`/`execute_action_sequence` (absolute SendInput cursor placement, target
  activation, foreground/point guards, double-Esc + takeover abort; pure
  validation/mapping tests only); `uia.rs` provides bounded UI Automation snapshots
  (`snapshot_target`, `examples/uia_probe.rs`) and the Background-mode executor
  `execute_action_background` (control patterns only, no input injection); `hooks.rs`
  installs observe-only low-level keyboard/mouse hooks with a pure `DoubleEscapeTracker`
  and global takeover flag; `secret.rs` implements `WindowsSecretStore` over Windows
  Credential Manager for both `MultiDiveAI/DeepSeekApiKey` and `MultiDiveAI/SttApiKey`
  (`SecretKind::SttApiKey`); `hotkey.rs` registers the global stop hotkey via `RegisterHotKey`
  with a dedicated message-loop thread; `pipeline.rs` holds pure frame-pipeline and
  `LatencyWindow`/`LatencySummary` logic (`tests/pipeline_fixture.rs`)
- `docs/` — architecture, clean-room record, roadmap and threat model (PT + EN where
  applicable); root `deny.toml` configures cargo-deny (verified with cargo-deny 0.22.3
  and cargo-audit 0.23.0 on 2026-12-16; wired into CI)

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
- Current tree verified on 2026-12-16: `cargo test --workspace` 294 passed, 0 failed,
  1 ignored (manual real-desktop capture); `cargo clippy --workspace --all-targets -- -D
  warnings` and `cargo fmt --all -- --check` clean; `npm run build` passed and emits
  `dist/index.html`, `dist/hud.html` and `dist/overlay.html`. `npm run tauri build` was
  verified on the earlier tree (HEAD 081c922: release `multidive.exe` plus NSIS
  3.59 MiB / MSI 5.24 MiB, release smoke opened the main window with HUD/overlay hidden
  at idle) but was not re-run in this pass; real WASAPI microphone capture and a real
  STT provider upload/transcription remain pending/manual validation on Windows desktop.
  Real HUD visibility/click-through/transparency and Drive interaction still require
  manual desktop validation. Dependency policy (`cargo deny`/`cargo audit`,
  0 vulnerabilities) was verified earlier and is unchanged (no lockfile/dependency
  changes).
- Never claim a check passed unless you ran it and saw the result.
