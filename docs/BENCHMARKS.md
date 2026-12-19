# Benchmarks — bot load harness (`rad-tools bench loadbot`)

Methodology and results for the headless bot load harness, per the clean-room
spec §7.4 (R-B1..R-B8) adapted to what this repo/dev machine can honestly
measure today. Numbers below come from real runs on 2026-12-15 (see
*Results*); anything not measured is labelled **not measured yet** with exact
reproduction commands — no invented numbers.

> **Bots are not players (R-B3).** Headless bots do no rendering, have no
> input devices, and do not stream chunks like a real client. Every report
> carries this caveat. Only behaviour-matched comparisons count (R-B1):
> identical bots, identical scenario config, same profile class
> (`balanced` vs reference, `vanilla` vs Mojang) — never across profiles or
> hardware-baseline eras.

## Harness

```text
rad-tools bench loadbot --target <host:port> [--bots N] [--duration secs]
    [--mode idle|walk] [--measure-start] [--start-timeout-secs secs]
    [--server-pid pid] [--out file.json] [--username-prefix LB]
    [--proxy-restart-hint]
```

- Bots connect via `rad_core::client::HeadlessClient::connect_play`
  (offline-mode handshake → login → configuration ack → Play) on threads.
- `--bots N` (default 100, max 1024 — the server login cap default).
  `--duration` (default 30 s) runs from launch; join time is included.
- `--mode idle` (default): bots only answer keepalives and teleport
  confirmations (`HeadlessPlaySession::poll_event`).
- `--mode walk`: idle behaviour plus small deterministic
  `MovePlayerPosRot` steps — an 8-step square loop of radius 0.5 blocks
  around the last server-synced position, yaw rotating 45°/step, sent when
  due (≥250 ms apart) and only after the first position sync. No movement
  packets before a sync base position exists.
- `--measure-start`: before bots launch, polls status-ping
  (`fetch_status`: Handshake(Status) + StatusRequest + Ping/Pong) every
  100 ms until first success; reports elapsed-to-ready and attempt count.
  Polling is capped by `--start-timeout-secs` (default 120 s). On an
  already-running server this measures a single ping round-trip, **not**
  cold startup; for cold start, launch loadbot concurrently with the
  server process (see reproduction below).
- `--server-pid <pid>`: samples server RSS every 2 s. **Linux only** via
  `/proc/<pid>/status` `VmRSS`. `windows-sys` is not a RadTools dependency,
  so on Windows (and any non-Linux OS) RSS is reported as `RSS n/a` —
  never faked. The bot process's own RSS follows the same rule
  (`/proc/self/status` on Linux, `n/a` elsewhere).
- `--proxy-restart-hint`: bot-side continuity measurement only. Dropped
  bots retry a fresh login after 500 ms backoff until the deadline;
  disconnects and reconnects are counted. Seamless proxy restart itself is
  covered by the `rad-proxy` e2e tests; this flag only measures what bots
  observe across a backend restart window.
- Output: human summary on stdout; JSON report (`rad-tools.loadbot/v1`)
  to `--out <file>` or stdout. Exit status is non-zero only when **zero**
  bots connected; partial failures are reported in the JSON/human output
  with `outcome: "failed"` and per-kind counts.

## Methodology (R-B2 adapted, R-B4)

Spec R-B2 wants cgroup CPU pinning/quota + memory ceiling (main 4c/8 GiB,
weak 1c/1 GiB), no swap, bots on reserved cores, host-load invalidation,
fixed seed, view=sim=10, offline mode, fresh world per scenario, reference
flags recorded. On this Windows dev machine cgroup pinning does not exist;
the adaptation used for the runs below is:

| Constraint | Spec (R-B2) | This dev-machine adaptation |
|---|---|---|
| Caging | cgroup 4c/8 GiB, no swap | `scripts/bench-run.sh` applies a `systemd-run --user --scope -p CPUQuota=400% -p MemoryMax=8G` cage on Linux when systemd-run works, and falls back to an uncaged run with a loud warning (recorded in the JSON) when it does not. On this Windows dev machine there is still no caging — recorded as deviation; host load is sampled and stamped by the runner (see *Caging, validity, and publication gate* below) |
| World | fresh per scenario, fixed seed | Fresh temp dir per experiment; flat world, `world_seed = 42` (flat ignores seed terrain), creative, peaceful |
| View/sim | 10/10 | `view_distance = 4`, `simulation_distance = 4` (dev-machine practicality; chunk counts scale with this) |
| Mode | offline | `forwarding_mode = "none"`, direct loopback, offline logins |
| Bots | identical for all servers | Same `rad-tools` binary + flags for every run |
| Reference flags | recorded | Full command lines + server config in *Reproduction* |

