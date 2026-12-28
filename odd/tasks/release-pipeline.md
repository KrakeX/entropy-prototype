# Release pipeline

Publish versioned Windows and macOS installers on GitHub Releases from `v*` tags.
Branch `ci/release-pipeline`, based on `origin/master`. Rules for versions: `VERSIONING.md`.

## Specs

- S1: "automatizar la generación de los binarios para windows y mac, para que queden disponibles en github para su descarga, idealmente que queden versionadas tal vez con una estrategia basada en tags". Universal `.dmg` for Mac, NSIS `.exe` for Windows, checksums, notes taken from the changelog.
- S2: before building, the tag is on `master`, matches `package.json`, `Cargo.toml`, `Cargo.lock` and `tauri.conf.json`, has a section in `CHANGELOG.md`, and tests pass.
- S3: "mientras no sea una versión productiva, sin certificados, en producción sí tendrá que ser con certificados". `v1.0.0-beta.1`: ad hoc on Mac, unsigned on Windows, published as pre-release. `v1.0.0`: the pipeline fails without a signature; the release is left as a draft.
- S4: "automatizar el token como parte del pipeline de una manera segura". Read-only deploy key, created and rotated by a script that never shows it; stored in an environment that only `v*` tags can use; tag creation restricted by a rule; `persist-credentials: false`; actions pinned by SHA; no Rust cache.
- S5: the exact server commit is stored in this repository.
- S6: the packaged app works: Vite base path separate from GitHub Pages, microphone usage text and entitlements, icons.
- S7: no push and no beta tag without asking the user.

## Tasks

- [x] T1 (S5, S6): package the desktop app correctly. Inline. Commit 1e12899.
- [x] T2 (S1, S2, S3): release check script, tests and workflow. Inline. Commit 65f5c5c.
- [x] T3 (S4): deploy key script, GitHub environment, secret and tag rule. Inline. Commit 65f5c5c.
- [x] T4 (S1-S4): documentation and changelog, in the commit of each task.
- [ ] T5 (S1, S3, S7): first real run with a beta tag. Waits for the user: merge to `master`, version bump, push of the tag.

## Log

- L1: "Cómo podemos automatizar la generación de los binarios para windows y mac, para que queden disponibles en github para su descarga, idealmente que queden versionadas tal vez con una estrategia basada en tags"
- L2: "mientras no sea una versión productiva, sin certificados, en producción sí tendrá que ser con certificados. Es posible automatizar el token como parte del pipeline de una manera segura?"
- L3: "sí, avanza con 1 y 2" (1: pipeline and fixes on a branch; 2: deploy key, environment, secret and tag rule on GitHub).
- L4: the workflow uses the Tauri CLI plus `gh` instead of `tauri-action`, so no third-party action runs with write permission or signing secrets.
- L5: `master` does not compile against the server `main` (`VoiceHeader::default` is missing), so `.server-ref` is 5dca099 (`feat/voice-mvp-e2e`). Branches that need another protocol must update it.
- L6: the safety policy blocked a command that named GitHub secrets. The user authorized writing the files and running the key script.
- L7: evidence on an Apple Silicon Mac: the old bundle opens a blank window and the new one loads; ad hoc signature valid, entitlements and microphone text present, DMG created, 73 Rust tests and 18 release check cases pass. Not run: Windows build, universal build, workflow on GitHub, microphone prompt.
- L8: GitHub configured: environment `release` (tags `v*`), ruleset "Release tags", read-only deploy key, `SERVER_DEPLOY_KEY`.
- L9: native review approved with four non-blocking findings. Fixed: verify the app inside the disk image; short cargo messages, so build errors do not print private code. Left: confirm the JIT entitlements on a signed build; no automated test for the key script.
- L10: independent verification found no blocking defects. S4 settings were read back on GitHub by the parent. Pending: T5.
