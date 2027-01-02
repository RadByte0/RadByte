## [0.18.11] - 2027-01-02

### Fixed

- RadProxy now preserves proxy-verified Mojang profile properties (signed textures/cape) in forwarded `LoginSuccess`/`LoginSuccess264` packets, so licensed skins still work when a backend/forwarding mod does not repopulate them.

## [0.18.10] - 2027-01-02

### Fixed

- RadProxy no longer corrupts 26.4/26.4.1 `DeclareCommands` trees: backend command nodes are merged byte-faithfully (preserving rich argument parser properties), and proxy-injected string arguments use the 26.4 alphabetic parser IDs (`word`=62, `greedy_string`=21) instead of the legacy `brigadier:string` parser id 5.

## [0.18.9] - 2027-01-01

### Fixed

- RadProxy online-mode login now supports Minecraft Java **26.4 / 26.4.1** (`778`/`779`): X25519+HKDF key exchange, deferred compression after `LoginAcknowledged` (26.4+ timing), Mojang `hasJoined` auth digest, and directional AES-CFB8 cipher setup.
- RadProxy now maps 26.4/26.4.1 clientbound Play IDs (+1 shift, verified against Mojang's 26.4.1 `packets.json`: `StartConfiguration` 0x78→0x79, `KeepAlive` 0x2D→0x2E, `Disconnect` 0x20→0x21, `SystemChat` 0x7C→0x7D, `Transfer` 0x84→0x85, `BossBar` 0x09→0x0A, `SynchronizePlayerPosition` 0x49→0x4A, `DeclareCommands` 0x10→0x11, `CustomPayload` 0x18→0x19, `Login` 0x32→0x33) and uses the 779 reconnect config/play ID table for `778|779`.
- All proxy-synthesized Play packets now use the negotiated protocol's IDs instead of hardcoded 26.3 IDs: server-switch `StartConfiguration` (BungeeCord `/server`/`/send`-driven switches, auto-return and limbo escalation included), hold/restart `KeepAlive`/`BossBar`/position/chat/disconnect frames, silent-reconnect keepalives, and the transfer/chat/disconnect helpers.

## [0.18.8] - 2026-12-29

### Fixed

- RadProxy status ping now includes the Minecraft version in the version label (e.g. `RadProxy 26.3`, `RadProxy 26.4.1`) instead of bare `RadProxy`.
- RadProxy in `online_mode = true` now sends a clean `LoginDisconnect` asking the player to switch Minecraft versions instead of sending an incompatible `EncryptionRequest` (`clientbound/minecraft:key` `DecoderException`) to unsupported protocol versions.

## [0.18.7] - 2026-12-29

### Fixed

- RadProxy status ping now advertises the backend/native protocol (or backend passthrough protocol) instead of echoing an unsupported client protocol, so 26.4/26.4.1 clients are not shown as joinable when the backend only supports 26.3.

## [0.18.6] – 2026-12-28

### Added

- Minecraft Java **26.4** (`778`) and **26.4.1** (`779`) protocol support in `RadCore` version registry and `RadProxy` (login, play, reconnect ID map, and KeepAlive RTT tracking).

## [0.18.5] – 2026-12-24

### Fixed

- RadProxy server-switch window leak: leftover Play-state frames buffered past `ConfigurationAcknowledged` are now filtered before the switch (a Play `custom_payload` no longer reaches the Configuration backend as "unknown packet id 22"), the Login/Configuration state mismatch is covered by the same guard, and deferred Configuration traffic is logged once per switch.

## [0.18.4] – 2026-12-24

### Fixed

- RadProxy also defers Configuration frames for clients still in Login state (adopted/pipelined session entry with backend already in Configuration), not only Play: Configuration packets no longer reach a client that has not acknowledged its way into Configuration.

## [0.18.3] – 2026-12-20

### Fixed

- RadProxy held Configuration traffic until the client acknowledged a backend-initiated switch: a Configuration keep-alive no longer reaches a Play client as `block_changed_ack` ("found 7 bytes extra"), and Play packets sent before the ack no longer reach the Configuration backend ("unknown packet id 22").

## [0.18.2] – 2026-12-19

### Added

- Vanilla-faithful world generation pipeline: vanilla stage order (structure starts/references and biomes before terrain), biome cells sampled per 4×4×4 on the heuristic path, a generalized datapack placed-feature framework (ore/tree/simple block/disk/spring/lake/block pile/selectors with the full placement-modifier set) behind a `RegionWriteSink`, datapack structure sets, dimensions, biome tags and multi-noise parameter lists, deterministic jigsaw assembly with piece-box structure references and template entity hand-off, End outer islands, template block entities and the `KNOWN_MISSING` table.
- Real vanilla golden fixtures generated from Mojang's `server-26.3.jar` plus the `oracle_golden` parity harness (manifest/hash tests active, parity tests `#[ignore]`d for nightly runs).
- Vanilla-style carver starts with cross-chunk propagation, budgeted carves and aquifer/top-material resolution (still opt-in).
- Bench infrastructure: caging, host-load validity checks and a publication gate for loadbot runs.
- Persisted structure starts/references (`structures.starts` / `structures.References`) and template entities in chunk NBT, plus a deterministic spawn finder and `needs_blending` detection from the on-disk `DataVersion`.
- Gameplay: conserving 25-menu engine, full status-effect registry, swept projectiles, unified melee resolution and advancement triggers.
- Storage: region-file robustness, player data preservation and cached header validation.
- Ops: single-source toolchain pin, zero-retry nextest, provenance/release gates and a nightly workflow skeleton.
- Structure coverage ledger, terrain adaptation, carver fidelity and loot-table metadata; persisted one-shot loot taken-set; scratch-reusing A*; quarantined vanilla block-ticks; persisted loot set wired into entity save/load; End-ship elytra guard.
- 26 orphaned simulation tests resurrected and wired into the suite.

### Changed

- Density functions now evaluate with Java `float` semantics: one recursive `compute_float`, Java `Math.min`/`max` behaviour and an `f32` NoiseChunk lattice; `generate_chunk` stays within budget.
- Per-state frame limits, 3-byte length-prefix cap, handshake intent preservation and accept backoff.
- Wasmtime updated to 50.0.5 (RUSTSEC-2026-0691/0692/0693).
- Lazy Mojang HTTP client and per-session buffer capacity release in the proxy.

### Fixed

- RadProxy dropped Play-state serverbound packets arriving while the connection is in Configuration instead of forwarding them to the backend, which failed with `DecoderException: Received unknown packet id 22` during a long resource-pack reload.
- End DIM1 fixture diagnostic probe made tolerant of absent chunks.

## [0.18.1] – 2026-12-16

### Added

- `MerchantOffers` (clientbound `0x35`) and `SelectTrade` (serverbound `0x34`) packets for protocol 777; the merchant window sends the villager's real offer list and honours the client's selected offer (slot-matching kept as fallback).
- Structure loot tables and spawner entity binding for generated structures (village, dungeon, fortress, bastion, End City, mansion, trial chambers, ancient city, mineshaft, shipwreck, ruined portal, igloo, camp), deterministic per `(seed, kind, position)`.
- End mechanics: real End-crystal entities owned by the dragon (healing derives from alive crystals, destruction explodes), End-gateway teleport between the main and outer rings with cooldown, End-ship elytra materialisation on chunk load, plus survival e2e coverage.
- Clean-room worldgen/structures spec (`docs/plans/CLEAN_ROOM_WORLDGEN_SPEC.md`), Overworld starts/references layer with jigsaw-lite villages, woodland mansion/trail ruins/trial chambers/ancient city, Nether fortress/bastion/fossils, End City/ship/gateway generation, full biome decoration set with underwater features, canyon carvers and spec-aligned ore Y-bands.

### Changed

- `UpdateLight` confirmed as ID 49 (`minecraft:light_update`, VarInt coordinates); light updates fan out to clients and the chunk streamer uses stored light (bypassing the framed cache when it applies).

### Fixed

- `RadWorld`/`rad-world` crate relocated into `RadVersions/` and later inlined into `v26_3` for full version independence.

## [0.17.3] — 2026-12-14

### Changed

- Dependency updates: `parking_lot` 0.13, `windows-sys` 0.101, `rustc-hash` 2.1.4, `criterion` 0.8, refreshed GitHub Actions pins (`checkout` v7, `upload-artifact` v7, `setup-java` v6, `sccache-action` 0.0.11).
- `RadProxy` on Linux now caps thread-per-core `rad-worker` threads to the container's cgroup CPU quota (cgroup v2 `cpu.max`, v1 `cfs_quota_us`/`cfs_period_us`), minimum 2 workers, falling back to `available_parallelism`; an optional `worker_threads` config key overrides it. Keeps memory proportional to the CPU a container may actually use.

### Fixed

- Hot-swap continuity test bound is profile/CI-aware instead of a hard 2 ms (per `docs/PROJECT_RULES.md` §7), removing a shared-runner flake while keeping the continuity assertion.
- `metrics_bind_addr`/`metrics_token` are written as top-level TOML keys (they were emitted after `[logging]` and lost on reparse).

## [0.17.2] — 2026-12-13

### Changed

- Release checksum manifest renamed from `SHA256SUMS` / `SHA256SUMS.sig` to `SHA256S` / `SHA256S.sig` (`>= 0.17.2`; `0.17.1` remains on `SHA256SUMS`). Release `build` job timeout bumped from 30 to 60 minutes.
- 3-OS CI matrix (ubuntu/windows/macos) with a `dlopen` smoke test of the `v26_3` cdylib on every OS; `mimalloc` uses `local_dynamic_tls` so Linux `dlopen` no longer fails with a static-TLS allocation error.

## [0.17.1] — 2026-12-13

### Added

- `rad-tools radon keygen|pack|sign|verify` for generating Ed25519 signer keys, packing `.radon` packages, signing them (v1 -> v2 upgrade), and verifying signatures/content digests against trusted signer keys.
- `radon-compat-horizon` crate: an optional, clean-room source-level shim for porting Horizon server mods to RadON WASM guests (see the crate docs).

### Changed

- Release integrity now ships a single `SHA256SUMS` manifest instead of per-asset `.sha256` sidecars. Auto-update and the Pterodactyl eggs verify the exact asset entry and fail closed on a missing manifest/entry or digest mismatch; tags `<= 0.17.0` keep the legacy sidecar fallback and `>= 0.17.1` require the manifest. An optional `SHA256SUMS.sig` (Ed25519 over the manifest) is published when a release signing key is configured.
- **Worldgen: ~44× faster seeded generation** (`seeded_vanilla_overworld` 98.6 ms → ~2.23 ms per chunk). Y-independent 2D noise (continentalness/erosion/weirdness splines) is computed once per column instead of 384 times; the 3D blended offset samples a 5×49×5 lattice with trilinear interpolation (bit-identical at grid points); density caches (`FlatCache`/`Cache2D`/`CacheOnce`) are lock-free per-thread/per-chunk instead of process-wide `RwLock`s; the 4×4×96 biome grid is built once per chunk; surface rules pre-resolve noise/factories and `BiomeIs` sets; `Aquifer` borrows via `Cow` with no per-chunk deep clones. Determinism/oracle tests unchanged.
- **Chunk streaming and joining are asynchronous.** Join waves and dimension switches generate via `generate_wave_async` off the world lock and encode through `ChunkPacketCache`; player movement validates read-only first and only escalates to a world write on a cache miss (the world guard always drops before `players.write`). Default chunk cache raised 256 → 1024 (a vd=10 player alone needs 441 chunks).
- **`RadProxy` hot path**: one `FramePeeker` per direction (reusable `flate2::Decompress`, ID-first 5-byte inflate, zero-copy when no prefix is needed), lazy `EncryptedStream` pending hash (computed only when a drain stays pending), no empty writes, read-buffer reserve, batch-level rate refill, timer-free fast write path, cache-line padded hot metrics, `InstancePre` + one shared radon `Engine`, `Arc<str>` radon config.
- **AES-CFB8 encryption** uses a runtime-detected AES-NI path (x86_64) with a `u128`-IV portable fallback: ~10.6 µs vs ~19.1 µs per KiB. The cipher state's `Debug` is redacted and key/IV are volatile-zeroed on drop.
- **NBT decoding** charges a 16 MiB per-document allocation budget; **frame decoding** preallocates at most 16 KiB regardless of the claimed data length.

### Fixed

- **Chunk packet order**: `ChunkBatchStart` is now emitted before `LevelChunkWithLight` packets and `ChunkBatchFinished { batch_size }` after them (join, background streamer, dimension switch); the empty 0-byte `post_batch` is gone.
- **Security: `.radon` package id path traversal** (`id = "../server"` could read `server.toml` secrets via `radonfigs/<name>.toml`). Package ids are now validated as 1..=64 ASCII `[A-Za-z0-9_-]` on decode and encode, re-checked by the loader, and radonfig reads are size-capped.
- **Security: `NativeServerRadon` data race** between concurrent players sharing per-call state (`entity_id`, actions, broadcast count). Call context is now thread-local with an RAII guard; native handles reject null pointers; shadow libraries live in a private `0o700` directory next to `radons/` (no shared `/tmp` TOCTOU); wasm files are read with `File::take`.
- **Hot-upgrade**: the upgrade token is 128 random bits from `getrandom` instead of time-derived splitmix; adopted sessions are re-checked against live bans/maintenance/whitelist (with handshake timeout) before registration and are distributed round-robin across worker threads on Unix.
- **Auto-update**: magic is validated on the temp file before renaming over the previous valid binary; refused (downgrade/missing) staged updates are deleted; the manual version-library staging path is anti-downgrade gated and verified against the new release sidecar.
- **`compat-horizon`**: now compiles and passes tests against the real `radbyte` WASM import module/signatures, with corrected `flow_to_action` mapping.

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
