# RadByte Operating Limits, Security & Unresolved Issues

> Updated for the wave-6 hardening pass (`v0.17.0`). Numbers below are
> the enforced defaults in code; where a value is configurable the config key
> is named. See `docs/plans/SECURITY_AND_PERFORMANCE_PLAN.md` for the audit
> trail and remaining follow-ups.

## 1. Security & Forwarding Review
- **Forwarding secrets:** `modern` (Velocity HMAC-SHA256) and `bungeeguard` require a non-empty `forwarding_secret` on both `RadProxy` and backend `RadServer`/`RadLimbo` instances (enforced on startup; placeholder values are rejected).
- **Backend isolation:** Backend defaults now bind loopback (`127.0.0.1`). Keep `RadServer`/`RadLimbo` ports off untrusted networks (firewall or loopback behind `RadProxy`); starting a backend with `forwarding_mode = none` on a non-loopback bind logs a direct-login impersonation warning.
- **Online authentication:** Keep `online_mode = true` on `RadProxy` (both templates now ship it). `online_mode = false` with a non-empty `admins` list on a non-loopback bind is a hard startup error unless `allow_offline_admin_risk = true` is set explicitly — in offline mode the username *is* the identity, including admin rights.
- **Backend privileged actions:** `backend_privileged_actions` defaults to `false`. When off, a backend cannot kick/move other servers' players, broadcast `Forward`, or enumerate others via the proxy; it can still message/list only its own session's player. Revocation applies to live sessions immediately (per-dispatch live config).
- **HAProxy:** `haproxy_allow_untrusted = true` combined with a non-loopback proxy bind is a config-load error. IPv6 rate-limit/ban identity is the /64 network, so per-`/64` rotation shares one bucket.
- **Config file permissions:** Proxy config writes are `0600` on unix (they may contain forwarding secrets / webhook URLs). Generated configs with secrets must not be committed; `.gitignore` covers `rad*.toml`, `rad.properties`, `ops.json`, `.env*`, key files.

## 2. Documented Operating Limits

### Packets, compression, decompression
- `max_packet_size` defaults to 2 MiB on `RadServer` (hard ceiling 8 MiB) and is clamped `4 KiB..=16 MiB` on `RadProxy`. Frame lengths, decompressed sizes, string/list lengths and NBT depth (≤512) are all bounded before allocation.
- **Play compression is on by default** (`compression_threshold = 256`, `-1` disables, `< -1` rejected) on `RadServer`; each proxy hop negotiates independently.
- Datapack/world files are attacker-shaped input: zip entries ≤16 MiB decompressed each, ≤64 MiB total, ≤4096 entries, whole archive ≤128 MiB checked before read; directory pack files ≤16 MiB; structure NBT ≤16 MiB decompressed; density resolution capped at 100 000 charged nodes and depth 256; `octave_count` clamped to 32. Oversized playerdata/legacy/stats/profile files (16 MiB) are treated as corrupt/empty.
- Anvil chunk storage decompression ≤1 MiB per chunk (existing bound).

### Connection & rate limits
- Proxy: global accept semaphore (8192), per-IP limits (`max_connections_per_ip`, `rate_limit_per_sec`), handshake timeouts; per-session Play token buckets: **2000 pkt/s sustained (4000 burst), 8 MiB/s (16 MiB burst)** — excess frames are dropped, clients are never disconnected for bursts.
- `RadServer`: login limiter (permit released right after play registration), `max_players` atomic claim.
- `RadLimbo`: connection semaphore `clamp(max_players*4, 16, 8192)` plus atomic `max_players` slot claim; full server gets an honest disconnect reason.
- In-play server buckets per player: chat burst 3 / refill 2 per s, commands burst 5 / refill 2 per s, suggestions burst 20 / refill 20 per s. Serverbound chat is clamped to 256 chars.
- Duplicate-login forced kicks have a 5 s per-username cooldown; kicks are retried on a full control channel instead of being silently dropped.

