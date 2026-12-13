# RadByte Operations Guide (`v0.6.0`)

## 1. Hot-Reloadable Settings vs Restart-Required Settings

| Service | Reload Command | Reloadable Without Restart | Requires Process Restart |
|---|---|---|---|
| **RadProxy** | `reload` (console) / `/radproxy reload` (in-game) | `motd`, `motds`, `favicon`, `max_players`, `enforce_max_players`, `ping_passthrough`, `sample_players_in_ping`, `servers`, `try_servers`, `server_groups`, `forced_hosts`, `restricted_servers`, `load_balance_strategy`, `whitelist_enabled`, `whitelist`, `banned_players`, `banned_ips`, `admins`, `seamless_restart*`, `transfer_on_restart`, `radons/` & `radonfigs/` | `bind_addr`, `metrics_bind_addr`, `haproxy_protocol`, `query_enabled`, `query_port` |
| **RadLimbo** | `reload` (console) | `motd`, `max_players`, `view_distance`, `game_mode`, `spawn_*`, `brand`, `welcome_message`, `reconnect_server`, `keep_alive_interval_secs`, `forwarding_mode`, `forwarding_secret` | `bind_addr`, `metrics_bind_addr` |
| **RadServer** | `reload` (console) / `/reload` (in-game) | `radons/` & `radonfigs/`, datapack recipes (`datapacks/recipes/*.json`), `ops.json`, `whitelist.json`, `banned-players.json`, `banned-ips.json` (also manageable live via `/op`, `/deop`, `/whitelist`, `/ban`, `/pardon`) | `bind_addr`, `metrics_bind_addr`, `tps`, `view_distance`, `simulation_distance`, `world_dir`, `world_type`, `world_seed`, `forwarding_mode`, `forwarding_secret` |

> **Note on RadLimbo & Radons:** `RadLimbo` includes a `radons` console command that scans `radons/` for update manifests (`radon.toml`) so `auto-update-radons` can keep them up to date, but **`RadLimbo` does not execute WASM Radons**.

Proxy reload prepares a replacement Radon manager, swaps it into use, and invokes disable hooks on the previous manager. Concurrent reloads are serialized. Existing connections remain open, but some settings are captured per connection and take effect for new connections. Reload does not replace the running proxy executable, and is not a seamless process restart. The API runtime may be verified or installed when loading Radons; reload does not guarantee that a native API binary has been updated or safely replaced while in use.

Reload aliases: RadProxy accepts `reload`, `rp reload`, and `radproxy reload` in its console, and `/rp reload` or `/radproxy reload` for proxy administrators. RadServer accepts `reload`, `rs reload`, and `radserver reload` in its console, and `/rs reload` or `/radserver reload` for level-4 operators. RadLimbo accepts `reload`, `rl reload`, and `radlimbo reload` in its console; it has no in-game administrator reload command.

---

## 2. Metrics & Health Endpoints

Each service exposes an optional HTTP endpoint when `metrics_bind_addr` is set (e.g. `127.0.0.1:9100`, `127.0.0.1:9101`, `127.0.0.1:9102`):
- `GET /health` → `200 OK` (`ok\n`)
- `GET /metrics` → Prometheus text format (`version=0.0.4`):
  - **RadServer:** `radserver_online_players`, `radserver_total_connections`, `radserver_radons_loaded`, `radserver_tps_target`, `radserver_tps_actual`, `radserver_ticks_total`, `radserver_tick_duration_ms`, `radserver_tick_duration_max_ms`, `radserver_loaded_chunks`, `radserver_saves_total`, `radserver_save_errors_total`, `radserver_last_save_duration_ms`.
  - **RadProxy / RadLimbo:** online players, total connections, status pings, and proxy switch/restart/filter counters.

---

## 3. Secure Setup & Forwarding

- **Standalone `RadServer`:** Set `online_mode = true` (or `forwarding_mode = "none"` on trusted private LANs).
- **Behind `RadProxy`:**
  1. Set `online_mode = true` on `RadProxy` (`rad.properties`).
  2. Set `forwarding_mode = "modern"` and a strong random `forwarding_secret` (same value on `RadProxy`, `RadLimbo`, and `RadServer`).
  3. Bind `RadServer` and `RadLimbo` to `127.0.0.1:<port>` (or firewall their ports from external traffic) so clients cannot bypass `RadProxy` with spoofed forwarding headers.

---

## 4. Backup, Restore & Upgrades

- **Backup:** Run `save` in `RadServer` console (or `stop` for a clean quiescent backup), then copy the `world/` directory (`level.dat`, `region/`, `entities/`, `DIM-1/`, `DIM1/`, `playerdata/`), `rad.properties`, `server.toml`, `ops.json`, `whitelist.json`, `banned-players.json`, and `banned-ips.json` (see `dist/scripts/Backup-RadByte.ps1`).
- **Restore:** Stop `RadServer`, restore the backed-up `world/` and config files into the target directory, and start `RadServer`. Clean `.tmp.*` files left from an abrupt crash are ignored on load.
- **Upgrades & Rollback:** Auto-update stages new binaries atomically (`*.tmp.<pid>` → `*.new`) and preserves the previous binary as `*.old` on restart; if a download is interrupted or oversized, the existing binary is left untouched.
- **Automatic Self-Update & Restart (`rad.properties`):** All launchers (`RadServer`, `RadProxy`, `RadLimbo`) automatically generate and backfill these keys in `rad.properties`:
  - `auto-update-auto-restart=true` — Enables automatic clean shutdown, self-update, and restart once an update is staged.
  - `auto-update-max-players=0` — Maximum online players allowed for automatic restart (e.g. `0` for empty only, or `10` to update when `<= 10` players are online; if more players are online, the launcher waits until player count drops to `<=` this threshold).
  - `auto-update-delay-secs=300` — Seconds to wait after staging an update before triggering automatic restart. On `RadServer`, the world and playerdata are saved cleanly before restarting.

### Release Integrity Verification (`SHA256S`)

New RadByte releases (`>= 0.17.2`) ship a single `SHA256S` manifest next to the binaries (`0.17.1` shipped `SHA256SUMS`).
Every line uses the standard `sha256sum` text format:
`<64 hex digits>  <filename>` (two spaces, then the exact bare release-asset
name, e.g. `rad-server-x86_64-unknown-linux-gnu`). When a release signing key
is configured, the release also includes an optional `SHA256S.sig`: an
Ed25519 signature over the manifest bytes, which authenticates the digests
themselves rather than only the downloaded binary.

Operators can verify a downloaded asset manually (substitute the asset name
for your service/target; Windows assets end in `.exe`):

```bash
curl -fsSL "${BASE_URL}/SHA256S" -o SHA256S
LINE=$(grep "  rad-server-x86_64-unknown-linux-gnu$" SHA256S)
[ -n "$LINE" ] || { echo "missing SHA256S entry"; exit 1; }
printf '%s\n' "$LINE" | sha256sum -c -
```

The Pterodactyl eggs in `deploy/` automate this check (including the `.exe`
suffix for Windows targets) and fail the install if the entry is absent or the
digest mismatches. The built-in auto-updater is likewise fail-closed: a
missing, malformed, or mismatching digest discards the staged binary.

**Compatibility:** `v0.17.0` and earlier were published with per-asset
`*.sha256` sidecars and no manifest, and `v0.17.1` shipped `SHA256SUMS`.
The auto-updater falls back to sidecars for tags `<= 0.17.0`, reads
`SHA256SUMS` for `0.17.1`, and requires `SHA256S` for `>= 0.17.2`
(and for unparsable tags). Do not expect a manifest on `<= 0.17.0` releases.
