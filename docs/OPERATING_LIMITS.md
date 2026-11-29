# RadByte Operating Limits, Security & Unresolved Issues (`v0.6.0`)

## 1. Security & Forwarding Review
- **Forwarding secrets:** `modern` (Velocity HMAC-SHA256) and `bungeeguard` require a non-empty `forwarding_secret` on both `RadProxy` and backend `RadServer`/`RadLimbo` instances (`authenticated_forwarding_requires_nonempty_secret` enforces this on startup).
- **Backend isolation:** Bind `RadServer` and `RadLimbo` to `127.0.0.1:<port>` (or firewall their ports from untrusted networks) when running behind `RadProxy`.
- **Online authentication:** Enable `online_mode = true` on `RadProxy` (or standalone `RadServer`) for public deployments so player UUIDs and Mojang sessions are verified.
- **HAProxy:** Keep `haproxy_allow_untrusted = false` (default) and list only trusted reverse-proxy IPs in `haproxy_trusted_proxies`.

## 2. Documented Operating Limits
- **Packet & decompression bounds:** `max_packet_size` defaults to `2 MiB` (`2,097,152` bytes) on `RadServer` and `64 KiB`–`2 MiB` on `RadProxy`; Anvil chunk zlib decompression is bounded to `16 MiB`.
- **Proxy connection & rate limits:** Per-IP concurrency (`max_connections_per_ip`), connection rate (`rate_limit_per_sec`), and `handshake_timeout_ms` guard against slowloris and connection floods.
- **Server simulation bounds:** `tps` defaults to `20`, `max_mobs` caps active mob entities, `WorldSim` bounds per-tick scheduled block updates, and `WorldState` uses an LRU cache for loaded chunks.
- **WASM Radon sandbox:** `wasmi` guests are bounded by `WASM_HOOK_FUEL` (`100,000` instructions per hook) and `16 MiB` linear memory.
- **RadLimbo reload & Radon scope:** `reload` hot-reloads `motd`, `max-players`, `forwarding-mode`, `forwarding-secret`, `welcome-message`, `reconnect-server`, `view-distance`, `game-mode`, `spawn-*`, `brand`, `keep-alive-interval`, and `max-packet-size`; `server-ip`/`server-port`, `tcp-fast-open`, and `metrics-bind-addr` require a process restart. `RadLimbo`'s `radons` command lists update manifests only and does not execute Radon plugins.

## 3. Unresolved Issues / Pending External Verification
1. **Real Minecraft Java 26.3 client verification (`[!]`):** Automated E2E tests use a headless MC 777 wire client; live playtesting with the official 26.3 client and a legitimate Mojang account is still pending.
2. **Native Linux test run:** `rad-core` cross-checks on `x86_64-unknown-linux-gnu`; full workspace `cargo test` on a native Linux host/CI is pending.
3. **Provenance audit:** Open redistribution questions documented in [docs/PROVENANCE_CLEAN_ROOM.md](file:///c:/Users/maksi/Documents/Projects/radbyte/docs/PROVENANCE_CLEAN_ROOM.md) must be resolved before public binary/data redistribution.
4. **Gameplay scope:** See [docs/GAMEPLAY_LIMITATIONS.md](file:///c:/Users/maksi/Documents/Projects/radbyte/docs/GAMEPLAY_LIMITATIONS.md) for partial and unsupported vanilla 26.3 systems.
