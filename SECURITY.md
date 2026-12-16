# Security Policy

## Supported versions

Only the latest `main` branch / latest release of MultiDive AI receives security fixes.

## Reporting a vulnerability

Please report security issues privately through GitHub Security Advisories:

<https://github.com/diegobelarmino/multi-dive-ai/security/advisories/new>

Do not open a public issue with exploit details, API keys, tokens, captured screenshots
or personal data. Include the affected version/commit, reproduction steps, impact and
any suggested mitigation. We aim to acknowledge reports promptly and will coordinate
disclosure after a fix is available.

## Security model (summary)

- Preview and Guide never execute desktop actions; Background uses UI Automation patterns
  only; Drive uses `SendInput` only after explicit per-step approval.
- Sensitive/destructive actions require backend-enforced two-step confirmation (single-use
  nonce, 5 s TTL); `Blocked`/`Done`/`Ask` never execute.
- Targets are bound to handle + PID + window bounds; private mode and excluded apps keep
  selected windows out of the agent.
- API keys come from `DEEPSEEK_API_KEY` or Windows Credential Manager and are never
  written to the repository or logs; CLI output is redacted.
- Frames stay in memory only; screenshots are opt-in and never cached or persisted.

See `docs/THREAT-MODEL.md` for the assets, trust boundaries, threat
mitigations, residual risks and manual verification checklist. Dependency and
supply-chain checks are configured in `deny.toml` and run in CI
(`.github/workflows/ci.yml`, which needs network access to fetch the advisory
database): `cargo deny check` covers advisories, licenses, bans and sources, and
`cargo audit` scans `Cargo.lock`. Both were verified locally on 2026-12-16
(cargo-deny 0.22.3: all checks ok; cargo-audit 0.23.0: 0 vulnerabilities across
426 scanned dependencies); re-run them after dependency changes.

See `docs/ARCHITECTURE.md`, `AGENTS.md` and `docs/CLEAN-ROOM.md` for details.
