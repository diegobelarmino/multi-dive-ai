# Roadmap — MultiDive AI

Status: **Phase 0 complete; Phase 1 in progress** — real Windows capture and a persistent
change-gated loop are validated on a 1920×1080 desktop (WGC + D3D11 with GDI fallback,
1280×720 JPEG; release steady-state capture 3 ms + encode 6 ms, heartbeat emitting correctly).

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
- [ ] UI Automation cached snapshots (exclude password/values; map elements)
- [ ] Native overlay controller (transparent always-on-top window + rings/annotations)
- [ ] Dry-run loop with DeepSeek `deepseek-flash` streaming over SSE (HTTP + streaming request path)
- [ ] Windows fixture integration tests + continuous latency instrumentation

## Phase 2 — Live control & safety
- [ ] SendInput driver with target tagging, pacing, modifier guards, held-key release
- [ ] Keyboard/mouse low-level hooks: double-Esc stop, user takeover
- [ ] Background UIA patterns (invoke/toggle/selection/value) with target revalidation
- [ ] Confirmation UI (preview target, Allow once/Cancel), Preview/Guide/Background/Drive modes
- [ ] Permission onboarding + app exclusion/private-window mode

## Phase 3 — Voice & realtime
- [ ] WASAPI capture + VAD + partial transcripts
- [ ] STT: Windows speech / local optional model + DeepSeek ASR fallback
- [ ] TTS: local/Windows optional + barge-in/ducking
- [ ] Start acting on partial transcript; interrupt with voice/user input

## Phase 4 — opencode-master integration
- [x] `mda-ocm` allow-list, shell-free execution, redacted output, `secrets reveal` denial
- [ ] Confirmation flow for mutating OCM commands (`secrets exec`, `rules add`, `skills enable`, …)
- [ ] OpenCode/OCM window automation profile (`/orchestrate`, `/plan`, project launcher)
- [ ] Bidirectional MCP server (`observe`, `screenshot`, `act`, `run_goal`, `status`, `stop`)
- [ ] OCM preset/command to connect to MultiDive MCP

## Phase 5 — Packaging & hardening
- [x] Tauri Windows bundle NSIS/MSI + generated app icons
- [ ] Authenticode signing + signed updater
- [ ] `cargo deny`/`cargo audit`, threat model, secret-handling review
- [ ] Budgets: installer size, idle memory, first-action latency, capture CPU
- [ ] Beta on Windows 11 + Windows 10

## Later — macOS & Linux port
- [ ] macOS: ScreenCaptureKit, CGEvent/AX, CoreAudio, Keychain, permissions/notarization
- [ ] Linux: PipeWire portal (Wayland) / X11 capture, XTest/AT-SPI, PulseAudio, libsecret, AppImage/deb
- [ ] Shared Tauri frontend and core crates reused unchanged behind `mda-platform` traits