### Metric definitions (R-B4 adapted to bot-observable quantities)

All percentiles are nearest-rank over the sample set. Durations are
milliseconds from monotonic instants inside one process.

| Metric (JSON field) | Definition | Notes / label |
|---|---|---|
| `measure_start.elapsed_ms` | First-attempt → first successful status-ping (polls every 100 ms) | R-B4 "start to status-ping readiness"; only a true cold-start measure when launched with the server |
| `join.latency.*` | Per bot: connect start → `PlayLogin` received (`connect_play` return) | Includes TCP + login + configuration phases |
| `join.ramp_ms` | Last successful join completion − first join start | Join-storm ramp for simultaneous launches |
| `bots.connected_pct`, `bots.outcomes_by_kind` | Joined / attempted; counts of `ok`, `failed_connect`, `failed_disconnected`, `failed_eof`, `failed_encryption`, `failed_protocol`, `failed_io` | Frozen taxonomy; `ok` = joined and connected at deadline (incl. recovered drops under `--proxy-restart-hint`) |
| `bot_observed_keepalive_gaps.interval.*` | Time between successive keepalive packets **as received by each bot** | ⚠️ **MSPT proxy, NOT server MSPT.** Server MSPT (mean/p50/p95/p99/max every-tick, R-B4 via `/tick query`) is not measured by this harness yet |
| `packets.*` | Totals across bots: received frames, `LevelChunkWithLight` packets, keepalives answered, position syncs, movement packets sent | Receive-counting per R-B3 |
| `continuity.disconnects_observed` / `reconnects` | Drops observed by bots; successful fresh-login reconnects under `--proxy-restart-hint` | Bot-observed continuity only |
| `bot_process_rss_bytes`, `server_rss.*` | Linux `VmRSS` (bot process at end; server every 2 s) | `null` / "RSS n/a" on Windows and other non-Linux OSes |

Not yet measured by this harness (R-B4/R-B5 items): server MSPT/TPS,
idle RSS/CPU over 30 s empty-ticking, per-player out-KB/s, RTT p95,
chunks/s/bot streaming rates, chunk-wait/full-view percentiles, missed/hole
percentages, rubber-band teleports, CPU-ms/chunk. These need either
server-side instrumentation or a richer bot; they are **not** approximated
by the proxies above.

## Scenario catalogue

Implemented in `rad-tools bench loadbot` today:

| Scenario | How |
|---|---|
| Startup readiness (warm) | `--measure-start` against a running server |
| Idle soak | `--mode idle --duration N` (keepalive-answering only) |
| Walk soak | `--mode walk` (deterministic small movements around spawn) |
| Join storm | `--bots N` simultaneous launches (no stagger by design) |
| Proxy-restart continuity (bot-observed) | `--proxy-restart-hint` during an operator-driven backend restart |
| Server/bot RSS sampling | `--server-pid` (Linux only; `n/a` on Windows) |

Planned, **not implemented** (R-B5 floor and beyond): redstone clocks,
500-cow / 4,000-animal farms, 2,000-monster hunt, 400-villager village,
2,000 dropped items, 1,024 hoppers, TNT chains, fluids, bulk light toggles,
save-flush, 101×101 pregen, weak-hardware 1c/1GiB sprint+flight (R-B7),
flying delivery, spread-out 100/250/500, staggered join ramp 100→5000,
behaviour-matched vanilla/Paper pairs (R-B1 adjudication needs reference
servers), tick-exact golden parity gates (R-B8). None of these numbers
exist yet; do not quote targets from external projects as if measured here
(spec §7.6). (The publication gate vs last-published band, R-B6, is
implemented — see below — but its thresholds are uncalibrated defaults and
no published history is committed yet.)

## Results (real runs, 2026-12-15)

Environment: Windows dev workstation, AMD Ryzen 9 9900X3D, 32 GiB RAM,
**debug** profile (`cargo build -p rad-server -p rad-version-26-3 -p
rad-tools`), server config: loopback free port, flat peaceful creative
world (`world-bench17`, seed field 42), view=sim=4, compression off,
`max_concurrent_logins = 200`, offline/direct. Server auto-installed its
version package on first start in the temp dir (downloads JRE + Mojang
server.jar reports + release version library; requires network + EULA
acceptance in the temp dir). JSON reports were written per run; the
numbers below are transcribed from those files.

