# RadByte architecture

Workspace layout of the RadByte Minecraft server/proxy ecosystem. For
per-topic detail see the linked documents (`RADPROXY.md`, `RADON_API.md`,
`VERSION_ARCHITECTURE.md`, `RADCLIENT_ARCHITECTURE.md`, `OPERATIONS.md`).

## Top-level crates and directories

| Path | Contents |
| --- | --- |
| `RadCore/` (`rad-core`) | Shared foundations: protocol/packets (`src/packet`, `src/protocol`), security, app launcher/CLI (`src/app`), console UI, codecs, config helpers, hot-upgrade and auto-update machinery, headless client (`src/client.rs`). |
| `RadProxy/` (`rad-proxy`) | `RadProxy` binary: multi-version L7 proxy / traffic filter in front of backend servers. See below. |
| `RadLimbo/` (`rad-limbo`) | `RadLimbo` binary: ultra-lightweight limbo/waiting-room server (protocol 777). |
| `RadServer/` (`rad-server`) | `RadServer` host launcher: verifies and dynamically loads the native Minecraft version library (DLL) and hands it `RadServerStartOptions`. |
| `RadVersions/` | Version packages: `common/` (`rad-version` descriptors/capabilities), `v26_3/` (the 26.3 version implementation loaded by `RadServer`; self-contained, with its anvil/light/worldgen code inlined under `src/world_core/`), and `v26_4/` (26.4 skeleton). Every version package in `RadVersions/` is fully self-contained and isolated — there is no shared `rad-world` crate. |
| `RadON/` | RadON plugin system: `abi/`, `sdk/`, `compat-horizon/` (see RadON section). |
| `RadTools/` | `rad-tools` CLI (oracle/build tooling). |
| `RadBridge/` | Bridge helpers between components. |
| `docs/` | Project documentation; finished plans live in `docs/archive/`, open plans in `docs/plans/`. |
| `config/`, `deploy/`, `examples/`, `scripts/`, `tools/`, `versions/` | Deployment samples, examples, scripts and user-installed version data (the latter is runtime data, not shipped game assets). |

There is currently no top-level `RadByte/` or `RadClient/` crate or
directory in the tree. `RadClient` is a planned graphical client:
`RADCLIENT_ARCHITECTURE.md` describes its module boundaries, and the
prepared foundations are `rad-core::client` (headless network client) and
the `rad-version` descriptors in `RadVersions/common/`.

## Binaries and unified CLI

`RadProxy`, `RadLimbo` and `RadServer` share one command-line surface
(parsed dependency-free via `rad_core::app::launcher::parse_launcher_cli_args`
plus `rad_core::cli::resolve_config_path`):

- `--version`, `-V` — print `<Name> <version>` and exit 0.
- `--help`, `-h` — print usage (including the flags below) and exit 0.
- `--config <path>` (also `-c <path>` / `--config=<path>`) — configuration
  file; defaults are `proxy.toml`, `limbo.toml` and `server.toml`.
- `--check-config` — load/validate the selected configuration through the
  binary's normal loader and exit (0 = valid, 1 = invalid, error on
  stderr) without binding ports or starting the server. For `RadProxy` /
  `RadLimbo` the loader is `load_or_create`, so a missing file is created
  with defaults and reported as such. `RadServer`'s host does not parse
  `server.toml` itself (the version DLL consumes it), so its check mode
  verifies the file exists and is syntactically valid TOML / `key=value`
  properties.

## RadProxy layout

`RadProxy/src/main.rs` owns process startup (launcher CLI, config load,
Radon scan, keypair, listener/worker orchestration — thread-per-core on
Unix with cgroup-aware worker counts, multi-thread elsewhere, plus hot
upgrade). Supporting modules: `config/` (proxy configuration),
`net/` (streams/codec), `metrics/`, `radon/` (Radon host integration),
`auto_update.rs`, and `proxy/` (the data plane).

### `proxy/` data plane

- `mod.rs`, `auth.rs` (online-mode auth / keypair), `routing.rs`
  (backend routing), `plugin_msg.rs`, `upgrade.rs` (hot-upgrade session
  adoption snapshots), `tests.rs`.
- `reconnect/` — modular reconnect engine for backend restarts, selected
  by `reconnect_mode` in `proxy.toml`:
  - `silent.rs` — *Silent Configuration Replay* (`ReconnectMode::Seamless`,
    default): the player never leaves `Play` and sees no
    `StartConfiguration`; any registry/pack/mod change, unknown challenge
    or backend error falls back silently to fast-reconfigure.
  - `fast_reconfig.rs` — *Fast reconfigure*
    (`ReconnectMode::FastReconfigure`): standard `StartConfiguration`,
    accelerated by running the client handshake and backend login in
    parallel. No transcript/UI state is allocated in this mode.
  - `transcript.rs` — captured Configuration-phase transcript replayed by
    the silent path; `ui_tracker.rs` — tracks Play-phase UI state
    (tab/bossbars) so stale UI is cleaned up after a silent reconnect;
    `protocol_ids.rs` — per-protocol packet-id mapping for replay.
