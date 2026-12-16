# MultiDive AI

[Português](README.md) | **English**

A lightweight desktop agent for **Windows**, built with **Rust + Tauri 2 + WebView2**,
inspired by the real-time experience of OpenAI Skydive. It controls the desktop by text
or voice, watches the screen continuously, acts safely, and talks to cloud models such as
**DeepSeek** — while also controlling **opencode-master**.

> **Clean-room:** this project is written from scratch. We studied the architecture of
> existing open-source projects only as inspiration for ideas; no code from them is copied.
> See [`docs/CLEAN-ROOM.md`](docs/CLEAN-ROOM.md).

## Goals

- **Windows first:** native capture (Windows Graphics Capture + fallback), UI Automation,
  SendInput with focus/occlusion guards, tray, global hotkey and transparent overlay.
- **Lightweight and fast:** Rust core, Tauri 2 + WebView2 UI, no Electron or bundled Python;
  small installer and low memory footprint.
- **Cloud and local models:** DeepSeek (`deepseek-flash`) as default provider,
  OpenAI-compatible gateways, Ollama/LM Studio; local or cloud voice.
- **Safe by default:** Preview/Dry-run default, confirmations for destructive/sensitive
  actions, double-Esc stop, user input always wins, Windows Credential Manager/DPAPI for
  secrets, fail-closed policy.
- **opencode-master integration:** typed OCM CLI bridge, OpenCode/OCM window automation and
  bidirectional MCP.
- **Ready for macOS and Linux:** portable core with OS APIs behind `mda-platform` traits;
  Windows is the MVP, native ports follow later.

## Stack

| Layer | Technology |
| --- | --- |
| Desktop app | Tauri 2 + WebView2 (Windows), future WKWebView/WebKitGTK |
| Frontend | Vite + plain TypeScript + custom CSS (no heavy framework) |
| Core | Rust workspace (`mda-core`, `mda-safety`, `mda-provider`, `mda-session`, `mda-ocm`, `mda-platform`, `mda-win`) |
| Windows | `windows` crate: WGC/D3D11, UI Automation, SendInput, WASAPI, WIC |
| Models | DeepSeek Chat Completions SSE (`deepseek-flash`, vision, thinking off); HTTP/SSE clients on `ureq` + rustls (blocking) and `reqwest` + rustls/tokio (cancellable async for the plan) |
| Voice | WASAPI + optional local STT (Whisper/ONNX) or DeepSeek ASR |
| MCP | Local stdio/HTTP server with bearer token and the same safety gate |
| Secrets | Windows Credential Manager / DPAPI; `DEEPSEEK_API_KEY` env also supported |

## Current status (work in progress)

- **Phase 0 complete:** Rust core, fail-closed safety gate, DeepSeek payload/SSE, allow-listed/redacted OCM bridge, elegant Tauri UI, CI, NSIS (~2.2 MiB) and MSI (~3.3 MiB) installers.
- **Phase 1 in progress:** real **Windows Graphics Capture + D3D11** capture with **GDI** fallback, **persistent WGC session** and **change-gated loop (~4 fps + heartbeat)** validated on a 1920×1080 desktop; release steady-state capture ~3 ms + encode ~6 ms per emitted frame (~1 ms average tick). The UI includes on-demand preview and **live continuous perception** with telemetry, all in memory.
- **DeepSeek dry-run planner:** real HTTP/SSE transport (`mda-provider` + `mda-session`) streaming `deepseek-flash` through the cancellable async client; the **Plano dry-run com DeepSeek** card shows each step with its safety-gate verdict (`allow`/`confirm`/`block`) and executes nothing, with **opt-in** screenshot (off by default), responsive `Cancelar` (the stream is dropped in ~25 ms) and one plan at a time. Cancelling before send uploads nothing; frames are never persisted; the key stays in `DEEPSEEK_API_KEY` only.
- **Next:** approval/confirmation UI + actual execution (UI Automation/SendInput), native overlay, voice and OCM UI/MCP.

## Documentation

- [`docs/en/ARCHITECTURE.md`](docs/en/ARCHITECTURE.md)
- [`docs/CLEAN-ROOM.md`](docs/CLEAN-ROOM.md)
- [`docs/ROADMAP.md`](docs/ROADMAP.md)

## Development

```bash
npm install
npm run dev          # Vite on http://localhost:1420
npm run tauri dev    # Tauri app in development
npm test             # Rust workspace tests
npm run build        # Frontend build
npm run tauri build  # Windows installer (NSIS/MSI)
```

## DeepSeek configuration

- Base URL: `https://api.deepseek.com`
- Vision/planner model: **`deepseek-flash`** (V4.1-Flash-1214, images + tool calls + JSON)
- `deepseek-v4-pro` is text-only and is rejected for screen planning.
- Streaming SSE with `thinking: { "type": "disabled" }` for low latency.
- Two real HTTP/SSE clients with the same policy: blocking `DeepSeekClient` (`ureq` 2 + rustls) and async `DeepSeekAsyncClient` (`reqwest` 0.12 rustls + tokio), used by the Tauri plan so the stream is dropped on cancel/stop. HTTPS for remote hosts and HTTP only on loopback, no redirects, 60 s wall-clock deadline per plan, 2 MiB response cap and 1 MiB SSE buffer cap; errors are sanitized and truncated.
- Key: `DEEPSEEK_API_KEY` env var (env-only for now; Windows Credential Manager/DPAPI integration is a future step); never in repo files.
- **Dry-run plan:** only sends the goal (plus, when the **opt-in** switch is on, an in-memory JPEG frame) when you click **Plano DeepSeek**. Each planned action passes the safety gate and streams into the step list with risk and verdict; `plan://step` events are correlated per run (`planId`/`clientToken`) and deduplicated by sequence. Nothing is injected into the desktop; cancelling before send uploads nothing. One plan at a time, with `Cancelar`, and frames are never persisted.

## opencode-master integration

`mda-ocm` exposes allow-listed `ocm` CLI commands (`doctor`, `list`, `models`, `skills`,
`rules`, `mcp`, `memory`, `sessions`, `instincts`, `worktree`, `agentshield`, `canvas`,
`tools`, `secrets exec`) with redacted output and approval for higher-impact operations.
The app will also include an automation profile to open OpenCode/OCM and run commands such
as `/orchestrate` and `/plan`, and expose its own MCP server to OCM agents.

## License

MIT © 2026 Diego Belarmino. See [`LICENSE`](LICENSE) and [`NOTICE`](NOTICE).
