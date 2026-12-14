<div align="center">

# RadByte

### High-Performance Rust Ecosystem for Minecraft Java

**Modular Minecraft Java server, L7 reverse proxy, limbo, and WebAssembly/native plugin stack — written in Rust.**

[![Latest Release](https://img.shields.io/github/v/release/RadByte0/RadByte?style=for-the-badge&color=E87D0D&cacheSeconds=300)](https://github.com/RadByte0/RadByte/releases/latest)
[![Minecraft Java](https://img.shields.io/badge/Minecraft%20Java-26.3-52A535?style=for-the-badge)](#components)
[![Platform](https://img.shields.io/badge/Platform-Windows%20%7C%20Linux%20%7C%20macOS-lightgrey?style=for-the-badge)](#quick-start)
[![License: MIT / Apache-2.0](https://img.shields.io/badge/License-MIT%20%2F%20Apache--2.0-blue?style=for-the-badge)](#license)
<br>
[![Ko-Fi](https://img.shields.io/badge/Ko--fi-F16061?style=for-the-badge&logo=ko-fi&logoColor=white)](https://ko-fi.com/anarchbyte)
[![Buy Me A Coffee](https://img.shields.io/badge/Buy%20Me%20A%20Coffee-FFDD00?style=for-the-badge&logo=buy-me-a-coffee&logoColor=black)](https://buymeacoffee.com/anarchbyte)

[Quick Start](#quick-start) • [Why RadByte?](#why-radbyte) • [Components](#components) • [Key Features](#key-features) • [Configuration](#configuration) • [Building from Source](#building-from-source) • [Contributors](https://github.com/RadByte0/RadByte/graphs/contributors)

</div>

---

Run a native Minecraft Java server (**RadServer**), put a fast L7 reverse proxy in front of **Vanilla**, **Paper / Purpur / Folia**, **Fabric**, or **RadServer** (**RadProxy**), keep players connected across backend restarts without kicks or reconfiguration screens, and extend your stack with sandboxed WebAssembly or signed native **RadON** plugins — all from single-binary launchers with an interactive terminal UI and ready-to-import Pelican/Pterodactyl eggs.

> [!NOTE]
> **Project status:** Currently ships a native version library for Minecraft Java **26.3** (with additional versions supported through loadable `rad-version` modules). Survival gameplay parity is in active development. Version data and some existing code have unresolved provenance — see the [provenance audit](docs/PROVENANCE_CLEAN_ROOM.md) before redistributing.

---

## Why RadByte?

RadByte replaces heavy, GC-bound Java infrastructure with native Rust binaries while staying compatible with existing **Vanilla**, **Paper**, and **Fabric** backends.

| Feature | RadByte | Traditional Java Stack (Paper / Velocity) |
| :--- | :--- | :--- |
| **Runtime & Footprint** | **Native Rust binaries** (~40–70 MiB proxy RSS, zero JVM GC pauses) | JVM heap + GC tuning |
| **Backend Restarts** | **`seamless` mode** (Silent Configuration Replay, no "Reconfiguring…" screen) + **`fast_reconfigure`** fallback | Player kick or full client reconfiguration |
| **Proxy Upgrades** | **Zero-downtime Unix hot-upgrade** (live TCP FD + AES-CFB8 cipher handoff) | Disconnects all connected players |
| **World Generation** | **Parallel Rust worldgen** (~2.2 ms/chunk Overworld) + async Anvil I/O | JVM chunk generation |
| **Plugins & Extensions** | **RadON v2** (`wasmtime` sandboxed WASM + Ed25519-signed native + `compat-horizon`) | JVM JARs with unrestricted host access |
| **Deployment & Updates** | **Single native binary**, interactive TUI wizard, fail-closed `SHA256S` (+ `SHA256S.sig`) auto-updater, Pelican/Pterodactyl eggs | Manual JAR + JRE management |

---

## Components

| Component | What it does | Requirements |
| :--- | :--- | :--- |
| **RadServer** | Version-agnostic host launcher loading native `rad-version` libraries (currently MC 26.3) with automatic Mojang `--reports` setup | Auto-fetches portable Adoptium JRE on first run |
| **RadProxy** | L7 Minecraft proxy with hostname routing, Velocity Modern / BungeeGuard / Legacy forwarding, Unix hot-upgrades, `seamless` / `fast_reconfigure` restart holding, Prometheus `/metrics`, and RadON hooks | No Java needed |
| **RadLimbo** | Ultra-lightweight fallback & waiting-room server with status caching and Bearer-protected metrics | No Java needed |
| **RadON** | Unified v2 plugin system (`radon-abi`, `radon` SDK, `wasmtime` sandbox, Ed25519-signed native `.radon`, batch `rad_worldgen_chunk`, clean-room `compat-horizon`) | Optional (loaded from `radons/`) |
| **RadBridge** | Universal Java 8–27 plugin/mod (MC 1.7.2–latest) signalling graceful backend restarts (`rp:r`) to `RadProxy` | Java server / proxy |
| **RadTools** | CLI for release staging, Ed25519 `release keygen` / `sign` / `verify`, and `.radon` packaging | Developer / CI tool |

---

## Quick Start

No manual compilation required — grab the latest pre-built binaries from the **[Releases page](https://github.com/RadByte0/RadByte/releases/latest)** (`x86_64` for Intel/AMD, `aarch64` for ARM64, and `linux-musl` for Alpine/Docker).

### Windows, Linux & macOS (Interactive Terminal)
1. Download **`rad-server`**, **`rad-proxy`**, or **`rad-limbo`** for your OS and architecture.
2. Place each executable in its own folder and run it.
3. On first launch, an **interactive arrow-key setup wizard** opens right in your terminal:
   - **RadServer:** Pick a release from the dropdown (`/` to search), toggle older releases or **Auto-update**, accept the [Minecraft EULA](https://aka.ms/MinecraftEULA) (or pick a local `import/` folder), and hit **Install & Start Server**. RadServer automatically fetches a portable Adoptium JRE if `java` isn't installed, runs Mojang's `--reports` generator, verifies the native `rad-version` library via SHA-256, and cleans up temporary files.
   - **RadProxy / RadLimbo:** Configure Listen IP, Port, Backend Address, Forwarding Mode, and Auto-update, then hit **Save & Start**.

### Pelican / Pterodactyl / Docker (`--nogui`)
Ready-to-import panel eggs are included in [`deploy/`](deploy/):
- [`deploy/egg-radbyte.json`](deploy/egg-radbyte.json) — **RadServer** (auto-installs via `EULA=true` and portable Java if missing)
- [`deploy/egg-radproxy.json`](deploy/egg-radproxy.json) — **RadProxy**
- [`deploy/egg-radlimbo.json`](deploy/egg-radlimbo.json) — **RadLimbo**

When running inside Pelican, Pterodactyl, Docker, or with `--nogui`, the interactive TUI is automatically disabled — giving you a clean startup banner, compact `[HH:MM:SS] INFO ...` logs, and full environment variable support.

> [!TIP]
> **Console Controls & Unified CLI Flags:**
> - Type commands in the bottom `> ` prompt: `help`, `version`, `tps` / `mspt` / `status`, `save-all`, `update`, `op`, `say`, `stop`.
> - Scroll logs inside the terminal with your **Mouse Wheel**, **`PgUp` / `PgDn`**, or **`↑` / `↓`**.
> - Unified flags across launchers: `--version` (`-V`), `--help` (`-h`), `--config <path>` (`-c`), `--check-config`, `--nogui`, `--no-auto-update`, `--local <dir>`, `--setup`.

---

## Key Features

* **Seamless Backend Restarts (`seamless` & `fast_reconfigure`):** Works with **Vanilla**, **Paper / Purpur / Folia**, **Fabric / FabricProxy-Lite**, and **RadServer**. Replays `Configuration` (`ClientInformation`, `minecraft:brand`, `KnownPacks`, `ResourcePackResponse`, Fabric `CustomPayload`), cleans up stale tab-list entries & bossbars before in-play `Login`, and automatically falls back to parallel `StartConfiguration` if mods, registries, or resource packs change.
* **Zero-Downtime Proxy Hot-Upgrades (Unix):** Transfers live client TCP sockets and AES-128-CFB8 cipher state across process restarts without dropping active player sessions.
* **High-Performance Native Data Plane:** AES-NI in-register CFB8, reusable `FramePeeker`, cgroup-aware thread-per-core workers on Linux, ~2.2 ms Overworld chunk generation, `Arc<ChunkColumn>` copy-on-write, spatial entity buckets, and off-tick async Anvil I/O.
* **RadON v2 Plugin System:** Sandboxed `wasmtime` WASM guests (fuel + epoch wall-clock deadlines + 16 MiB memory cap), Ed25519-signed native `.radon` packages, batch `rad_worldgen_chunk` ABI, and clean-room `compat-horizon` shim.
* **Fail-Closed Supply-Chain Auto-Updater:** Verifies downloaded binaries and `rad-version` libraries against `SHA256S` (and optional Ed25519 `SHA256S.sig`) before staging or replacing files.
* **Interactive Console UI & Observability:** Live per-thread CPU% and RAM header, internal log scrolling, Prometheus `/metrics` with Bearer token auth, and vanilla-clean `ops.json` / `whitelist.json` / `banned-players.json`.

---

## Configuration

Each launcher manages a grouped `config_version = 3` TOML file on first run (`proxy.toml`, `limbo.toml`, or `server.toml`) and validates it cleanly with `--check-config`:

| Option / Env Var | Description |
| :--- | :--- |
| `reconnect_mode = "seamless" \| "fast_reconfigure"` | `seamless` (default) replays `Configuration` silently without a "Reconfiguring…" screen; `fast_reconfigure` uses accelerated parallel `StartConfiguration`. |
| `seamless_restart = true \| false` | Holds players in-world on `RadProxy` when a backend server restarts or updates instead of kicking them. |
| `forwarding_mode = "modern" \| "bungeeguard" \| "legacy" \| "none"` | Player identity forwarding protocol used between `RadProxy` and backend servers. |
| `compression_threshold = 256` | Play packet compression threshold in bytes (`-1` disables compression). |
| `worker_threads = 0` | Worker thread count (`0` auto-detects; on Linux respects container cgroup CPU quotas). |
| `metrics_bearer_token` | Bearer token protecting the Prometheus `/metrics` HTTP endpoint. |
| `EULA=TRUE` | Accepts the Minecraft EULA in headless / Docker / Pelican environments (`RadServer`). |
| `RADBYTE_AUTO_UPDATE=true \| false` | Enables or disables the startup `SHA256S` auto-updater (`--no-auto-update` overrides). |

See [`config/templates/`](config/templates/), [`docs/OPERATING_LIMITS.md`](docs/OPERATING_LIMITS.md), and [`docs/DOCS_INDEX.md`](docs/DOCS_INDEX.md) for full configuration references.

---

## Building from Source

### Prerequisites
Install a recent stable [Rust](https://rustup.rs/) toolchain (Edition 2024) and a native C/C++ linker for your platform.

### Compile & Test
```bash
cargo build --workspace --release --locked
```

Verification checks:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo deny check
```

<details>
<summary><b>Architecture Overview</b> (for contributors)</summary>

* **`RadCore/`** — Protocol codecs, packets, AES-NI crypto, CLI/TUI (`console_ui`, `setup_ui`), and fail-closed `SHA256S` / Ed25519 auto-update primitives.
* **`RadProxy/`** — Modular L7 proxy with `login/` (`handshake`, `hold`, `adopted`), `play/` (`client_pump`, `backend_pump`, `commands`, `bungee`), `reconnect/` (`silent`, `fast_reconfig`, `transcript`, `ui_tracker`), HAProxy, hot-upgrades, and `wasmtime` RadON host.
* **`RadLimbo/`** — Lightweight waiting-room server with status caching and metrics auth.
* **`RadServer/`** — Version-agnostic host launcher, Mojang `--reports` installer, portable JRE fetcher, and dynamic `rad-version` loader.
* **`RadVersions/`** — Version descriptors (`common/`) and native Minecraft implementations (e.g. `v26_3/`).
* **`RadON/`** — Unified v2 plugin ecosystem: `abi/` (`radon-abi`), `sdk/` (`radon`), and `compat-horizon/` (clean-room source shim).
* **`RadBridge/`** — Universal Java 8–27 plugin/mod for graceful backend restarts.
* **`RadTools/`** — Release staging, Ed25519 `release keygen`/`sign`/`verify`, and `.radon` packaging CLI.

See [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) for full module boundaries.

</details>

---

## License

Licensed under **MIT OR Apache-2.0**; see [LICENSE-MIT](LICENSE-MIT) and [LICENSE-APACHE](LICENSE-APACHE). Third-party dependencies retain their own licenses; see [the provenance audit](docs/PROVENANCE_CLEAN_ROOM.md) and [dependency inventory](docs/legal/DEPENDENCY_LICENSES.md).

If RadByte helps your server or project, consider supporting AnarchByte via [Ko-fi](https://ko-fi.com/anarchbyte), [Buy Me a Coffee](https://buymeacoffee.com/anarchbyte), or [GitHub Sponsors](https://github.com/sponsors/AnarchByte0).

<sub>NOT AN OFFICIAL MINECRAFT PRODUCT. NOT APPROVED BY OR ASSOCIATED WITH MOJANG OR MICROSOFT.</sub>