- `login/` and `play/` submodules (Wave 10 split of the former
  `login.rs` / `play.rs`):
  - `login/mod.rs`, `login/handshake.rs`, `login/hold.rs`,
    `login/adopted.rs` — handshake handling, holding players during
    backend (re)connects, and adopted/hot-upgraded sessions.
  - `play/mod.rs`, `play/client_pump.rs`, `play/backend_pump.rs`,
    `play/commands.rs`, `play/bungee.rs` — client→proxy and
    backend→proxy packet pumps, play-phase commands, and BungeeCord-style
    plugin messaging.

## RadON plugins

RadON is the extension system (declarative TOML manifests, sandboxed
`*.wasm` guests, and native guests) emphasised in `RADON_API.md`. The
consolidated layout under `RadON/`:

- `abi/` (`radon-abi`) — minimal-dependency `#[repr(C)]` ABI contract:
  `RadonHeader` / `.radon` package format (`RADON_ABI_VERSION`), the
  native host contract (`RadonHost` handle/vtable, capabilities,
  `RadonPlugin` lifecycle in `host`), and the WASM guest SDK surface
  (`wasm`). A legacy `v1` path shim (`radon_abi::v1::*`) mirrors the
  former `RadAPI` surface so hosts can migrate by path replacement; the
  `ProxyRadon`/`ServerRadon` traits stay in their hosts because they
  depend on `rad-core` packet types.
- `sdk/` (`radon`) — safe Rust developer SDK for plugin authors (native +
  `wasm32`), re-exporting `radon_abi` as `radon::abi`; includes the
  worldgen-guest ABI (`radon_worldgen_chunk` etc.) resolved through the
  host import `radbyte.rad_resolve_block`.
- `compat-horizon/` (`radon-compat-horizon`) — standalone (non-workspace)
  crate: an optional clean-room, source-level shim for porting Horizon
  server mods to RadON WASM guests (`wasm-shim` / `native-shim` /
  `worldgen` features; `radon_on_*` export generator and `rad_*`
  host-import bindings on the guest side).

Hosts (`RadProxy`, `RadServer`) load `.radon` packages / WASM modules
under fuel and memory limits; see `RADON_API.md` and `RADON_CONFIGS.md`.

## Operations: toolchain, gates and deployment artifacts

- Toolchain: `rust-toolchain.toml` is the single pin (channel,
  components, wasm target). Workflows read it through
  `scripts/rust-toolchain-env.sh`; `scripts/check-toolchain-pin.sh`
  rejects any workflow that hardcodes a version again.
- Tests: `.config/nextest.toml` holds the `default`, `ci` and `nightly`
  cargo-nextest profiles (zero retries everywhere; CI writes JUnit to
  `target/nextest/ci/junit.xml`). `ci.yml` keeps `cargo test` as a
  fallback when nextest cannot be installed; `scripts/pre-push.sh`
  mirrors the fast gates locally.
- Provenance: `provenance.toml` is the data manifest; the CI gate
  `scripts/check-provenance.sh` validates its shape, rejects tracked
  `versions/`, `*.jar` and `*.mca` files, compile-time embedding and
  foreign headers, and requires every tracked data file to be listed.
- Supply chain: `deny.toml` denies unknown registries and git sources,
  wildcard requirements (except named workspace path deps) and yanked
  crates; advisory ignores must carry a reason and a revisit trigger
  (`scripts/check-deny-ignores.sh`).
- Release: `scripts/release-meta.sh` checks tag/workspace-version
  consistency before any build; `scripts/check-release-assets.sh` gates
  publishing on a complete, manifest-verified asset inventory.
- Upstream Minecraft pin: the nightly
  `scripts/check-minecraft-version.sh` compares the RadCore pin with
  Mojang's version manifest. `scripts/minecraft-version-map.txt` maps the
  pin to a different upstream id when the version schemes diverge (the
  file is empty while both use the same id), and a pin that is absent
  from the manifest's release list counts as outdated instead of being
  compared across schemes with `sort -V`.
  `scripts/test-check-minecraft-version.sh` proves the matching, newer
  and absent cases offline with synthetic manifests.
- Benchmarks: methodology and results live in `BENCHMARKS.md`; the
  publication gate skeleton is `benchmarks/gate.toml`.

## Deployment artifacts

| Artifact | Where | Notes |
| --- | --- | --- |
| Docker images | `Dockerfile` | `server`/`proxy`/`limbo` targets; static musl on scratch, non-root 10001, `/data` volume, honest `--version` healthcheck. |
| Linux installer | `scripts/install.sh` | Verifies `SHA256S` fail-closed, smoke-tests, rolls back, installs a hardened systemd unit. |
| Launcher jar | `RadLauncherJar/` | Starter jar that downloads and SHA-256-verifies the native binary; built by `build.sh`. |
| Panel eggs | `deploy/egg-*.json` | One PTDL_v2 egg per component. |
| Release workflow | `.github/workflows/release.yml` | Builds every target, the `SHA256S` manifest, the optional Ed25519 signature and Docker images. |

## Config profiles (gap)

`config/templates/` currently ships per-key templates only; there is no
profile selector (vanilla/balanced/performance) in the binaries yet.
When it lands, precedence must be environment > file > profile, empty
environment values must be ignored, and a literal `default` must leave
the file's value in effect. Until then, treat the templates as the
documented defaults and do not invent profile names in docs.
