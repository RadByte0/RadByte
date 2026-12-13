# Changelog

All notable changes to RadByte are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- `rad-tools radon keygen|pack|sign|verify` for generating Ed25519 signer keys, packing `.radon` packages, signing them (v1 -> v2 upgrade), and verifying signatures/content digests against trusted signer keys.

### Changed

- Release integrity now ships a single `SHA256SUMS` manifest instead of per-asset `.sha256` sidecars. Auto-update and the Pterodactyl eggs verify the exact asset entry and fail closed on a missing manifest/entry or digest mismatch; tags `<= 0.17.0` keep the legacy sidecar fallback and `>= 0.17.1` require the manifest. An optional `SHA256SUMS.sig` (Ed25519 over the manifest) is published when a release signing key is configured.

### Fixed

## [0.17.0] — 2026-12-13

Security & performance hardening wave (36+ commits). Operator-facing behavior
changes are called out in the release notes and `docs/OPERATING_LIMITS.md`.

### Added

- Play compression on `RadServer` by default (`compression_threshold = 256`, `-1` disables); chunk packets are cached/shared across players.
- Per-session rate limiting (proxy packet/byte buckets; server chat/command/suggestion buckets) and a fair-share outbound budget floor so slow clients cannot starve honest players.
- Optional `metrics_token` Bearer auth on `RadProxy`/`RadServer`/`RadLimbo` `/metrics` endpoints.
- Criterion benchmark suites (`chunk_bench`, codec peek bench, proxy hot-path bench) with a pinned, artifact-baselined bench workflow.
- `cargo deny check` in CI (advisories/licenses/bans/sources), SHA-pinned GitHub Actions, Dependabot, and this OSS infrastructure (PR/issue templates, `SECURITY.md`, code of conduct, CODEOWNERS).

### Changed

- Backend generated defaults now bind loopback; `backend_privileged_actions` defaults to `false` and revocation applies to live sessions.
- `online_mode = false` with admins on a public bind is now fail-closed (`allow_offline_admin_risk` opt-in).
- Movement validation uses accumulating wall-clock budgets (speed bands + survival vertical cap); interaction reach is vanilla eye-to-AABB (3.0/5.0) with look and line-of-sight checks; `/dimension` requires level ≥ 2.
- Auto-update is fail-closed (sidecar required, re-verified at apply time, anti-downgrade gates), config writes are `0600`, and Pterodactyl egg installers verify SHA-256 sidecars.
- World storage is crash-safer (per-region write serialization, append-before-header Anvil rewrites) and autosave/eviction encode outside the tick locks.

### Fixed

- numerous security fixes from the pre-release audit: offline-admin impersonation guards, Bungee privileged-action gating scoping, HAProxy spoofing guard + IPv6 /64 aggregation, signed-trailer handling in Radon packages and WASM host budgets, FFI `catch_unwind` guards, datapack decompression/density-graph caps, an inventory duplication exploit, a `save_all` AB-BA deadlock, UB in the compression writer, and dependency advisories (`rsa` 0.10 Marvin, `serde`/`serde_json`/`pin-project-lite` updates; `url` tracked as a justified `cargo deny` ignore until the toolchain pin moves).

## [0.16.18] — 2026-12-12

### Fixed

- RadProxy deferred-items batch: KeepAlive RTT metrics, backend privileged-actions allowlist, reload offload to blocking threads, and write deadlines.

## [0.16.17] — 2026-12-12

### Fixed

- RadProxy round-2 review fixes: hot-upgrade live snapshots, pending-write matching, and per-batch metrics.

## [0.16.16] — 2026-12-12

### Fixed

- Clippy `unused_mut` in the unix hot-upgrade snapshot read.

## [0.16.15] — 2026-12-11

### Added

- Full-project hardening pass and RadProxy max pass (security, perf, CI, docs).

## [0.16.14] — 2026-12-11

### Added

- Procedural ocean monuments; dimension-aware chunk wire encoding (Nether/End section window).

## [0.16.13] — 2026-12-11

### Added

- Procedural stronghold portal rooms; procedural mineshafts; datapack-driven End terrain.

## Earlier releases

See the [GitHub Releases page](https://github.com/RadByte0/RadByte/releases) for
`0.16.12` and older. Entries above summarize each release's headline changes;
the linked release notes remain the detailed record.
