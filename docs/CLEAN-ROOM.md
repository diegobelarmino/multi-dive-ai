# Clean-room record

MultiDive AI is an independent, from-scratch project. We do **not** copy source code,
prompts, assets, tests, or documentation text from the reference repositories below.
Only architectural concepts, public behavior descriptions, and lessons learned were used.

## Reference projects (inspiration only)

| Project | License | Concepts studied (not copied) |
| --- | --- | --- |
| `walidboulanouar/freefall` | MIT | Streaming planner/executor over lines, change-gated frame ring, decision model, layered safety gate, six-clock telemetry, MCP with bearer token, config trust model, Windows native capture/UIA/input concepts |
| `saadkamal/opensky` | MIT | Windows packaging and permissions UX, DeepSeek provider behavior (`deepseek-flash`, image modality filter, thinking disabled), UIA control review, SendInput input concepts, overlay/annotations |
| `pesach/parachuting` | MIT | Per-window/Private capture, Preview/Background/Drive modes, UI Automation background actions, Windows Credential Manager, local/offline voice options, red target review |
| `EschatiaLabs/localdive` | Apache-2.0 | Local-first profiles, duplex voice/barge-in, Do/Show-me modes, accessibility elements as options, confidence/safety concepts, MCP |
| `okyssta/opendive` | MIT | Latest-frame-wins stream, batched actions, 0..1000 normalized coordinates, lightweight provider table, floating session bar concept |

Public OpenAI Skydive material was used only to understand user-facing expectations:
continuous screen/voice interaction, incremental action, overlays/annotations, user input
priority, real-time safety checks, double-Esc stop, and privacy statements.

## Implementation rules for contributors

- Write all Rust, TypeScript, CSS, docs, prompts and tests from scratch.
- Do not paste code or comments from reference repos. If a specific algorithm is needed,
  design our own implementation and document the reasoning in our own words.
- Keep third-party dependencies limited to permissive-licensed crates/packages; run
  `cargo deny`/license checks before adding new dependencies.
- Preserve this record and `NOTICE` when distributing the project.