| Run | Bots × duration | Connected | Join latency p50 / p95 / max (ms) | Join ramp | Keepalive gaps p50 (n) | Packets recv / chunks / keepalives / moves | Outcome |
|---|---|---|---|---|---|---|---|
| idle-10 | 10 × 20 s, `--measure-start` | 10/10 (100%) | 96.7 / 102.0 / 102.0 | 102.4 ms | n/a (n=0; 1 keepalive/bot in 20 s) | 7315 / 810 / 10 / 0 | `ok` |
| walk-10 | 10 × 20 s, `--mode walk` | 10/10 (100%) | 4.4 / 4.8 / 4.8 | 4.9 ms | 15003.1 ms (n=10) | 45440 / 810 / 20 / 750 | `ok` |
| storm-100 (superseded harness timeout) | 100 × 30 s simultaneous | 1/100 (1%) | 19.3 (n=1) | 19.3 ms | n/a (n=0) | 1503 / 81 / 1 / 0 | `failed` (99× `failed_io`) |
| storm-100 | 100 × 30 s simultaneous, 5 s IO timeout | 22/100 (22%) | 3757.3 / 3953.6 / 3960.3 | 3962.3 ms | n/a (n=0) | 37192 / 1782 / 22 / 0 | `failed` (78× `failed_io`) |

Readings and caveats:

- `measure-start` on the warm server: **1.8 ms** (1 attempt) — a ping
  round-trip, not cold startup.
- Server keepalive interval observed by bots: **15.003 s** (p50 over
  10 gaps in walk-10); a 20 s idle run therefore sees ~1 keepalive/bot and
  usually **zero** inter-keepalive gaps — hence `n=0` above. Use
  `--duration ≥ 35` for gap percentiles.
- Walk mode sent 750 movement packets (75/bot ≈ 4/s) with zero kicks or
  rubber-bands observed, 10/10 connected.
