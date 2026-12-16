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
(`dist/` + README/LICENSE/NOTICE/clean-room record; no binary entrypoint). This repository
does **not** use `NPM_TOKEN` or long-lived npm tokens: releases are published by
**Trusted Publishing (OIDC)** from GitHub Actions, with provenance.

The repo contract is:

- `package.json`: `"private": false`, `"publishConfig": { "access": "public" }`,
  `repository.url` matching `https://github.com/diegobelarmino/multi-dive-ai`, and a
  version synced with `package-lock.json`.
- `.github/workflows/publish.yml`: triggered by `release: published` or
  `workflow_dispatch`, with `permissions: { contents: read, id-token: write }`, Node 24 +
  latest npm, `npm ci`, `npm run build`, then
  `npm publish --provenance --access public`. No environment is required.

### One-time bootstrap for a brand-new package name

npm only lets you configure a Trusted Publisher in an **existing** package's settings, so
the very first version of a new package name (`multi-dive-ai@0.1.0` here) must be
bootstrapped once — either interactively with `npm login` + 2FA (`npm publish --access
public`) or with a short-lived classic/granular token that is revoked immediately after.
Do not add a token to the repo or to GitHub Secrets.

### Configure Trusted Publishing

On npmjs.com → package `multi-dive-ai` → Settings → Trusted Publisher → GitHub Actions:

- Organization or user: `diegobelarmino`
- Repository: `multi-dive-ai`
- Workflow filename: `publish.yml`
- Environment name: leave empty
- Allowed actions: `npm publish` (and optionally `npm dist-tag`)

A new Trusted Publisher configuration expires if its first successful publish does not
happen within 2 days; create the next release right after saving it. Since the bootstrap
publishes `0.1.0` manually, bump to a new version (e.g. `0.1.1`) for the first OIDC
release.

### Releasing

1. Bump the version in `package.json` and `package-lock.json` (e.g.
   `npm version patch --no-git-tag-version`), then commit/push `main`.
2. Create and push the tag, then create the GitHub Release (or run the workflow manually):

   ```bash
   git push origin main
   git tag vX.Y.Z
   git push origin vX.Y.Z
   gh release create vX.Y.Z --title "vX.Y.Z" --notes "Release"
   # or: gh workflow run publish.yml --ref main
   ```

3. Watch the run:

   ```bash
   gh run list --workflow publish.yml --limit 3
   gh run watch <run-id> --exit-status
   ```

Common errors: `E401` locally means you ran `npm publish` without login (publish via
OIDC instead); `E403`/not authorized means the Trusted Publisher owner/repo/workflow does
not match npmjs.com; a temporary `404` right after publish may be registry processing —
do not republish; `409` means that version already exists — bump the version. `prepack`
rebuilds `dist/` and `package.json#files` limits the tarball to `dist/`, README files,
`LICENSE`, `NOTICE` and `docs/CLEAN-ROOM.md` (`npm pack --dry-run` to inspect).