### Movement, reach, gameplay caps
- Movement budget: speed bands survival 12 / flight 22 / noclip 120 blocks/s accumulated by wall-clock (burst ≤0.5 s of cap). Survival additionally has an upward bucket (3.0 blocks burst, 4.0 blocks/s refill): sustained packet-climbing and flight are rejected; creative/spectator are exempt. Bubble columns and elytra/firework ascent in survival may rubber-band.
- Interaction reach is vanilla eye→AABB: 3.0 survival/adventure, 5.0 creative, with look-direction and wall line-of-sight checks; containers use mode reach without LOS. Invalid block faces are dropped (ack still sent).
- `/dimension` requires permission level ≥ 2. Dead/spectator players cannot attack, feed, drop items, swap offhand, click containers, or use items. `/summon` shares the `max_mobs` cap for bosses and vehicles too.
- Outbound queue budgets: 64 MiB per player, 256 MiB global, with a **16 MiB fair floor** per player (honest players keep receiving important traffic while slow clients fill the global budget) and a droppable class for chunk-streaming traffic (dropped + counted, never a disconnect).

### WASM Radons
- Guests run under fuel (`WASM_HOOK_FUEL = 100 000` per hook) and 16 MiB memory limits, a 32 MiB `.wasm` file cap, and per-hook action budgets (≤64 actions, ≤4 broadcasts). Wall-clock deadlines are cooperative (host calls check 100 ms proxy / 50 ms server and trap on expiry — wasmi 0.40 has no epoch interruption).
- Optional per-radon `fail_closed_hooks = true` (or env `RADBYTE_RADON_FAIL_CLOSED=1`): trapped/fuel-exhausted hooks deny/cancel instead of allowing. Absent exports still allow.
- Server guests can declare `capabilities = ["chat", "broadcast", "teleport", "world_write"]` in their radonfig; with no key they keep legacy full access (load-time warning), with a key (even empty) enforcement is strict. `rad_set_block` is restricted to already-loaded chunks and valid registry states.
- `.radon` v2 packages carry a content SHA-256 and an optional Ed25519 signature (signer key id + digest) checked by RadTools/hosts; native payloads run only when `allow_native_radons = true` and the signer is listed in `trusted_radon_keys`; `.wasm` guests have no filesystem/network/env access.

### Updates & supply chain
- Auto-update is fail-closed for new releases: staged binaries are verified against the release checksum manifest (`SHA256S` for `>= 0.17.2`, `SHA256SUMS` for `0.17.1`, `<64hex>  <filename>`) and re-verified at apply time; a missing/unparsable/oversized manifest, a missing entry, or a digest mismatch discards the staged file. Downgrades are refused (strict semver-newer), radon ids are sanitized (`^[A-Za-z0-9_-]+$`), and an optional `SHA256S.sig` (Ed25519 over the manifest, published only when a release signing key is configured) authenticates the digests themselves.
- **Legacy fallback:** tags `<= 0.17.0` shipped only per-asset `.sha256` sidecars and no manifest; the updater keeps that sidecar path for those tags (unparsable tags require `SHA256S`). New releases no longer publish per-asset sidecars, `0.17.1` used `SHA256SUMS`, and `>= 0.17.2` requires `SHA256S`.
- **Native Radons:** `allow_native_radons = false` by default. A signed native `.radon` payload is skipped even when correctly signed until an operator opts in and lists the signer as `trusted_radon_keys = ["<key-id>:<64 hex Ed25519 public key>"]`; unsigned or untrusted packages fail closed.
- **Residual risk:** release signing (`SHA256S.sig`) awaits an owner key ceremony (plan item 4.1). Until a signing key is configured, integrity rests on TLS plus the same-channel SHA256 manifest rather than a cryptographic signature.
- `cargo deny check` runs in CI (`advisories ok` with one justified exception: `url` RUSTSEC-2026-0592, fix needs a newer rustc than the pinned 1.100.1, and `Url::origin()` is never called on untrusted input). `rsa` was upgraded to 0.10 for RUSTSEC-2023-0071 (Marvin timing).
- Pterodactyl eggs verify the downloaded binary against the release `SHA256S` manifest before install (exact asset line, with `.exe` on Windows targets), fail closed on a missing entry or mismatch, and reject `..`/invalid characters in `RADBYTE_VERSION`.

### Metrics & status endpoints
- `/metrics` on all three services accepts an optional `metrics_token` (`Authorization: Bearer …`, constant-time compare, header/scheme case-insensitive); `/health` stays open. Non-loopback metrics binds without a token log a warning. Limbo metrics connections are semaphore-capped (16) with 5 s write timeouts.
- Limbo status responses are cached per (online, max_players, motd, favicon); proxy status passthrough is cached per protocol (3 s TTL, single-flight).