- **Join storm is the headline finding:** 100 *simultaneous* joins against
  the debug server mostly fail. The server log repeatedly shows
  `outbound_closed_during_initial_chunks` ("player disconnected before
  completing join") and the remaining bots time out in login
  (`failed_io`, OS error 10060). With the harness's original 1 s IO
  timeout only 1/100 joined; raising the bot IO timeout to the client
  default 5 s (login packets can take >1 s under storm load) improved this
  to 22/100 with ~3.8 s median join latency for those that made it. Either
  way this is a server-side storm-tolerance result in a **debug** build on
  a shared dev machine — re-measure in release before drawing conclusions,
  and see R-B5 "join storm (rate+burst)" for the staggered variants still
  to implement.
- RSS: **not measured** on this Windows host (`RSS n/a`, samples=0) for
  both bot process and `--server-pid` server sampling — by design, since
  `windows-sys` is not a RadTools dependency and no fake numbers are
  emitted. Reproduction on Linux will populate `VmRSS` values.

### Reproduction

```powershell
# 1. Build (debug is enough to reproduce the table above)
cargo build -p rad-server -p rad-version-26-3 -p rad-tools

# 2. Stage a fresh temp world dir (%TEMP%\opencode\radbench17), then:
#    server.toml: bind_addr="127.0.0.1:<free-port>", forwarding_mode="none",
#      allow_direct_lan=true, view_distance=4, simulation_distance=4,
#      game_mode=2, level_name="world-bench17", world_type="flat",
#      world_seed=42, difficulty="peaceful", compression_threshold=-1,
#      max_concurrent_logins=200, autosave_interval_secs=0 (see git history
#      of this file's first results run for the exact file used)
#    eula.txt: "eula=true"   (first start auto-installs the version package)
#    rad.properties: "auto-update=false"
# 3. Start the server headless and wait for the port to accept:
target\debug\rad-server.exe --nogui   # run with cwd = stage dir

# 4. Bot scenarios (same machine, loopback):
target\debug\rad-tools.exe bench loadbot --target 127.0.0.1:<port> --bots 10 --duration 20 --mode idle --measure-start --server-pid <server-pid> --out results-10.json
target\debug\rad-tools.exe bench loadbot --target 127.0.0.1:<port> --bots 10 --duration 20 --mode walk --out results-walk10.json
target\debug\rad-tools.exe bench loadbot --target 127.0.0.1:<port> --bots 100 --duration 30 --mode idle --server-pid <server-pid> --out results-100.json
```

Cold-start readiness: start loadbot with `--measure-start` *before*
starting the server, in the same stage dir, to measure first-attempt →
first status-ping success across server boot. Warm-server runs (as above)
report only ping latency.

## Caging, validity, and publication gate

`scripts/bench-run.sh` is the reproducible entry point (it wraps
`rad-tools bench loadbot`; `benchmarks/README.md` documents the contract):

- **Caging (Linux):** probes
  `systemd-run --user --scope -p CPUQuota=400% -p MemoryMax=8G /bin/true`
  and runs loadbot in that scope only when the probe succeeds. Any other
  host (Windows dev machine, container without a systemd user session)
  falls back to an uncaged run with a loud stderr warning; the JSON records
  `bench_run.caging` either way. There is no Windows caging equivalent in
  this harness — Windows numbers are uncaged dev measurements.
- **Validity:** the runner samples the 1-minute load average from
  `/proc/loadavg` before and after the run and stamps `validity: "invalid"`
  when load/cores exceeds 1.0 on either sample (shared CI runners can trip
  this legitimately), `"valid"` when sampled within limits, and
  `"unknown"` off Linux. A run whose loadbot JSON is missing is not stored.
- **Result store:** each run is wrapped (loadbot JSON preserved, plus a
  `bench_run` envelope with scenario, hardware baseline, validity, host
  load, caging, git sha, loadbot exit code) and written to
  `benchmarks/results/runs/<timestamp>-<scenario>.json`, copied to
  `benchmarks/results/latest.json`, and appended to the bounded
  `benchmarks/results/history.json` (newest 100 by default). Generated files
  are never hand-edited.
- **Gate:** `scripts/bench-gate.sh` evaluates `latest.json` against
  `benchmarks/gate.toml` and the published history: validity, hardware
  baseline match, allowlisted errors, headline band vs the last published
  run, regression band vs the median of the last three (noise floor also
  required to block), and replicate spread. It exits non-zero and prints
  every blocking reason when publication would be refused. The
  `loadbot-gate` job in `.github/workflows/bench.yml` runs a walk-10
  scenario end to end and then this gate, uploading `benchmarks/results/`
  as the `loadbot-results-<sha>` artifact.

### Results history

Machine-readable history lives in `benchmarks/results/` (`runs/`,
`latest.json`, `history.json`) — see `benchmarks/README.md`. No published
history is committed yet: the first stored run for a scenario skips the
bands (noted by the gate), and committing a published `history.json` is
what arms the headline/median-of-3 comparisons in CI. The numbers in the
*Results* table above predate the store and remain hand-transcribed from
their original per-run JSON files; future published numbers should be
transcribed from `benchmarks/results/` envelopes, never re-typed from
console output.

### Needed loadbot flags (RadTools-owned, not yet implemented)

The runner stamps scenario/baseline and validity itself, but honest
in-JSON measurement still needs RadTools-side support, reported here
rather than edited from this change:

- `--scenario <id>` and `--hardware-baseline <name>` inside the loadbot
  JSON (today only the runner envelope carries them).
- `--replicates N`: run the scenario N times in-process and emit per-
  replicate metrics + spread, instead of relying on repeated invocations.
- Host-load and cgroup profile/throttle counters in the JSON (the runner
  stamps load and cage settings, but not kernel throttle counters).
- Server-side MSPT/TPS and idle RSS/CPU metrics (R-M1/R-M2/R-M7, R-B4):
  today only the bot-observed keepalive-gap proxy and optional Linux
  server RSS sampling exist, which is why `ceilings` in `gate.toml` are
  disabled.

## Limitations

- Windows RSS is `n/a` (see above); Linux `/proc` sampling is implemented
  but unmeasured on this host.
- No cgroup caging on this Windows dev machine (R-B2 deviation; the Linux
  runner path exists but is unmeasured here) and debug-profile numbers
  only — release + caged reruns are required before any cross-server
  comparison (R-B1). Windows runs are stamped `validity: unknown`.
- Keepalive-gap percentiles need ≥35 s runs (15 s keepalive interval);
  short runs legitimately report `n=0`.
- Bots join simultaneously (storm) with no stagger option yet; staggered
  ramp scenarios from R-B5 are not implemented.
- `--proxy-restart-hint` measures bot-observed drops/reconnects only; the
  seamless-restart guarantee itself lives in the `rad-proxy` tests.
- The server in the results above was stopped after measurement
  (process terminated; its stdin was redirected, so console `stop` was
  unavailable — temp world, autosave disabled, no data depended on).

## Publication gate

`benchmarks/gate.toml` holds the publication-gate configuration
(clean-room spec §8.4 / B6), documented field by field in the file and in
`benchmarks/README.md`: validity rule, headline band vs the last published
run, regression band vs the median of the last three runs on the same
hardware baseline, noise floors, maximum repeat spread, a known-error
allowlist (currently empty — the debug join-storm `failed_io` failure
stays blocking), per-scenario widenings, and disabled R-M1/R-M2 ceilings.
`scripts/bench-gate.sh` is the evaluator; the thresholds are initial
**uncalibrated** defaults carried from the skeleton shape, to be
recalibrated from repeated runs on one pinned lane. A run is published
only when every check passes; otherwise nothing is published and the
reasons are printed. The machine-readable store (`benchmarks/results/`)
is wired through `scripts/bench-run.sh` and CI; a *generated* human report
(spec B7) is not implemented yet — this document is still edited by hand
for prose numbers, transcribed from stored envelopes.
