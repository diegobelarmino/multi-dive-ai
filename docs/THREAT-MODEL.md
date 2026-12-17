# Threat Model — MultiDive AI

This document describes the security assumptions, trust boundaries, assets and
threats for MultiDive AI, together with the mitigations that are present in the
source tree and the residual risks that remain. It is an engineering threat
model, not a certification or a claim that the product is free of
vulnerabilities.

References are to files and symbols in this repository. Behavior described here
is the behavior implemented in the workspace at the time of writing; anything
that has not been validated in real Windows conditions is called out in
[Verification and evidence](#verification-and-evidence).

## Scope and assumptions

- MultiDive AI is a **Windows-first local desktop agent** (Rust workspace +
  Tauri 2 + WebView2) that runs in the interactivity of a single logged-in
  user's desktop session. It is operated by the user who owns that session.
- The user authorizes use of capture, UI Automation, input injection and the
  local `ocm`/`opencode` tools on their own machine and only on windows/apps
  they are permitted to control.
- There is **no network-facing service** by default. Outbound network traffic
  is limited to the configured provider endpoint (DeepSeek by default) when the
  user or an MCP client requests a plan, the configured STT endpoint when the
  user finishes a voice capture (OpenAI or ElevenLabs; HTTPS for remote
  hosts, plain HTTP only for loopback), fixed pinned HTTPS downloads when the
  user explicitly requests the offline Whisper engine/model (GitHub releases /
  HuggingFace), and `npm install -g` of pinned OpenCode/OCM versions when the
  user confirms the self-install (`install_opencode_runtime`). The only
  listening socket is the **optional local MCP HTTP server bound to
  `127.0.0.1`**, started explicitly from the main window (`start_mcp_server`
  in `src-tauri/src/lib.rs`) or auto-started for a native OpenCode run
  (`ensure_mcp_server_running`, stopped again by an `AutoStartedMcpGuard` if
  that run started it). The local `whisper-server.exe` engine also listens on
  `127.0.0.1` with an ephemeral port while an offline model is active. The
  `mda-mcp` crate also contains a newline-delimited stdio transport
  (`serve_stdio`), which is not wired to a Tauri command in this tree.
- **Preview is the default mode.** `ExecutionMode::Preview` is the initial
  mode, `PolicyConfig::default().preview_only` is `true` in
  `crates/mda-safety/src/lib.rs`, and only an explicit mode switch plus
  per-step approval can lead to desktop input (`execute_plan_step` in
  `src-tauri/src/lib.rs`).
- The app runs at the user's normal integrity level. UIPI may prevent input
  injection into elevated windows, but the app does not attempt to elevate
  itself or bypass Windows security boundaries.
- The app is not an OS sandbox, anti-malware product or DRM/credential
  protection boundary. A malicious process running as the same user, an
  administrator/root attacker, a compromised OS/WebView2 runtime, or a physical
  attacker with desktop access is outside the protection guarantee.

## Assets and protected data

| Asset | Where it lives | Why it matters |
| --- | --- | --- |
| DeepSeek API key | `DEEPSEEK_API_KEY` environment variable or Windows Credential Manager target `MultiDiveAI/DeepSeekApiKey` (`crates/mda-win/src/secret.rs`) | Unauthorized billing/data access to the provider account |
| STT provider API key | `STT_API_KEY`, then `OPENAI_API_KEY`/`ELEVENLABS_API_KEY`, else Windows Credential Manager target `MultiDiveAI/SttApiKey` (`SecretKind::SttApiKey`, `crates/mda-win/src/secret.rs`) | Unauthorized billing/data access to the voice transcription provider account |
| DeepSeek traffic (goal, prompt, optional screenshot) | In memory; sent to the configured provider endpoint over HTTPS when a plan runs | Screen content and user intent may be sensitive |
| Microphone audio and transcript | In memory only; audio is sent to the configured STT provider over HTTPS/loopback or to the local loopback `whisper-server.exe` when capture finishes and is then zeroized; final transcript is held in memory (`lastTranscript`, prompt input) and inserted into the goal sent to DeepSeek if a dry-run plan is generated; opt-in partial snapshots stay in memory and are zeroized | Voice may contain private conversations; audio/transcript must not persist or leak to other webviews/logs |
| Offline Whisper engine and models | Downloaded on explicit user action from fixed pinned HTTPS URLs into `%LOCALAPPDATA%\MultiDiveAI\voice` (`engine/Release/whisper-server.exe` + DLLs, `models/*.bin`), extracted with Windows `tar.exe`, validated by exact byte size | Third-party binaries/model files; must come only from pinned URLs and must not enable path/argument injection |
| Agent target/monitor permissions | `permissions` in `%APPDATA%\MultiDiveAI\settings.json` (`allowed_monitor`, `allowed_targets`), enforced by backend gates | Controls which windows/apps/screens the agent may plan/execute/observe/capture; tampering weakens user intent but cannot grant execution approval |
| Local MCP bearer token | In memory for the lifetime of the MCP server; generated per start in `start_mcp_server` | Grants access to local MCP tools |
| OCM MCP preset JSON | In memory; returned to the main window for copy/paste; `redacted_config_json` masks the token and is shown by default; `config_json` holds the real token and is shown only after the explicit reveal click ("Revelar preset completo (contém token)") | Copying it into OpenCode/OCM config persists the token outside the app |
| Screen frames/screenshots | In memory only (JPEG capture, latest-frame event, opt-in plan screenshot) | Screen may contain credentials, personal data, private apps |
| UI Automation snapshots | In memory, bounded, cached per target/plan and invalidated on target/plan change | App structure can reveal sensitive context |
| Target window identity | `ExternalTarget` (HWND, PID, title, bounds, process name) in memory | Binds approvals and execution to the intended window |
| Plan and execution state | In memory (`StoredPlan`, `clientToken`, pending confirmation nonces, `ExecutionPhaseGuard`) | Controls what may execute and enforces two-step confirmation |
| HUD state | In memory; emitted to the `hud` webview on `hud://state` (derived status/title/detail/goal/counters, redacted and truncated) | Visible on the desktop; must never expose secrets, nonces, `clientToken` or private-mode data |
| User desktop input integrity | User's physical keyboard/mouse vs. app-injected input | User must always be able to take over/abort |
| OCM CLI configuration/secrets | Managed by the external `ocm` CLI on disk; the app invokes it via an allow-listed bridge | Redaction/denial is the app's only visibility control |
| Settings file | `%APPDATA%\MultiDiveAI\settings.json` (XDG/HOME fallback): `excluded_processes`, `auto_replan`, `onboarding_completed`, `permissions` (`allowed_monitor`/`allowed_targets`), `voice` (`mode`, `offline_model`, `partial_enabled`) | Privacy/agent-permission/voice preferences; must contain no secrets and private mode is not persisted |
| Build/dependency integrity | `Cargo.lock`, `package-lock.json`, `deny.toml`, CI workflow | Supply-chain compromise would affect all above |

## Components and trust boundaries

```text
┌──────────────────────────────────────────────────────────────────────────┐
│ Tauri/WebView2 windows (untrusted-renderer boundary)                    │
│  main window (src/)  ──IPC invoke──▶  src-tauri/src/lib.rs commands      │
│  overlay window (src/overlay.ts, click-through, no frames/persistence)   │
│  hud window (src/hud.ts, non-focusable, click-through while executing)   │
│  CSP in src-tauri/tauri.conf.json; capability core:default only          │
└───────────────────────────────┬──────────────────────────────────────────┘
                                │ IPC commands (window-label checks on
                                │ MCP/OCM automation/launcher/OCM CLI/etc.)
┌───────────────────────────────▼──────────────────────────────────────────┐
│ Application core (src-tauri/src/lib.rs)                                  │
│  state: privacy, execution mode/phase, last_target, last_plan, MCP state │
│  planning: run_dry_run_plan ──▶ mda-session ──▶ mda-provider             │
│  execution: execute_plan_step ──▶ SafetyGate ──▶ mda-win input/uia       │
│  voice: start/stop_voice_capture ──▶ mda-win audio ──▶ mda-provider stt  │
│         offline: download_voice_model ──▶ whisper-server.exe (loopback)  │
│  OCM: run_ocm_command / run_ocm_window_profile / launch_ocm_project      │
│       install_opencode_runtime / run_opencode_native (Job Object)        │
│  permissions: list_agent_targets / set_agent_permissions + gates         │
│  MCP: TauriMcpBackend + start/stop/status/preset commands               │
└───────────┬───────────────────┬──────────────────────┬───────────────────┘
            │                   │                      │
┌───────────▼──────────┐ ┌──────▼───────────────┐ ┌────▼────────────────────┐
│ mda-safety           │ │ mda-provider         │ │ mda-ocm                 │
│ SafetyGate, rules,   │ │ DeepSeek request +   │ │ allow-list, redaction,  │
│ two-step verdicts    │ │ SSE, STT client,     │ │ shell-free runner,      │
│ (no execution)       │ │ download + local STT,│ │ preset/automation/proj, │
│                      │ │ HTTPS policy, bounds,│ │ npm/program resolution  │
│                      │ │ sanitization         │ │                         │
└──────────────────────┘ └──────────┬───────────┘ └────┬────────────────────┘
                                    │ HTTPS (DeepSeek/STT)│ local process (ocm)
┌───────────────────────────────────▼─────────────┐    │
│ mda-mcp (local only)                            │    │
│ McpHandler JSON-RPC ↔ AgentBackend;             │    │
│ LoopbackHttpServer 127.0.0.1 /mcp + Bearer      │    │
│ (also stdio transport in crate core)            │    │
└───────────────────────┬─────────────────────────┘    │
                        │ loopback HTTP              │
┌───────────────────────▼────────────────────────────▼────────────────────┐
│ mda-win (Windows backend)                                                │
│ capture.rs (WGC/D3D11 + GDI), audio.rs (WASAPI 16 kHz mono),             │
│ input.rs (Drive SendInput executor), uia.rs (Background UIA patterns +   │
│ snapshots), hooks.rs (observe-only WH_KEYBOARD_LL/WH_MOUSE_LL),          │
│ hotkey.rs (Ctrl+Alt+Q), secret.rs (Windows Credential Manager: DeepSeek  │
│ + STT keys), process_tree.rs (Job Object), windows_list.rs (targets)     │
└───────────────────────────────────────────┬──────────────────────────────┘
                                            │ Win32 / UIA / CredMan / WGC
                                            │ WASAPI microphone
┌───────────────────────────────────────────▼──────────────────────────────┐
│ OS / desktop / local processes boundary                                  │
│ Windows session, WebView2, desktop input queue, default microphone,     │
│ Credential Manager, foreground windows, other local processes,           │
│ ocm/opencode/npm CLIs, whisper-server.exe, DeepSeek/STT/GitHub/          │
│ HuggingFace endpoints                                                    │
└──────────────────────────────────────────────────────────────────────────┘
```

Trust-boundary notes:

- **Model output is untrusted data.** Streaming model output is parsed by
  `mda-core`/`mda-session` and classified by `mda-safety`; it is never treated
  as authority to execute without passing the gate and the approval path.
- **MCP clients and the preset token** are local but treated as untrusted
  callers: the HTTP layer authenticates before routing and the backend maps
  tools onto the same internal plan/execution functions used by the UI, without
  a confirmation path.
- **OCM/OpenCode** are external processes. `mda-ocm` controls how the app
  invokes `ocm` and what arguments/output it accepts, but it does not sandbox
  those programs.
- **The WebView** loads only local bundled assets (CSP `default-src 'self'`,
  `script-src 'self'`, `img-src 'self' data:`, `style-src 'self'
  'unsafe-inline'`; capability `src-tauri/capabilities/default.json` restricts
  permissions to `core:default` for `main`, `overlay` and `hud`; CSP unchanged).
  The `hud` window renders only derived, redacted HUD state with `textContent`, is
  non-focusable and click-through while `executing`; `hud_stop`/`hud_show_main`
  enforce the `hud`/`main` webview label (not all legacy custom commands are
  webview-label-gated — pre-existing).
- **Voice audio and transcript** cross a trust boundary to the configured STT
  provider or to the local loopback Whisper engine: microphone audio is captured
  by `crates/mda-win/src/audio.rs` (shared-mode WASAPI, memory-only), encoded as
  a WAV buffer and uploaded by `crates/mda-provider/src/stt.rs` to OpenAI or
  ElevenLabs over the same HTTPS-remote/loopback-only-HTTP policy with redirects
  disabled and bounded request/response sizes, or posted in memory to
  `http://127.0.0.1:<port>/inference` when offline mode is selected. Voice IPC
  commands are `ensure_main_webview`, and `voice://state`, `voice://level`,
  `voice://transcript` and `voice://model-progress` are emitted only to the
  `main` window via `emit_to` (never a global broadcast). The STT key is a
  separate secret (`SecretKind::SttApiKey`) with its own credential target; the
  offline engine/models are third-party files downloaded from fixed HTTPS URLs
  into the user's local app-data directory.
- **Agent permissions** are a user-intent restriction enforced in the backend:
  when `allowed_targets` is non-empty, planning, execution, MCP
  `observe`/`screenshot`, UIA snapshots, capture preview, continuous perception,
  OCM window profile and native screen context reject targets that do not match
  an allowed process (or process+title), and `allowed_monitor` (stable device
  ids) restricts capture/perception/plan monitors. Private mode and excluded
  apps are always checked first. The UI layout (single-screen no-scroll,
  settings modal) is not a security boundary, only ergonomics; backend checks
  remain authoritative.

## Threats and mitigations

Status values: **mitigated** (controls exist and are covered by code/tests),
**partially mitigated** (controls exist but depend on manual validation,
platform behavior or a residual gap), **accepted/residual** (known limitation),
**not implemented** (planned/absent).

### A. Untrusted model output, planning and approved execution

| # | Threat / attack scenario | Implemented mitigations (evidence) | Residual risk / status |
| --- | --- | --- | --- |
| A1 | A malicious, hallucinating or prompt-injected model (e.g., screen content says "ignore previous instructions") emits destructive/sensitive actions or tries to self-approve. | Every action is classified by `mda_safety::SafetyGate` (`crates/mda-safety/src/lib.rs`: `RiskLevel::{Safe,Sensitive,Destructive,Blocked}`, `Verdict::{Allow,Confirm,Block}`, fail-closed rules for destructive commands, sensitive terms/hotkeys). Dry-run planning (`run_dry_run`/`run_dry_run_messages` in `crates/mda-session`) only classifies and never injects input. `execute_plan_step_inner` re-evaluates with a fresh `SafetyGate`, rejects `RiskLevel::Blocked`, `Verdict::Block`, `Done`/`Ask`, already executed steps, missing/stale plan `clientToken`, and window changes. `Preview`/`Guide` modes keep `preview_only=true` and `ExecutionMode::can_execute()` refuses execution. | **Mitigated with residual:** classification is heuristic (command substring/sensitive-term rules); novel destructive intent may not match a rule and may become `Allow`/`Confirm`. The user remains the approver for every step; Preview is default. Prompt injection from screen content cannot auto-execute on its own, but can influence proposals the user sees. |
| A2 | Bypassing the two-step confirmation (UI spoofing, replay, `confirmRisk=true` alone, stale nonce, plan swap, mode race). | Backend issues a single-use 128-bit nonce from OS randomness (`getrandom`) with 5 s TTL, bound to plan/sequence/clientToken/action; `confirm_risk` without a valid nonce is rejected; any failed attempt clears the pending nonce (`prepare_step_for_execution` in `src-tauri/src/lib.rs`). Mode changes clear pending confirmations and are refused during execution (`apply_execution_mode`, `ExecutionPhaseGuard`/`mode_lock`). MCP `act` has no confirmation fields (`ActRequest` uses `#[serde(deny_unknown_fields)]`, `crates/mda-mcp/src/lib.rs`) and `TauriMcpBackend::act_impl` passes `None` for both confirm fields, strips `confirmationToken` from responses and clears `plan.pending_confirmation` only when the outcome's `plan_id` + `sequence` + nonce match the pending confirmation (`finalize_mcp_act_outcome`); an outcome without a matching token leaves pending state untouched. MCP `act` also refuses plans created through MCP `run_goal` (`PlanOrigin::Mcp`, `ensure_mcp_act_allowed`) — they are dry-run only and the UI does not load MCP-origin plans; only plans created/approved in the UI (`PlanOrigin::Ui`) can be acted on (to execute via MCP, generate the plan from the MultiDive AI UI and hold the UI-issued `clientToken`). Nonce-bearing outcomes (`ExecuteOutcome`, `StepDecision`, `OcmCommandOutcome`) implement a custom `Debug` that prints the token as `<redacted>`. OCM mutating commands use a separate 10 s single-use nonce bound to exact args (`execute_ocm_command_locked`). | **Mitigated.** Nonces live in memory only; TTL/one-time checks are unit-tested with injectable clocks. The UI is the only confirmation surface. |
| A3 | Wrong target / focus takeover: inject typing/clicks into a different window, an elevated window, a password field, or the app itself. | Plans capture and bind `ExternalTarget` with handle+PID+title+bounds+process name; `same_window` compares handle + PID + bounds only (title/process name are not part of the approval binding), and observation-time rejections (the app's own process, invisible/untitled windows and shell classes) are enforced separately in `external_foreground_target` (`crates/mda-win/src/input.rs`). `execute_plan_step_inner` requires the stored target to match the current external foreground target and the stored `PlanMonitor` id/geometry to still match (`resolve_plan_monitor`). Drive `execute_action` re-activates the target, requires exact foreground HWND, revalidates focus between phases, checks `WindowFromPoint` for pointer actions, cleans up modifiers, and aborts on double-Esc (600 ms), physical keyboard/mouse input (takeover flag) or foreground takeover/injected-hook takeover. The takeover flag is cleared before `activate_target` (never after activation or inside the action loop), so physical input observed during the up-to-~800 ms activation retry window still aborts. Cursor positioning uses `SendInput` with `MOUSEEVENTF_MOVE \| MOUSEEVENTF_ABSOLUTE \| MOUSEEVENTF_VIRTUALDESK` instead of `SetCursorPos`, so self-generated moves carry the injected flag and are ignored by the takeover hook; the low-level hooks ignore injected events including lower-integrity flags, and double-Esc ignores keyboard auto-repeat (a key-up and new physical Escape press are required). Hook registration and teardown are serialized by a registration mutex; each registration has an owner id and per-registration thread liveness so a stale guard cannot clear a newer registration or post `WM_QUIT` to a dead/reused thread id, and explicit teardown runs on `RunEvent::Exit`. `execute_action_sequence` clears takeover once before activation and checks abort between actions (used by the OCM profile type+Enter flow). Background `execute_action_background` never calls `SendInput`/`SetCursorPos`/`SetForegroundWindow`, revalidates handle+PID+bounds before UIA patterns, rejects unsupported actions before COM, and rejects password/disabled/offscreen/cross-process elements. `snapshot_target` is bounded (depth 1–6, ≤200 nodes, truncated names/ids) and never reads `ValuePattern.CurrentValue` or password names/ids. | **Partially mitigated / manual validation:** desktop automation inherently has a TOCTOU window between revalidation and injection/COM; UIPI can block elevated targets (fail-closed errors); real SendInput/UIA behavior and real hooks are validated manually (see checklist). |
| A4 | Resource exhaustion or denial of service from a runaway model response/stream. | Session bounds: 24 steps, 48k stream characters, 4000 goal characters; parser flushes only complete actions and `PlannerTransport::flush_trailing()` returns `false` on interruption so trailing actions are not synthesized. Provider bounds: HTTPS remote / loopback-only HTTP, redirects disabled, 2 MiB response, 1 MiB SSE buffer, 4 KiB bounded error body, 60 s wall-clock deadline in Tauri, cancellation flags polled at least every 25 ms (`crates/mda-provider/src/client.rs`, `client_async.rs`). Replanning history is bounded (≤24 executed steps, truncated). | **Mitigated.** Provider limits are tested with local mock servers (no real API calls in tests). |
| A5 | Sensitive screen data leaks through screenshot attachment, perception or logs. | Screenshot attachment is opt-in and off by default (`include_plan_screenshot(include) -> unwrap_or(false)`); when enabled, the main window and the floating HUD are hidden behind an RAII `WindowRevealGuard` for a fresh capture only (`WindowRevealGuard::hide` hides `main`/`hud`, sets `hud_capture_suppressed` and serializes suppression/visibility with the leaf `hud_window_sync` mutex so the HUD cannot appear in frames sent to DeepSeek); frames are in memory only, there is no frame cache, perception retains only the latest UI event and clears it on stop; previews/payloads are not logged; private mode blocks capture entirely. | **Mitigated** for app persistence/caching; residual exposure to the user-chosen cloud provider (TLS) when the user opts in, and to WebView memory/UI. |
| A6 | Microphone audio or voice transcript leaks through persistence, logs, wrong webview, or bypasses privacy/global stop; or the app pretends to listen when it is not. | `WasapiCapture` keeps audio in memory only; the capture worker zeroizes samples/WAV buffers after use and works on a single-flight `mda-voice-capture` thread bounded to 30 s; nothing is written to disk, cached or logged. Voice commands (`get_voice_status`, `save_stt_api_key`, `clear_stt_api_key`, `start_voice_capture`, `stop_voice_capture`, `get_voice_settings`, `set_voice_settings`, `download_voice_model`) call `ensure_main_webview`; `voice://state`, `voice://level`, `voice://transcript` and `voice://model-progress` are emitted only to `main` via `emit_to` (no global broadcast). `start_voice_capture` preflight blocks private mode, excluded foreground and duplicate captures and is rechecked after registration; the worker checks cancel/private before and after starting the microphone, rechecks private mode and excluded foreground every ~500 ms during capture, and cancels/discards audio without transcribing on match; private mode hard-cancels, clears `lastTranscript` and suppresses any transcript; global stop hard-cancels voice and downloads; exit detaches an in-flight processing worker (`shutdown_should_join`/`take_voice_capture_for_shutdown`) so quitting does not block on STT and its result is discarded. Opt-in partial snapshots are bounded (15 s/240k samples), handled by a single latest-wins worker with cancel/private/ownership checks and zeroized buffers, and never change status or trigger a plan. The transcript is capped at 4000 chars, rejected when empty, and the frontend ignores voice events/transcript in private mode, clears UI on private mode, hides stale `lastTranscript` while listening/processing and never pretends to listen/configured/downloading in the browser mock. STT errors are sanitized/truncated (key, `Bearer`, `xi-api-key`, `Authorization`, `sk-`, GitHub tokens redacted). | **Partially mitigated / manual validation:** the configured STT provider receives the recorded audio over HTTPS (or loopback HTTP if the user points `STT_API_URL` at a local gateway); the user must trust that provider. In-flight STT requests cannot be interrupted by cancel/exit — the worker is detached and its result discarded when it finishes. Real WASAPI capture, provider upload, offline download/engine, partial live transcription and privacy/exclusion transitions during capture/processing require manual Windows desktop validation. |

### B. Local MCP server (`mda-mcp` + Tauri backend)

| # | Threat / attack scenario | Implemented mitigations (evidence) | Residual risk / status |
| --- | --- | --- | --- |
| B1 | An unauthorized local process connects to the loopback MCP endpoint and invokes `observe`, `screenshot`, `run_goal`, `act`, `status` or `stop`. | Server binds only `127.0.0.1` (`LoopbackHttpServer::start`, `crates/mda-mcp/src/http.rs`). Each start generates a fresh 32-byte random token (hex, 64 chars) with `getrandom`; `validate_mcp_token` requires 16–512 ASCII bytes from a header-safe set and no whitespace/control. Requests require `Authorization: Bearer <token>` compared in constant time; duplicate `Authorization` headers are rejected; authentication happens before routing (401 before 404/405) and auth errors never echo supplied tokens (`authorization_matches`). No CORS headers are emitted. `start_mcp_server`, `stop_mcp_server`, `get_mcp_server_status` and `get_ocm_mcp_preset` call `ensure_main_webview`; status exposes only `token_configured: bool`, never the token (`mcp_status_of` in `src-tauri/src/lib.rs`). Dropping the server signals shutdown and joins only the accept thread; in-flight connection workers are detached (bounded backend calls; UI global stop/MCP `stop` handles cancellation), and Tauri `stop_mcp_server` is async and drops the server on `spawn_blocking` so shutdown does not block the UI. | **Partially mitigated / accepted residual:** any local process running as the same user that obtains the token (memory inspection, clipboard/config leak, UI copy) can call `observe`/`screenshot`/`run_goal`/`status`/`stop` and `act` for already-approved/allow steps in executable modes while not in private mode. The token is a bearer capability over plain HTTP loopback, not an OS security boundary; same-user loopback sniffing is not prevented. |
| B2 | MCP client tries to bypass SafetyGate, mode restrictions, privacy mode or two-step confirmation. | `TauriMcpBackend` delegates to the same `run_dry_run_plan_inner` / `execute_plan_step_inner` functions as the UI (`act_impl`, `run_goal_impl`, `screenshot_impl`). Those functions enforce private mode, execution mode, fresh SafetyGate evaluation, target binding, executed/blocked checks. `run_goal` is dry-run planning only (never executes) and reports `previewOnly` status; plans it creates are tagged `PlanOrigin::Mcp` and `act` refuses them (`ensure_mcp_act_allowed` in `src-tauri/src/lib.rs`); the UI does not load MCP-origin plans, so execution requires generating the plan from the MultiDive AI UI (UI-created plans can be acted on by a caller holding the UI-issued `clientToken`). `act` cannot pass confirmation flags; it only executes steps of plans created/approved in the UI (`PlanOrigin::Ui`), `needs_confirmation` never exposes the nonce and clears the plan's pending confirmation only when `plan_id` + `sequence` + nonce match the outcome (`finalize_mcp_act_outcome`); the user must confirm in the MultiDive UI. `stop` calls `trigger_global_stop` (cancels dry-run, stops perception, clears overlay; injects no input). `observe`/`status` redact target, plan and perception when private mode **or an excluded foreground app** is active (no target/plan data leaks for excluded apps); `screenshot` re-checks privacy/exclusion immediately before capture (narrowing, but not eliminating, the TOCTOU window). Argument schemas use `deny_unknown_fields` and length/control-character validation (`handler.rs`: `MAX_GOAL_CHARS`, `MAX_CLIENT_TOKEN_CHARS`, `MAX_MONITOR_ID_CHARS`); tool descriptions match the actual payloads (no monitor layout or UIA snapshot promise from `observe`; `status` does not expose secret availability). Plans without a caller-supplied token get a random non-secret fallback token (`normalize_client_token`/`random_client_token` in `src-tauri/src/lib.rs`) that fails closed (returns an error, no predictable `plan-{id}` fallback) if the OS RNG fails; this is defense-in-depth and does not change the rule that MCP cannot confirm sensitive/destructive steps. Nonce-bearing outcomes redact tokens in `Debug` output. | **Mitigated** with the B1 token-threat residual. In executable modes a token holder can `act` an `Allow` step that was explicitly approved by the user; MCP `run_goal` can initiate an outbound provider request (and upload a fresh screenshot if `include_screenshot=true`) when not in private mode. |
| B3 | Malformed HTTP/stdio input, oversized frames, slowloris or connection exhaustion. | HTTP caps: 8 KiB headers, 1 MiB body, a 5 s connection deadline (`CONNECTION_DEADLINE`) bounding request/socket reads (headers and body) in 50 ms poll slices with shutdown checks, 2 s socket read/write timeouts, one response per connection with `Connection: close`. Connections are handled on bounded concurrent worker threads (maximum 8 active; over the limit the accept loop writes a static 503 JSON response with the hardening headers, `write_overload_response`). The accept loop polls non-blocking with 10 ms shutdown checks; per-worker panics are isolated with `catch_unwind` and close only that connection; socket configuration errors close that connection. Rejects `Transfer-Encoding`, duplicate/missing/non-numeric/oversized `Content-Length`, wrong path/method; invalid JSON returns 400 with JSON-RPC parse error (`http.rs`). `dispatch_request` checks shutdown before dispatching the handler and suppresses the tool response (503 `server is shutting down`) if shutdown is observed while the handler is running. Stdio limits newline-delimited input to 1 MiB lines and stops on oversized line, returning parse errors for invalid UTF-8/JSON (`stdio.rs`). | **Mitigated with residual:** local DoS is bounded to 8 active slots per connection (connection I/O bounded by the 5 s deadline/2 s socket timeouts) with 503 responses beyond that, though a malicious local client can still occupy all slots up to 5 s and delay legitimate clients; it cannot kill the server or exceed bounded memory. `LoopbackHttpServer::drop` signals shutdown and joins only the accept thread, detaching in-flight workers: the 5 s connection deadline bounds socket I/O, not backend handler time, so an already-dispatched backend call remains an in-flight residual bounded by its own limits (e.g. `run_goal` uses the provider's 60 s timeout; execution is bounded by action limits) and can outlive `stop_mcp_server` up to that backend limit (user global stop or MCP `stop` handles cancellation). No TLS on loopback. Stdio transport is not currently exposed as an app command. |
| B4 | Token leak through logs, status, errors, presets or debug output. | `McpServerStatus` never includes the token; HTTP auth/parse error bodies contain static messages and tests assert the token is absent; `OcmMcpPreset` implements a custom `Debug` that prints `config_json` as `<redacted>`; `ExecuteOutcome`, `StepDecision` and `OcmCommandOutcome` redact confirmation/approval nonces as `<redacted>` in `Debug`; `build_ocm_mcp_preset` returns both `config_json` (real token, intended for copy/paste) and `redacted_config_json` (`Authorization: Bearer ***`); `validate_mcp_loopback_url`/`validate_mcp_token` error messages never echo rejected input (`crates/mda-ocm/src/lib.rs`). The UI renders only `redacted_config_json` by default; the full `config_json` is shown only after an explicit click on "Revelar preset completo (contém token)" with a warning, is kept only in a JS variable, and is cleared/hidden on error or when the server stops. | **Mitigated with UX residual:** `get_ocm_mcp_preset` intentionally returns the real `config_json` to the main window so the user can copy it after the explicit reveal; clipboard, terminal history, shell history, OpenCode config files and screen sharing can expose it. Documented as a secret that must be handled accordingly. |

### C. OCM CLI bridge, OCM window automation and project launcher

| # | Threat / attack scenario | Implemented mitigations (evidence) | Residual risk / status |
| --- | --- | --- | --- |
| C1 | Command injection into the `ocm` CLI through crafted arguments or shell metacharacters. | `OcmBridge` runs `Command::new(program).args(args)` with no shell (`crates/mda-ocm/src/lib.rs`). `validate_ocm_args` caps at 16 args / 200 chars each, trims, rejects empty/control characters. `classify_args` fails closed: unknown commands are `Denied`; mixed commands (`rules`, `skills`, `mcp`, `worktree`) are `Allow` only for a bare command or a safe read subcommand (`SAFE_READ_SUBCOMMANDS`) whose every trailing token is in `SAFE_READ_FLAGS`, otherwise `RequiresApproval` (any other positional argument or unknown flag); read-only commands (`READ_ONLY_COMMANDS`) are `Allow` only when bare or with only `SAFE_READ_FLAGS`, any other argument => `RequiresApproval`; `secrets reveal`, `--reveal` and any `--value*` are denied even when approved. Tauri `run_ocm_command` only accepts calls from the `main` webview, mutating calls require a backend-issued single-use 16-byte random nonce valid 10 s bound to the exact arguments (`execute_ocm_command_locked`), and all invocations are serialized under a lock. | **Mitigated.** The binary path comes from `MDA_OCM_BIN`/`OCM_BIN` or `ocm` on PATH; a user-controlled environment/executable is already within the user's trust boundary. The CLI itself may interpret arguments further; only allow-listed forms are passed. |
| C2 | Revealing `ocm` secrets in output or UI/logs. | `redact_sensitive` masks JSON secret-like fields, `*KEY/TOKEN/SECRET/PASSWORD/CREDENTIAL*` assignments, `Bearer ...`, `sk-...` and GitHub token patterns; stdout/stderr are redacted in `run_with_approval`, then truncated to 6000 chars in the Tauri outcome; command previews are redacted/truncated to 160 chars (`ocm_command_preview`). `secrets reveal`/`--value` denied at classification and at command construction even with approval. | **Partially mitigated / residual:** regex redaction is best-effort and can miss arbitrary secret formats or context; `secrets exec` (approval-gated) intentionally lets the allow-listed CLI pass secrets to another tool; do not add logging of raw output. |
| C3 | OCM window profile types `/orchestrate`/`/plan` into the wrong window, leaks sensitive task text, or runs without consent. | `run_ocm_window_profile` requires the `main` webview, refuses private mode, requires Drive mode (Preview/Guide/Background never type), requires a valid last external foreground target, builds the typed command only from parsed profiles (`/orchestrate`, `/plan`) and a bounded task (`MAX_OCM_AUTOMATION_TASK_CHARS = 1000`). Task validation rejects control characters plus Unicode line/paragraph separators (`U+2028`, `U+2029`) and invisible/bidi `Cf` format ranges (`is_unsafe_task_char` in `crates/mda-ocm/src/lib.rs`, e.g. `U+200B..U+200F`, `U+202A..U+202E`, `U+2060..U+206F`, `U+FEFF`, Egyptian Hieroglyph Format Controls `U+13440..=U+13455`, bidi overrides and other explicit format code points). Before evaluating confirmation it checks the resolved target against the current excluded-apps list (`ensure_ocm_target_not_excluded`, so excluded targets fail closed before any nonce is issued) and re-checks it again immediately before typing; the type+Enter actions are re-evaluated with a fresh `SafetyGate`, and sensitive/destructive or confirm verdicts require a backend two-step nonce (16 random bytes, 5 s TTL) bound to exact command, profile and target snapshot (`evaluate_profile_confirmation`). Type+Enter run through `execute_action_sequence`, which clears takeover once and checks abort between actions; `execute_action` itself enforces exact HWND/foreground/`WindowFromPoint`/double-Esc/modifier cleanup. Command previews in messages are redacted. | **Partially mitigated / manual validation:** typed text is sent to whatever approved foreground window is active; the user must focus the OpenCode window and ensure the target is not a sensitive app. Task text becomes an OpenCode prompt with OpenCode's own permissions (the app does not sandbox OpenCode). Real Drive behavior requires manual validation. |
| C4 | Project launcher command injection or launching an attacker-controlled path. | `launch_ocm_project` requires main webview, refuses private mode, resolves the path through `resolve_project_dir`/`validate_project_dir_raw` in `mda-ocm` (rejects control chars, empty, >1024 chars, relative paths and UNC `\\`/`//` prefixes, requires existing directory, canonicalizes), strips the Windows verbatim prefix from canonical drive-letter paths (`\\?\C:\...` -> `C:\...`), rejects `\\?\UNC\...` and `\\?\Volume{...}`/other device forms, and re-validates that the resolved path is a local absolute non-UNC path before returning; it spawns via `Command::new(program).current_dir(dir)` with no shell. Program comes from `MDA_OPENCODE_BIN` or `opencode` on PATH. | **Partially mitigated:** environment override controls the launched executable (within local user trust); the spawned OpenCode process runs with the user's full permissions and is not sandboxed. |
| C5 | Treating the OCM two-step nonce as an OS sandbox. | The nonce is a UI/consent barrier enforced in the app backend (single-use, TTL, bound args/command/profile/target, main-window-only commands). | **Accepted residual:** local malicious code running as the same user can run `ocm`/PowerShell/Node directly or interfere with the app; explicitly documented as a consent barrier, not an OS sandbox. |
| C6 | Self-install (`npm install -g`) or native `opencode run` runs an unintended/attacker-controlled command, leaks the MCP bearer token, spawns a persistent process tree, or ignores cancel/private/global stop. | `install_opencode_runtime` and `run_opencode_native` call `ensure_main_webview`, refuse private mode, and spawn without a shell (`crates/mda-ocm` resolves npm/opencode/ocm via env/PATH/npm prefix). Install runs exactly `npm install -g @opencode/cli@2.5.1 opencode-master@0.12.0` with pinned versions, requires a backend single-use 10 s nonce, is single-flight, bounded (5 min timeout, 256 KiB capture / 12,000 chars, redacted), cancels on global stop/private mode and disarms the token on private mode/global stop. Native run spawns `opencode run <prompt>` (never `--auto`/`--yolo`), validates project dir/profile/task, sends opt-in screen context (default OFF; bounded/redacted ≤1200 chars, omitted in private mode/excluded foreground), auto-starts loopback MCP (`ensure_mcp_server_running`) and merges `mcp.multidive` into `OPENCODE_CONFIG_CONTENT` while keeping the bearer token only in the child env (never argv/logs/output), fails open if MCP fails and stops only an auto-started server via RAII guard; private mode is rechecked before registration/spawn; single-flight/cancel/global stop/private/exit; 120 s timeout. Child process trees are attached to a Windows Job Object (`ProcessTreeGuard`, `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`; also used for npm install/version probes and `whisper-server.exe`) so timeout/cancel/drop kills descendants. | **Partially mitigated / manual validation:** the installed npm packages and `opencode` are third-party code running with the user's full permissions and are not sandboxed; npm registry supply-chain trust applies to the pinned versions (`@opencode/cli@2.5.1`, `opencode-master@0.12.0`); child stdout/stderr are bounded and redacted best-effort; real npm/opencode runs and Job Object teardown require manual Windows validation. |

### D. Input hooks, global stop and user takeover

| # | Threat / attack scenario | Implemented mitigations (evidence) | Residual risk / status |
| --- | --- | --- | --- |
| D1 | Low-level hooks act as a keylogger, suppress user input, or block the Windows hook chain. | `crates/mda-win/src/hooks.rs` registers `WH_KEYBOARD_LL`/`WH_MOUSE_LL` as **observe-only**: every proc path ends in `CallNextHookEx(None, code, wparam, lparam)` and returns its result, wrapped in `catch_unwind`; no key text or mouse coordinates are stored/logged, only a `DoubleEscapeTracker` (600 ms window, ignores keyboard auto-repeat while Escape is held and requires key-up/re-press) and a global `AtomicBool` takeover flag. Injected events (direct and lower-integrity `LLKHF_INJECTED`/`LLKHF_LOWER_IL_INJECTED`, `LLMHF_INJECTED`/`LLMHF_LOWER_IL_INJECTED`) are ignored so the app's own Drive actions do not trigger takeover. Hook registration and teardown are serialized with a registration mutex (`REGISTRATION_LOCK`); each registration gets a unique owner id/generation and a per-registration thread liveness flag, so a stale guard cannot clear a newer registration's state or post `WM_QUIT` to a dead/reused thread id. Double-Esc signals go through a bounded single-slot `mpsc::sync_channel(1)` `try_send` to a dedicated `mda-input-hook-worker` thread, so the hook proc does not run user callbacks or block. `InputHookGuard::drop` unhooks both and tears down/joins the worker; Tauri tears down the hook and hotkey guards explicitly on `tauri::RunEvent::Exit`. `hooks_ready` is set only if the guard was actually stored in app state (a poisoned mutex fails closed with a hooks error). Registration failure is non-fatal and surfaced in `AppInfo`/onboarding status (`hooks_ready`, `hooks_detail`). | **Partially mitigated / manual validation:** automated tests cover only the pure tracker/flags/guard semantics; real hook installation, callback timing, system/anti-cheat/EDR interaction and elevated-window input must be validated manually. Low-level hooks are global to the desktop while installed; they cannot prevent another same-user process from injecting input. |
| D2 | Global stop hotkey/tray fails or injects input. | `Ctrl+Alt+Q` uses `RegisterHotKey` on a dedicated message-loop thread (`crates/mda-win/src/hotkey.rs`); failure is non-fatal and reported via `global_hotkey`. Tray menu, hotkey and the HUD's `hud_stop` command (label-checked `hud`/`main`) call `trigger_global_stop`, which cancels active dry-run, stops perception, clears overlay, hard-cancels any active voice capture (suppressing its transcript) and emits `app://global-stop`; it never injects input (`src-tauri/src/lib.rs`). Closing the main window hides to tray instead of quitting, keeping the agent/hooks alive until tray Quit. | **Mitigated with residual:** close-to-tray means the process (hooks, hotkey, MCP server, voice state) keeps running after the main window is hidden; users must use tray Quit to terminate. Manual validation required. |
| D3 | Floating HUD spoofs/confirms actions, leaks sensitive state, or intercepts Drive clicks. (UI single-screen no-scroll/settings-modal ergonomics are not a security boundary.) | The HUD is a projection of existing `AppState`/`last_plan`/phase (`derive_hud_state`) with no second engine, polling or capture; it never confirms sensitive/destructive actions (every step still requires explicit UI approval) and carries no nonces, `clientToken` or secrets; text is redacted (`redact_sensitive`) and truncated (≤140 detail / ≤120 goal); progress counts executable work only. It is hidden in private mode and during opt-in plan capture (including resetting stale terminal overrides on private-mode toggles and clearing the pending-confirmation override on mode change; idle global stop does not pop the HUD), non-focusable (`set_focusable(false)`, never `set_focus`), and click-through (`set_ignore_cursor_events(true)`) while `executing` so Drive clicks pass to the target. The frontend uses `textContent` only and discards out-of-order states by `updatedAtMs`; capability `default` grants only `core:default`. | **Low / partially mitigated:** the HUD is non-focusable, so its buttons are mouse-only (keyboard users use the main window/tray/`Ctrl+Alt+Q`); terminal HUD states stay visible until the next plan/stop/private mode; not all legacy custom commands are webview-label-gated (pre-existing); real HUD visibility, transparency, click-through and Drive interaction require manual Windows desktop validation. |

### E. Credentials, privacy, persistence, IPC and platform gaps

| # | Threat / attack scenario | Implemented mitigations (evidence) | Residual risk / status |
| --- | --- | --- | --- |
| E1 | DeepSeek or STT API key theft via UI responses, logs, errors, repo or weak storage. | DeepSeek key resolution prefers `DEEPSEEK_API_KEY` (env), else falls back to `WindowsSecretStore` (Windows Credential Manager target `MultiDiveAI/DeepSeekApiKey`) via `resolve_deepseek_config`. STT key resolution prefers `STT_API_KEY`, then `OPENAI_API_KEY`/`ELEVENLABS_API_KEY` for the selected provider, else `WindowsSecretStore` target `MultiDiveAI/SttApiKey` (`SecretKind::SttApiKey`) via `resolve_voice_stt_config`. `validate_api_key`/`validate_stt_api_key` trim and bound (8–512 chars), reject whitespace/control characters (`crates/mda-win/src/secret.rs`, `crates/mda-provider/src/stt.rs`). `save_deepseek_api_key`/`clear_deepseek_api_key`/`get_secret_status` and `save_stt_api_key`/`clear_stt_api_key`/`get_voice_status` never return or log key values; only presence/source (`env`/`store`/`missing`) is exposed (`secret_status`, `VoiceStatus`). `SttConfig`'s `Debug` redacts the key; provider/voice errors are sanitized/truncated (`sanitize_error_text` in `crates/mda-provider/src/client.rs` and `sanitize_voice_error` in `src-tauri/src/lib.rs`: literal key, `Bearer ...`, `xi-api-key`, `Authorization`, `sk-...`, GitHub tokens redacted, truncated) and request URLs enforce HTTPS for remote hosts, HTTP only for loopback, redirects disabled. `.env`/`.env.*` are gitignored (except `.env.example`). | **Mitigated.** Credential Manager protection depends on the Windows user profile/OS security; malware running as the same user with credential-dumping capability is out of scope. OS/provider error strings can still contain local paths/usernames (no keys expected). |
| E2 | Privacy leakage: private mode bypass, excluded app captured/controlled, frames/audio persisted/cached, private mode assumed persistent. | `privacy.private_mode` blocks planning/capture/perception/UIA/overlay/execution/voice capture, cancels active dry-run, stops perception, hard-cancels voice capture, clears the last voice transcript, and clears target/caches/last plan (`set_private_mode` and guards across commands); MCP `screenshot_impl`, OCM automation/launcher and voice commands also check private mode. The floating HUD is hidden in private mode (derived state is `idle` with `privateMode=true`, no goal/plan, and overrides are discarded) and is also hidden during opt-in plan capture. `excluded_processes` normalization: lowercase executable names, no paths, max 64 entries / 80 chars, deduped by stem; matching foreground processes are not tracked as targets and clear target/caches/overlay; unobservable process names are not treated as excluded. Supplementary guards narrow the window: `get_latest_frame` is private-gated; the perception callback suppresses storing/emitting frames when private mode or an excluded foreground app is active; preview and MCP screenshot re-check privacy/exclusion immediately before capture (TOCTOU narrowed, not eliminated); `observe`/`status` redact target/plan/perception under private mode or excluded foreground; voice capture rechecks private mode and excluded foreground every ~500 ms during listening and cancels/discards audio without transcribing. Frames/screenshots/microphone audio remain in memory only; no frame cache and no audio recording; overlay carries no frames/persistence and is click-through/non-activating; permission onboarding does not grant OS permissions itself. `run_ocm_window_profile` checks the resolved target against the current excluded-apps list before `evaluate_profile_confirmation` (excluded targets fail closed before any confirmation nonce is issued) and re-checks it immediately before typing (`ensure_ocm_target_not_excluded`). | **Partially mitigated / accepted residual:** private mode is intentionally **not persisted**, so restarting the app starts out of private mode; the settings file is plain JSON writable by the same user, so local tampering with `excluded_processes`/`auto_replan` is possible; excluded-app matching relies on process names exposed by Windows; a foreground change between the final privacy/exclusion check and the capture call remains a residual TOCTOU window; an in-flight STT request cannot be interrupted on cancel/exit (its result is discarded). |
| E3 | Persistence leaks or tampering. | `PersistedSettings` contains only `excluded_processes`, `auto_replan`, `onboarding_completed`, `permissions` (`allowed_monitor`/`allowed_targets`, normalized/bounded: max 32 targets, title ≤200 chars, monitor id ≤120 chars) and `voice` (`mode:"api"|"offline"`, `offline_model`, `partial_enabled`); loaded paths validate/drop invalid exclusions and leniently normalize permissions/voice; private mode, secrets, audio and transcripts are never persisted (`load_settings_from_path`/`save_settings_to_path` in `src-tauri/src/lib.rs`; voice state is memory-only with a 4000-char transcript cap). `auto_replan` only schedules the next dry-run after a step is explicitly executed; cycles never bypass per-step approval. Permission/voice setting changes persist and permission changes clear cached target/caches/overlay. | **Mitigated with local-tampering residual:** same-user processes can modify the settings file (including widening `permissions` or changing excluded apps/voice mode); no integrity/signature on settings, but settings cannot grant execution approval, bypass private mode or confirm sensitive/destructive steps. |
| E4 | WebView/IPC compromise or misuse (XSS, compromised dependency, overlay/HUD calling IPC). | Local bundled assets only; CSP in `src-tauri/tauri.conf.json` restricts scripts to `'self'` and blocks remote/object content; Tauri capability `src-tauri/capabilities/default.json` grants only `core:default` to `main`, `overlay` and `hud` (CSP unchanged). Sensitive commands enforce the `main` webview label via `ensure_main_webview` (MCP start/stop/status/preset, OCM automation/launcher/self-install/native runner, `list_agent_targets`/`set_agent_permissions`, `get_opencode_runtime_status`, `get_onboarding_status`/`set_onboarding_completed`, and all voice commands `get_voice_status`/`save_stt_api_key`/`clear_stt_api_key`/`start_voice_capture`/`stop_voice_capture`/`get_voice_settings`/`set_voice_settings`/`download_voice_model`) or an explicit label check (`run_ocm_command`); `hud_stop`/`hud_show_main` enforce `hud` or `main` (`ensure_hud_or_main_webview`), while `get_hud_state` is read-only. Voice events (`voice://state`, `voice://level`, `voice://transcript`, `voice://model-progress`) are delivered only to `main` via `emit_to`. Overlay is click-through/non-focusable and only renders annotations; HUD is non-focusable, click-through while `executing`, renders sanitized derived state via `textContent` only; `localStorage["multidive.sidebarCollapsed"]` and `localStorage["multidive.theme"]` are UI-only preferences (theme defaults to light unless stored value is exactly `"dark"`). | **Partially mitigated:** not every IPC command checks the calling webview label (e.g. plan/execution capture/UIA/key commands are exposed through `invoke_handler` — pre-existing); a script-injection vulnerability in the local frontend or a compromised WebView2 would have the app's user-level privileges. Keep frontend dependencies minimal/audited and never render model/CLI output or transcripts as HTML. |
| E5 | Supply-chain compromise or vulnerable dependency. | Dependencies are constrained in `Cargo.toml`/`Cargo.lock` and `package-lock.json`; `deny.toml` configures cargo-deny: yanked advisories denied, vulnerability/unsound/notice advisories are errors in the current schema, permissive licenses allow-listed (`IJG` for `jpeg-encoder` and `CDLA-Permissive-2.0` for `webpki-roots` included), wildcard requirements denied (all internal workspace members declare `publish = false`, so `allow-wildcard-paths = true` exempts only their path-only internal deps while external wildcards stay denied), multiple versions warned, unknown registries/git sources denied with crates.io allow-listed. Clean-room rules require permissive licenses and `cargo deny` before adding deps (`docs/CLEAN-ROOM.md`). | **Partially mitigated / verified for the current lockfile:** locally on 2026-12-16, cargo-deny 0.22.3 `cargo deny check` passed exit 0 (advisories ok, bans ok, licenses ok, sources ok; warnings may remain for duplicate versions/unmatched license allowances) and cargo-audit 0.23.0 `cargo audit` reported 0 vulnerabilities across 426 scanned crate dependencies; both now run in `.github/workflows/ci.yml` (requires network/advisory DB, so CI must be watched per commit). `npm audit` was not run. |
| E6 | Unsigned build/installer or updater tampering. | Tauri bundle targets NSIS (per-user) and MSI (`src-tauri/tauri.conf.json`); `docs/ROADMAP.md` Phase 5 keeps Authenticode signing and signed updater unchecked. | **Not implemented (residual):** no code signing and no signed updater yet; users cannot cryptographically distinguish a tampered installer/binary. No auto-update channel exists yet, so there is no update-channel verification gap to exploit, but distribution integrity relies on the download source. |
| E7 | Local malicious process / same-user attacker invokes external tools, injects input, manipulates app state or config. | The app runs at normal user integrity and does not attempt to be a sandbox; OCM two-step nonces and MCP bearer tokens protect the app's own interfaces; MCP bind loopback and token; hooks observe-only; user confirmation gates desktop actions. | **Accepted residual:** same-user malware can run Node/PowerShell/`ocm`/`opencode`, read/write user files, inject synthetic input (marked injected), attempt memory scraping/token theft, or tamper with settings. Custom OCM token confirmation is a UX/consent barrier, not an OS sandbox. |
| E9 | Offline Whisper download/extraction/local engine surface: malicious URL/content, path traversal, oversized files, orphaned server, audio persistence. | `crates/mda-provider/src/download.rs` accepts only HTTPS remote (loopback HTTP for tests), rejects query/fragment/userinfo/whitespace, redirects(5) only for fixed pinned constants (whisper.cpp `b5907/whisper-bin-x64.zip`, HuggingFace GGML models with exact expected byte sizes 59,707,625 / 190,085,487 / 574,041,195), enforces connect/read/write timeouts, 64 KiB chunks, size caps, writes `<file>.part` and atomically renames only after full validation, cleans up on failure/cancel and sanitizes errors. The engine zip is extracted with Windows `tar.exe -xf` (no shell, System32/PATH) into the local `voice/engine` directory, the zip is deleted after extraction and `Release/whisper-server.exe` is located; download is single-flight and cancelable via global stop/private mode, and progress events (`voice://model-progress`, throttled ~200 ms) are main-only. The local engine runs loopback-only `127.0.0.1` with an ephemeral port, `-l pt -nt -t <=4`, single-flight, readiness poll ≤20 s, drained stdout/bounded 4 KiB stderr tail, cached per model and stopped on mode/model change, private mode, download start, exit and via `ProcessTreeGuard` job kill. `transcribe_local_whisper` posts in-memory multipart WAV (`response_format=json`, `temperature=0.0`) to `/inference` with redirects off, timeouts/caps, 4000-char cap, sanitized errors and zeroized buffers; audio is never written to disk. | **Partially mitigated / manual validation:** engine/models are third-party artifacts fetched from fixed HTTPS origins (GitHub/HuggingFace TLS trust applies), not sandboxed when executed; `whisper-server.exe` listens on loopback while active (bearer-less local API, bounded lifetime); real downloads, extraction, engine startup and transcription on Windows remain manual validation. |
| E8 | Voice/audio privacy surface: microphone capture, STT provider upload/offline local transcription, transcript/partial exposure, cancellation gaps. | **Capture:** `crates/mda-win/src/audio.rs` `WasapiCapture` captures the default console capture endpoint in shared mode (`eCapture`/`eConsole`), converts float32/PCM16/`WAVE_FORMAT_EXTENSIBLE` to 16 kHz mono `i16` through a stateful streaming resampler, validates the mix format (`nBlockAlign`/`nAvgBytesPerSec`, checked packet byte length), and is an `Unsupported` stub off Windows. Audio samples and the encoded WAV buffer stay in memory only (zeroized after use; never written to disk, cached or persisted); capture runs on a single-flight thread `mda-voice-capture` bounded to 30 s with a pure VAD (threshold 12, min speech 250 ms, silence 1200 ms, no-speech 15 s) and a drop guard that clears ownership on panic. **Upload/local:** `crates/mda-provider/src/stt.rs` `transcribe` sends the WAV as multipart to OpenAI (`https://api.openai.com/v1/audio/transcriptions`, `whisper-1`, `Authorization: Bearer`) or ElevenLabs (`https://api.elevenlabs.io/v1/speech-to-text`, `scribe_v1`, `xi-api-key`) or, in offline mode, `transcribe_local_whisper` sends it to loopback `http://127.0.0.1:<port>/inference` in memory; provider via `MDA_STT_PROVIDER`, optional `STT_API_URL`/`STT_MODEL`; URL policy HTTPS remote / loopback-only HTTP, rejects userinfo/query/fragment, redirects disabled, 10 s connect / 30 s total timeout, 4 MiB request cap, 512 KiB response cap, 4 KiB error body cap; errors sanitized/truncated; multipart and WAV buffers zeroized; empty transcript rejected, transcript capped at 4000 chars. **Key storage:** precedence `STT_API_KEY` → `OPENAI_API_KEY`/`ELEVENLABS_API_KEY` → Windows Credential Manager target `MultiDiveAI/SttApiKey` (validated 8–512 chars, no whitespace/control, never echoed/logged; `Debug` redacts). **IPC/events:** all voice commands call `ensure_main_webview`; `voice://state`, `voice://level` (~60 ms throttle), `voice://transcript` and `voice://model-progress` (~200 ms) are emitted only to `main` via `emit_to`. **Privacy/cancellation:** private mode blocks start and clears the last transcript; private mode/global stop hard-cancel the capture, clear state and suppress any transcript; the worker checks cancel/private before and after starting the microphone and rechecks private mode/excluded foreground every ~500 ms during capture, cancelling and discarding audio without transcription when matched; `lastTranscript` is cleared on new capture; app exit detaches an in-flight processing worker (`shutdown_should_join`/`take_voice_capture_for_shutdown`) so quitting does not block on STT and the result is discarded; the frontend ignores voice events in private mode, clears transcript/UI on private mode and hides stale `lastTranscript` while listening/processing. The final transcript fills the prompt input and invokes the existing `runPlan()` dry-run flow only when not in private mode/busy; planning never executes and approvals still require the UI. | **Partially mitigated / manual validation required:** the configured STT provider receives the recorded audio over HTTPS (or loopback HTTP if the user overrides `STT_API_URL`), so the user must trust that provider; an in-flight STT request cannot be interrupted on cancel/exit — the worker is detached and the late result discarded; the transcript appears in the prompt input/UI (screen-sharing risk) and is sent to DeepSeek when a dry-run plan is generated; real WASAPI capture, real STT provider upload, offline local download/transcription, privacy/excluded transitions during listening/processing, exit during transcription and main-only event delivery still require manual Windows desktop validation. |
| E10 | Agent permissions bypass: allowed target/monitor not enforced, private/excluded overridden by an allow rule, or observation/capture paths leaking non-permitted windows. | `AgentPermissions` is stored in `settings.json` and validated strictly on `set_agent_permissions` (case-insensitive process/title normalization, max 32 targets, title ≤200, monitor id ≤120; invalid input rejected) and leniently on load. `ensure_target_permitted` always checks private mode and excluded apps first, then `allowed_monitor` (stable monitor device ids via `WindowsCapture::list_monitors`/`permissions_allow_monitor`) and `allowed_targets` (`permissions_allow_target`, process or process+title match) and is applied to every target-based path: planning (`run_dry_run_plan` target/monitor resolution), execution (`execute_plan_step`), MCP `observe` (observation blocked unless targets verify as permitted, fail-closed when no target can be verified) and `screenshot`, UIA snapshot, capture preview, continuous perception frames (monitor id + target re-check), OCM window profile and native screen context. `apply_allowed_monitor` defaults captures/perception to the allowed monitor and rejects mismatched monitor requests; `allowed_targets` non-empty fails closed when no current/last valid target exists. Permission changes clear target/caches/overlay/target list state. `list_agent_targets` refuses private mode and lists bounded visible windows (max 64 / 512 scanned, titles sanitized/truncated, id `win:<pid>:<hwnd-hex>`). | **Mitigated with residual:** permissions are a user-intent filter, not an OS sandbox; same-user malware can edit `settings.json` to widen them or bypass the app; the list is a snapshot (TOCTOU between listing and enforcement is bounded by backend revalidation per operation); stable monitor ids depend on the OS device id and may change across display reconfigurations, requiring re-selection. |

## Verification and evidence

### Automated tests (pure / no real OS side effects)

The repository's automated test suite is intentionally pure; automated tests
must not inject real `SendInput`, install real OS hooks/hotkeys, write real OS
credentials or drive real UIA actions (`AGENTS.md`; test modules in the files
below):

- `crates/mda-safety/src/lib.rs`: preview-mode holds, destructive command
  blocking, sensitive text/hotkeys confirmation, custom sensitive terms.
- `crates/mda-session/src/tests.rs`: dry-run loop bounds, parser/transport
  behavior, never executes actions.
- `crates/mda-provider/src/client.rs` and `client_async.rs`: loopback TCP mock
  server tests for URL policy (HTTPS/loopback-only HTTP), disabled redirects,
  2 MiB/1 MiB bounds, 60 s/deadline behavior, cancellation (~25 ms poll),
  sanitized error text (key/`Bearer`/`sk-`/GitHub token redaction), streaming parser.
- `crates/mda-provider/src/stt.rs`: pure config resolution (provider, env/key
  precedence, stored-key fallback, URL/model overrides), key validation without echo
  and redacted `Debug`, URL policy (HTTPS remote / loopback HTTP, userinfo/query/
  fragment rejection), multipart framing for OpenAI/ElevenLabs and local whisper.cpp,
  transcript parsing/empty rejection/4000-char cap, and loopback TCP mock server tests
  for both cloud providers and the local `/inference` endpoint, sanitized HTTP error
  bodies without key echo and 512 KiB response cap (no real provider/local engine calls).
- `crates/mda-provider/src/download.rs`: URL policy (HTTPS or loopback HTTP, rejects
  query/fragment/userinfo/whitespace), fixed pinned URLs/sizes, exact-size validation,
  `.part` atomic rename/cleanup, cancellation and chunked progress with loopback TCP
  mock servers (no real GitHub/HuggingFace downloads).
- `crates/mda-ocm/src/lib.rs` (program resolution): env/PATH/npm-prefix program
  resolution with cache invalidation and pinned install specs/native prompt helpers.
- `crates/mda-win/src/process_tree.rs` / `windows_list.rs`: pure title sanitization,
  browser process detection, bounded listing/sorting and Job Object guard fallback
  behavior (no real child process killed in unit tests).
- `crates/mda-win/src/audio.rs`: pure WAV PCM16 header/samples, RMS 0–100, stereo
  downmix, linear and stateful streaming resampler phase/length/continuity,
  float32/PCM16/`WAVE_FORMAT_EXTENSIBLE` format classification, `nBlockAlign`/
  `nAvgBytesPerSec`/zero-field validation and packet conversion to 16 kHz mono
  (non-Windows `Unsupported` stub; no real microphone capture in tests).
- `crates/mda-mcp/src/handler.rs`: tool schemas, `deny_unknown_fields`, `act`
  rejects `confirm_risk`/`confirmation_token`/extra fields, argument bounds.
- `crates/mda-mcp/src/http.rs`: token validation, auth rejections without
  token echo, duplicate/missing/invalid headers, body/header caps, bad
  path/method/JSON, partial reads, slow-trickle absolute deadline, concurrent
  request handling while a backend call is blocked, connection-limit 503,
  worker panic isolation, prompt shutdown on drop, no CORS/token in responses.
- `crates/mda-mcp/src/stdio.rs`: request/notification/parse-error handling,
  invalid UTF-8, oversized line rejection.
- `crates/mda-ocm/src/lib.rs`: allow-list/approval/denial classification
  (`secrets reveal`/`--value` denied; mixed/read-only commands fail closed on
  non-read positional/flag tokens), shell-free command construction,
  redaction of keys/tokens/env/JSON fields, loopback URL and token validation
  (no echo), preset JSON structural redaction, OCM profile/task/project-dir
  validation (verbatim prefix stripping and device-path rejection).
- `crates/mda-win/src/hooks.rs`: pure `DoubleEscapeTracker`, injected
  direct/lower-integrity flag checks, takeover flag roundtrip, stale-owner
  ownership and thread-liveness semantics, off-Windows registration error (no
  real hooks installed).
- `crates/mda-win/src/input.rs` / `uia.rs`: pure coordinate/key/hotkey mapping,
  target binding (handle+PID+bounds), rejection of invalid targets/actions
  before injection/COM, snapshot limits and password hiding, foreground
  observation never returns own process (no real `SendInput`/UIA actions).
- `crates/mda-win/src/secret.rs` / `hotkey.rs`: key validation/target mapping
  and hotkey label only (no real credential write or hotkey registration).
- `crates/mda-win/tests/pipeline_fixture.rs`: 5 deterministic synthetic-BGRA
  fixture tests (change gate, JPEG bounds/determinism, frame ring, latency
  window summary/eviction) — no real screen capture.
- `src-tauri/src/lib.rs` tests: settings roundtrip/invalid exclusions,
  exclusions match/normalization, mode/phase serialization, two-step nonce
  issuance/expiry/one-time rules, plan token/monitor/target binding, client
  token sanitization/fail-closed generation, cycle history bounds/gating, OCM
  command approval, OCM profile confirmation binding/expiry and pre-typing
  exclusion re-check, MCP `act` refusing MCP-origin plans and pending nonce
  matching, redacted `Debug` for nonce-bearing outcomes, redaction in previews,
  HUD pure derivation (idle/planning/executing/awaiting/completed/error/
  stopped, private mode hiding, executable-only progress, text redaction/limits,
  camelCase contract, top-right 24px positioning, visibility/click-through
  predicates, override clearing on private-mode toggles/mode changes and idle
  global stop), and pure voice tests (VAD speech/silence/no-speech/max-duration,
  level emit and privacy recheck throttles, error sanitization incl. GitHub
  tokens, shutdown join/detach decision and active takeover, panic cleanup guard,
  capture preflight blocking private/excluded/duplicate, STT status/config error
  reporting, snapshot privacy detail, camelCase `VoiceStatus`/event contracts),
  permissions normalization/matching/monitor selection/observation gates and settings
  persistence (lenient/strict), offline voice settings/readiness/model specs/whisper
  args/partial worker gating/snapshot caps/progress throttle, OCM install two-step nonce
  and pinned args, runtime status, native prompt/screen-context redaction/omission and
  `OPENCODE_CONFIG_CONTENT` merge/env-only token handling and auto-started MCP guard.

### Manual validation checklist (required before claiming coverage)

- [ ] Real `WH_KEYBOARD_LL`/`WH_MOUSE_LL` hook registration on Windows 10 and
  Windows 11: observe-only input passes through untouched, double-Esc triggers
  global stop, physical input during Drive/OCM profile aborts, injected events
  from Drive/Background do not trigger takeover, hook teardown/unhook works.
- [ ] Real Drive `SendInput`: foreground activation failure paths, exact
  HWND/`WindowFromPoint` guards, focus takeover abort, double-Esc (600 ms),
  modifier cleanup, typing Unicode/hotkeys, multi-monitor/DPI coordinate
  mapping, elevated target refusal (UIPI), password-field protection.
- [ ] Real Background UIA actions on representative apps (buttons, toggles,
  selection, expand/collapse, scroll, Wait) and rejection of password,
  disabled, offscreen and cross-process elements; snapshot limits/hiding.
- [ ] Local MCP end-to-end with a real MCP client: 401 without/with wrong
  token, 413/400 malformed inputs, 5 s slow-client cutoff, 8-connection
  limit/503 and prompt stop while a backend call is in flight, `observe`/
  `status`/`run_goal` (dry-run), `act` refusal for sensitive step with no
  nonce exposed, private mode blocking, loopback-only bind, token absent from
  status/errors, preset redacted by default with full `config_json` only after
  explicit reveal, main-window start/stop/status.
- [ ] OCM window profile on a real OpenCode window in Drive mode: `/plan` and
  `/orchestrate` typing/Enter, sensitive task text two-step confirmation,
  wrong/unfocused target rejection, OCM `secrets reveal`/`--value` denial and
  redaction with the real CLI, project launcher.
- [ ] OCM/OpenCode self-install and native runner on a real Windows desktop with npm
  and OpenCode installed: runtime status probes, two-step install confirmation
  (`@opencode/cli@2.5.1`/`opencode-master@0.12.0`) with cancel/private blocking,
  `opencode run` project/task/opt-in screen context (omitted in private/excluded),
  MCP auto-start/stop with `OPENCODE_CONFIG_CONTENT`, 120 s timeout and Job Object
  process-tree kill.
- [ ] Agent permissions on Windows: allowed monitor + allowed process/window matching,
  enforcement in plan/execution/MCP observe+screenshot/UIA/preview/perception/OCM/native
  context, private mode/excluded precedence and clearing of caches on permission change.
- [ ] Offline Whisper on Windows: pinned engine/model download/progress/cancel,
  `tar.exe` extraction and zip cleanup, exact-size/`.part` atomic rename, loopback
  `whisper-server.exe` lifecycle/timeout/cancel, in-memory transcription, partial live
  transcription events and privacy/private-mode transitions; no audio written to disk.
- [ ] Private mode and excluded-app behavior across capture, perception, UIA,
  overlay, planning, MCP, OCM automation and execution; restart resets private
  mode as documented; settings file contents contain no secrets.
- [ ] Real floating HUD on Windows 10/11: transparent 480×88 window at top-right
  of the primary monitor (24px margin), hidden at idle/private mode/opt-in capture,
  non-focusable (no focus stealing), click-through while `executing` so Drive clicks
  reach the target, interactive between steps, mouse-only Stop/Expand buttons,
  terminal states persisting until next plan/stop/private mode, and no HUD frame in
  the DeepSeek screenshot.
- [ ] Real voice on Windows 10/11: real WASAPI microphone capture (default capture
  endpoint, float32/PCM16/extensible formats), level meter/timer, soft stop and VAD
  auto-stop, no audio file written; real STT provider upload/transcription for
  OpenAI and ElevenLabs (or a local loopback gateway via `STT_API_URL`), save/clear
  key in Windows Credential Manager (`MultiDiveAI/SttApiKey`), key never echoed;
  private-mode toggle and global stop during listening and during processing
  (transcript suppressed/discarded), excluded foreground app switch during capture
  (cancels without transcription), exit during transcription (does not block, result
  discarded), and voice events delivered only to the `main` window.
- [ ] Windows 10 + Windows 11 installer/run beta (NSIS/MSI per-user), tray
  behavior/close-to-tray, `Ctrl+Alt+Q`, onboarding and credential-manager key
  save/clear.
- [ ] Authenticode signing and signed updater verification (once implemented).

### Explicitly not covered

- No automated test exercises real `SendInput`, real UI Automation patterns,
  real low-level hooks/hotkeys, real Windows Credential Manager writes, real HUD
  visibility/click-through/transparency/Drive interaction, real microphone/WASAPI
  capture, a real STT provider upload/transcription, real offline Whisper
  downloads/engine execution, real `npm`/`opencode` runs or the real
  DeepSeek/network API; those are manual/environment-dependent.
- Final workspace checks actually run: `cargo test --workspace` (345 passed,
  0 failed, 1 ignored — the pre-existing real-desktop capture test
  `tests::capture_command_works_on_a_real_desktop` that requires an interactive
  Windows desktop), `cargo clippy --workspace --all-targets -- -D warnings`
  and `cargo fmt --all -- --check` clean, and `npm run build` (tsc + Vite,
  emitting `dist/index.html`, `dist/hud.html` and `dist/overlay.html`) passed.
  `npm run tauri build` was verified on the earlier tree (HEAD 081c922: release
  `multidive.exe` plus NSIS 3.59 MiB and MSI 5.24 MiB; release executable smoke
  opened the main window with HUD and overlay hidden at idle) and was not re-run
  for this newest tree (pending/manual). Real HUD visibility/click-through/transparency/Drive interaction,
  real WASAPI microphone capture, real STT provider upload, real offline
  Whisper downloads/local transcription and real opencode/npm runs remain
  manual/pending. The workspace total above is 345. No dependency/lockfile
  changes were made in this tree.
- Dependency scans were run earlier on 2026-12-16 with cargo-deny 0.22.3
  (`cargo deny check`: advisories ok, bans ok, licenses ok, sources ok) and
  cargo-audit 0.23.0 (`cargo audit`: loaded 1651 advisories, scanned 426 crate
  dependencies, 0 vulnerabilities reported), and are unchanged in the current
  tree (no `Cargo.lock`/dependency changes). Both are now wired into
  `.github/workflows/ci.yml` after the Rust tests and require network access for
  the advisory database; results apply to the lockfile at that date and should be
  re-checked on each CI run. All workspace members declare `publish = false`, so
  `allow-wildcard-paths = true` exempts their path-only internal deps while
  external wildcard requirements remain denied.
- No `npm audit`, SBOM generation, fuzzing, penetration test or third-party
  security review results are claimed here.
- Not analyzed/tested: Windows 10/11 feature differences in WGC/UIA/hooks,
  elevated/secure-desktop windows, accessibility tools, anti-cheat/EDR
  interactions, multi-user/RDP sessions, macOS/Linux backends (not
  implemented), WebView2/frontend zero-days, and local same-user malware.

## Secret-handling review summary

| Secret / sensitive value | Flow and storage | Redaction / denial controls | Residual risk |
| --- | --- | --- | --- |
| DeepSeek API key | Env `DEEPSEEK_API_KEY` (priority) or Windows Credential Manager `MultiDiveAI/DeepSeekApiKey`; read into memory only for provider authorization header over HTTPS. Never returned to UI; status shows only `apiKeyPresent`/`apiKeySource`. | Validation (trim, 8–512 chars, no whitespace/control); no logging; provider error sanitizer removes literal key, `Bearer ...`, `sk-...`, GitHub tokens and truncates; remote HTTPS required, loopback HTTP only, redirects disabled; `.env*` ignored by git (except `.env.example`). | Same-user memory/credential-store access is outside the boundary; provider/OS error text may contain local paths. |
| STT provider API key | Precedence `STT_API_KEY` → `OPENAI_API_KEY`/`ELEVENLABS_API_KEY` (env) → Windows Credential Manager `MultiDiveAI/SttApiKey`; read into memory only for the STT request header (`Authorization: Bearer` for OpenAI, `xi-api-key` for ElevenLabs). Never returned to UI; `VoiceStatus` exposes only `sttConfigured`/`sttProvider`/`sttSource` (`env`/`store`/`missing`). | `validate_stt_api_key` trims/bounds 8–512 chars and rejects whitespace/control; `Debug` for `SttConfig` redacts; `save_stt_api_key`/`clear_stt_api_key`/`get_voice_status` main-window only and never echo the key; STT/provider error sanitizer redacts literal key, `Bearer`, `xi-api-key`, `Authorization`, `sk-...`, GitHub tokens and truncates; HTTPS remote / loopback-only HTTP, rejects userinfo/query/fragment, redirects disabled; multipart/WAV buffers zeroized. | Same-user memory/credential-store access is outside the boundary; the provider receives the API key and the recorded audio over its TLS connection; error strings may contain local paths. |
| Microphone audio and transcript | Audio captured by WASAPI stays in memory only, is uploaded to the configured STT provider over HTTPS (or loopback HTTP when `STT_API_URL` points to a local gateway) or posted to loopback `whisper-server.exe` in offline mode, and zeroized after use; no disk persistence or cache. Opt-in partial snapshots stay in memory (≤15 s), are zeroized and never trigger planning. The final transcript (capped at 4000 chars) is held in memory, shown in the main window (`voice://transcript` to `main` only), inserted into the prompt input, and forwarded to DeepSeek as the goal if the dry-run plan runs. | Capture is single-flight/bounded 30 s with VAD; private mode blocks start, hard-cancels and clears `lastTranscript`; global stop hard-cancels and suppresses transcript; excluded foreground rechecked every ~500 ms and cancels/discards without transcription; worker checks cancel/private before/after mic start; exit detaches a processing worker so the late result is discarded; partial worker has cancel/private/ownership checks and ignores errors; UI ignores voice events/clears transcript in private mode; browser mock never pretends to listen/configured/downloading; `textContent` only. | The configured STT provider receives the recorded audio; the local whisper engine is a third-party binary listening on loopback while active; in-flight STT requests cannot be interrupted by cancel/exit (worker detached, result discarded); transcript/partial text is visible in UI/prompt and final transcript is sent to DeepSeek when planning, with the same provider-exposure residual as other goals. |
| Offline Whisper engine/models | Third-party files downloaded from fixed pinned HTTPS URLs (GitHub/HuggingFace) into `%LOCALAPPDATA%\MultiDiveAI\voice`; no secrets. | Exact-size validation, `.part` atomic rename/cleanup, HTTPS only (loopback for tests), no query/fragment/userinfo, bounded redirects/timeouts/caps, `tar.exe` extraction without shell, main-only throttled progress, single-flight/cancel/private stop, `ProcessTreeGuard` for the local server. | Third-party artifacts are not sandboxed when run; TLS/origin trust in GitHub/HuggingFace applies; real download/extraction/engine run is manual validation. |
| MCP bearer token | Generated per server start (`getrandom` 32 bytes hex) in memory; stored in `RunningMcpServer`; used as `Authorization: Bearer` for loopback HTTP and embedded in preset `config_json`, which the main window reveals only after an explicit click. | 64-char random hex, validated (16–512 header-safe chars); constant-time comparison; duplicate auth rejected; auth failures return static `unauthorized` without echo; status exposes boolean only; no CORS; `OcmMcpPreset` Debug redacts `config_json`; `redacted_config_json` uses `Bearer ***` and is shown by default; full preset held only in a JS variable and cleared on error/server stop. | Token is a bearer capability over plain loopback HTTP; anyone obtaining it (clipboard, config file, memory, screen) can call MCP tools while server runs in non-private mode; preset JSON written into OpenCode/OCM config persists the token until server restart. |
| OCM CLI secrets/output | External `ocm` process reads its own config/secrets; `mda-ocm` runs allow-listed commands and returns redacted stdout/stderr (truncated to 6000 chars in UI outcome). | `secrets reveal`, `--reveal`, `--value*` denied even with approval; mutating `secrets exec/add/update/remove` require backend two-step nonce; output passes regex redaction (JSON fields, env assignments, Bearer, `sk-`, GitHub tokens); command previews redacted/truncated. | Regex redaction is best-effort and can miss novel formats; approved `secrets exec` intentionally passes secrets to another tool; app never sees raw values only if redaction works. |
| Plan `clientToken` and confirmation nonces | Per-plan correlation token (frontend, random non-secret backend fallback `plan-<hex>` when a plan omits it — fails closed on RNG failure, or MCP `mcp-<hex>`); confirmation nonces generated by backend with 16 random bytes (hex) in memory. | Plan token binds steps/overlay/execution to plan id; the random fallback is defense-in-depth and does not replace the safety gate (MCP still cannot confirm sensitive/destructive steps); nonces are single-use, TTL 5 s (execution/profile) or 10 s (OCM CLI), bound to sequence/action/args/profile/target, invalidated on failed attempt/mode change/new plan; MCP `act` responses strip nonce and clear pending confirmation only on matching plan/sequence/nonce; nonce-bearing outcomes redact tokens in `Debug`; OCM/automation commands require main window. | Nonces are held in memory and shown in UI responses only for the legitimate confirmation flow; same-user malware reading UI/memory is out of scope. |
| Floating HUD state | Derived in memory from existing `AppState`/`last_plan`/phase; emitted to the `hud` webview on `hud://state` (`status`, `title`, `detail`, `goal`, `planId`, step counters, `currentStep`, `progressPercent`, `pauseSupported`, `mode`, `privateMode`, `updatedAtMs`). | No nonces, `clientToken` or secrets; text passes `redact_sensitive` and is truncated (≤140 detail / ≤120 goal); hidden in private mode and during opt-in plan capture; HUD never confirms actions. | Visible on the desktop (screen sharing/shoulder surfing) with the same exposure as other UI status text; non-focusable (mouse-only buttons); terminal states persist until next plan/stop/private mode. |
| Settings file | `%APPDATA%\MultiDiveAI\settings.json` contains only `excluded_processes`, `auto_replan`, `onboarding_completed`, `permissions` (`allowed_monitor`/`allowed_targets`) and `voice` (`mode`, `offline_model`, `partial_enabled`). | Private mode, tokens and API keys are never written; invalid exclusions are dropped and permissions/voice are normalized/bounded on load; persistence failures surface as command errors. | Plain JSON writable by same user (tampering can widen permissions but cannot grant execution approval or bypass private mode); no secret content by design, but do not add secrets to `PersistedSettings`. |
| Logs and error messages | No persistent logging of secrets/frames/audio/tokens observed; errors returned to UI are user-facing command errors. | Status/detail strings expose only presence/source; provider, voice and OCM sanitizers; MCP URL/token validators never echo input; redacted previews; voice events are main-window only and transcripts use `textContent`. | Future logging/telemetry must preserve these rules; error strings from OS/CLI may include local paths/usernames and should not be shared publicly. |

Logging discipline for future changes: never log keys, bearer tokens, preset
`config_json`, frames/screenshots, microphone audio/WAV buffers, transcripts or
partial transcripts, UIA values, `OPENCODE_CONFIG_CONTENT` or full
CLI/npm/OpenCode output; keep redaction on any new output path; keep secret
values in the OS store/env, not in settings, repo files or frontend state
returned by commands. The MCP bearer token passed to a native OpenCode run lives
only in the child process environment and is never placed in argv, logs or
command previews.
