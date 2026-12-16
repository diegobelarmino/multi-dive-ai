# Roadmap — MultiDive AI

Status: **Phase 0 + 1 (foundation)** complete in this initial repository.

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
- [ ] `mda-win`: Windows Graphics Capture + D3D11 staging + WIC JPEG; fallback PrintWindow/GDI
- [ ] Change-gated frame ring + latest-frame-wins stream
- [ ] UI Automation cached snapshots (exclude password/values; map elements)
- [ ] Overlay transparent always-on-top window + comment rings/annotations
- [ ] Dry-run loop with DeepSeek `deepseek-flash` streaming over SSE
- [ ] Windows fixture integration tests + latency instrumentation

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
- [ ] Complete `mda-ocm` runtime bridge (process spawning, redacted output, allow-list checks)
- [ ] OpenCode/OCM window automation profile (`/orchestrate`, `/plan`, project launcher)
- [ ] Bidirectional MCP server (`observe`, `screenshot`, `act`, `run_goal`, `status`, `stop`)
- [ ] OCM preset/command to connect to MultiDive MCP

## Phase 5 — Packaging & hardening
- [ ] Tauri Windows bundle NSIS/MSI, icons, Authenticode signing, updater
- [ ] `cargo deny`/`cargo audit`, threat model, secret-handling review
- [ ] Budgets: installer size, idle memory, first-action latency, capture CPU
- [ ] Beta on Windows 11 + Windows 10

## Later — macOS & Linux port
- [ ] macOS: ScreenCaptureKit, CGEvent/AX, CoreAudio, Keychain, permissions/notarization
- [ ] Linux: PipeWire portal (Wayland) / X11 capture, XTest/AT-SPI, PulseAudio, libsecret, AppImage/deb
- [ ] Shared Tauri frontend and core crates reused unchanged behind `mda-platform` traits
