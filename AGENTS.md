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

## Layout

- `src/` — Vite + TypeScript frontend (main window and overlay)
- `src-tauri/` — Tauri 2 application shell, IPC commands, capabilities, icons
- `crates/mda-core` — shared actions/responses/types and action parser
- `crates/mda-safety` — risk policy, Windows-oriented deny/confirm rules, confirmation types
- `crates/mda-provider` — DeepSeek/OpenAI-compatible payloads and incremental SSE parser
- `crates/mda-ocm` — allow-listed, redacted bridge to the opencode-master `ocm` CLI
- `crates/mda-platform` — portable traits for capture, input, accessibility, audio, overlay,
  secret storage and process integration
- `crates/mda-win` — Windows perception backend: WGC + D3D11 staging, GDI fallback,
  persistent change-gated capture loop (`run_capture_stream`), BGRA→JPEG downscale,
  luma-thumbnail change gate and latest-frame-wins ring buffer (pure pipeline logic
  stays platform-independent and unit-tested)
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
