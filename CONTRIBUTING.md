# Contributing to MultiDive AI

MultiDive AI is an independent, from-scratch project. By contributing you agree that
your contributions are licensed under the MIT License in [`LICENSE`](LICENSE) and that
the copyright notice remains `Copyright (c) 2026 Diego Belarmino`.

## Ground rules

- **Clean-room only:** do not copy source code, prompts, assets, tests or documentation
  text from the reference projects listed in `NOTICE` or `docs/CLEAN-ROOM.md`, or from any
  other project. Read them for architectural ideas if you want, then design and write our
  own implementation. See `docs/CLEAN-ROOM.md`.
- **Safety is fail-closed:** Preview/Dry-run stays the default. Never weaken the safety
  gate, approval nonces, target revalidation, private mode, exclusions or the
  injection-free guarantees of Preview/Guide. See `AGENTS.md`.
- **No secrets:** never commit `.env`, API keys, tokens, credentials or captured frames.
  Use `DEEPSEEK_API_KEY` or the Windows Credential Manager; redact CLI output.
- **Portability:** OS-specific code stays behind `mda-platform` traits and `mda-win`;
  shared crates must not import Windows APIs.
- **Windows first:** the primary target is Windows (Tauri 2 + WebView2), with macOS and
  Linux kept portable by design.

## Development checks

Run before opening a pull request or committing:

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
npm run build
npm run tauri build   # when changing UI/Tauri; requires Windows toolchain
```

Do not claim a check passed unless you ran it and saw the result. Tests must stay pure:
do not add automated tests that inject real `SendInput`, register real global hotkeys,
write real OS credentials or drive real UI Automation actions.

## Commits and pull requests

- Use Conventional Commits (`feat(scope): ...`, `fix(scope): ...`, `docs: ...`).
- Keep changes focused and update `docs/ROADMAP.md`, `docs/ARCHITECTURE.md` (PT + EN),
  `README.md` / `README.en.md` and `AGENTS.md` when behavior or invariants change.
- The UI and end-user docs are bilingual (Portuguese and English); source identifiers,
  comments and technical docs are in English unless noted.

## Publishing the npm package

The frontend/app metadata is published as the public npm package `multi-dive-ai`
(`dist/` + README/LICENSE/NOTICE/clean-room record; no binary entrypoint). Long-lived npm
tokens are not used: releases use **Trusted Publishing (OIDC)**.

1. **First publish (manual):** an npm Trusted Publisher can only be configured after the
   package exists. Run locally on a machine logged in as the npm account `diego_belarmino`
   (author/owner `diegobelarmino`):
   ```bash
   npm login
   npm ci
   npm run build
   npm publish --access public
   ```
2. **Configure Trusted Publishing:** on npmjs.com → package `multi-dive-ai` → Settings →
   Trusted Publisher → GitHub Actions:
   - Organization or user: `diegobelarmino`
   - Repository: `multi-dive-ai`
   - Workflow filename: `publish-npm.yml`
   - Environment name: `npm`
3. **Following releases:** publish a GitHub Release (or run the `Publish npm` workflow
   manually). `.github/workflows/publish-npm.yml` builds `dist/` and runs
   `npm publish --provenance --access public` using OIDC (`id-token: write`), with no npm
   token stored in the repository.
4. `prepack` rebuilds `dist/` automatically, and `package.json#files` limits the tarball
   to `dist/`, README files, `LICENSE`, `NOTICE` and `docs/CLEAN-ROOM.md`. Verify with
   `npm pack --dry-run` before publishing.