### Simulation & storage bounds
- `tps` defaults to 20; `max_mobs` caps mobs+bosses+vehicles; dropped-item entities are indexed by chunk (merge scans neighbors only).
- Chunk packet cache: 512 entries / 32 MiB, keyed by dimension+coords+window+light fingerprints, invalidated on eviction — packets are byte-identical to fresh encodes.
- Region header cache: 128 entries validated by (len, mtime); region writes are serialized per file and invalidate the cache entry.
- Profile cache LRU cap: 4096 entries. Insert-only chunk sets are pruned at save boundaries.
- RadLimbo reload hot-reloads `motd`, `max-players`, `forwarding-mode`, `forwarding-secret`, `welcome-message`, `reconnect-server`, `view-distance`, `game-mode`, `spawn-*`, `brand`, `keep-alive-interval`, and `max-packet-size`; `server-ip`/`server-port`, `tcp-fast-open`, and `metrics-bind-addr` require a process restart. `RadLimbo` does not execute Radon plugins.

### Backend restart reconnect
- **Modes:** `reconnect_mode = "seamless"` (default) attempts a silent Configuration replay on backend restart: the player stays in Play, never sees `StartConfiguration`, and stale tab-list/bossbar UI from the dead backend is cleaned up with synthetic remove packets. `reconnect_mode = "fast_reconfigure"` skips recording/replay entirely and always uses the standard `StartConfiguration` flow, accelerated by running the client handshake and the backend login in parallel instead of sequentially. Both modes require the seamless-restart hold (`seamless_restart` / `hold_on_unexpected_eof`); silent replay additionally requires protocol 777 and a transcript recorded in the same session against the same backend address.
- **Fallback guarantee:** silent replay falls back to `fast_reconfigure` on a registry/pack/plugin hash mismatch, on a challenge with no recorded reply (unknown cookie key, resource-pack UUID, known-packs), on cap overflow, or on any backend/login error. A failed silent attempt **never kicks the player** — it transparently retries over a fresh backend connection via fast-reconfigure.
- **Caps:** recorded serverbound Configuration replies are capped by `reconnect_transcript_max_bytes` (default 65536, clamped `4096..=262144` at load); overflow discards the stored replies and forces a fast-reconfigure fallback. Tracked tab-list UUIDs are capped at 2048 and boss bars at 64; exceeding either (or malformed UI packets) disables cleanup tracking and also forces the fast fallback.
- **Metrics (`/metrics`):** `radproxy_reconnect_seamless_total` (silent reconnects completed), `radproxy_reconnect_seamless_fallback_hash_total` (fallbacks caused by a configuration hash change), `radproxy_reconnect_seamless_fallback_challenge_total` (fallbacks caused by an unknown challenge, cap overflow, or backend error), and `radproxy_reconnect_fast_reconfig_total` (fast-reconfigure reconnects completed, including silent-mode fallbacks).
- **Hot-upgrade caveat:** sessions adopted by a hot upgrade carry no Configuration transcript, so silent replay is unavailable for them until a fresh Configuration phase (server switch or fast-reconfigure) records one; their restarts use `fast_reconfigure` in the meantime.

## 3. Unresolved Issues / Pending External Verification
1. **Real Minecraft Java 26.3 client verification (`[!]`):** Automated E2E tests use headless MC 777 wire clients (including a compressed-path e2e); live playtesting with the official 26.3 client and a legitimate Mojang account is still pending.
2. **Native Linux test run:** full workspace `cargo test` on a native Linux host/CI is pending (CI runs ubuntu + windows).
3. **Release signing:** Ed25519 signing of `SHA256S` via an optional `SHA256S.sig` (plan 4.1) awaits an owner key ceremony; until then update integrity is TLS + same-channel SHA256 manifest only.
4. **Provenance audit:** Open redistribution questions documented in [docs/PROVENANCE_CLEAN_ROOM.md](PROVENANCE_CLEAN_ROOM.md) must be resolved before public binary/data redistribution.
5. **Gameplay scope:** See [docs/GAMEPLAY_LIMITATIONS.md](GAMEPLAY_LIMITATIONS.md) for partial and unsupported vanilla 26.3 systems.
