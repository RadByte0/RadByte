# RadByte Phase 0 Repository Audit & Completion Matrix
Baseline: `v0.6.2` (`de17561`) | Reference Plan: [FULL_COMPLETION_PLAN.md](file:///c:/Users/maksi/Documents/Projects/radbyte/docs/archive/FULL_COMPLETION_PLAN.md)

## 1. Supported Platforms & Deployment Modes

- **Operating Systems & Architectures:**
  - Windows `x86_64` (`x86_64-pc-windows-msvc`) — verified locally + GitHub Actions `windows-latest`.
  - Linux `x86_64` (`x86_64-unknown-linux-gnu`) — verified via GitHub Actions `ubuntu-latest`.
- **Deployment Modes:**
  - Direct `RadServer` (`--nogui` / interactive TUI / Pelican/Pterodactyl egg)
  - `RadProxy` → `RadServer` + `RadLimbo` (forwarding modes: `none`, `legacy`, `bungeeguard`, `modern`; optional HAProxy & Prometheus `/metrics` + `/health`)

---

## 2. Workspace Crate & Tooling Inventory

| Project | Path | Role & Owner Scope | Current Status | Automated Evidence | Remaining / Blocked |
|---|---|---|---|---|---|
| `rad-core` | `RadCore/` | Protocol 777 packets, VarInt/NBT/AES-CFB8, forwarding, `rad.properties` auto-update & `ConsoleUi` | `VERIFIED` | 65 unit tests + 3 doctests (`codec`, `nbt`, `types`, `auto_update`, `lib`), `protocol_bench.rs` | Live-client wire capture `[!]` |
| `rad-api` | `RadAPI/` | Host/guest plugin ABI (`v1`/`v2`), WASM guest runtime contract | `VERIFIED` | 2 unit tests (3 with `--all-features`) + compiled guest examples | — |
| `rad-proxy` | `RadProxy/` | Multi-mode MC proxy, forwarding, HAProxy, seamless restart, Radons, metrics | `PARTIAL` | 41 unit/E2E tests + `performance_baseline_proxy_concurrent_status` (`7.39ms`) | Live-client `[!]`; resource-pack passthrough documented |
| `rad-limbo` | `RadLimbo/` | Waiting-room & fallback server; tracks Radon manifests (does not run WASM) | `PARTIAL` | 8 unit/E2E tests (incl. `e2e_limbo_malformed_frame_and_reload`) | Live-client login/spawn/chat `[!]` |
| `rad-server` | `RadServer/` | Launcher, EULA, version install/selection (`rad.properties`), DLL host | `PARTIAL` | 4 unit tests (1 ignored) + 1/7 `headless_wire_e2e` (6 `NOT RUN` without staged `versions/26.3`) | Staged Mojang data E2E (`NOT RUN`) & live-client `[!]` |
| `rad-version` | `RadVersions/common/` | Shared version-module ABI & world-compatibility contracts | `VERIFIED` | 4 unit tests (`shapes`, `backup_world_dir`, `world_compatibility`) | — |
| `rad-version-26-3` | `RadVersions/v26_3/` | MC 26.3 (`777`) game loop, Anvil `.mca`, entities, survival, XP, Anvil, Brewing, Enchanting, Villagers, Scoreboards, Advancements, Loot/Functions | `PARTIAL` | 87 unit tests + `performance_baseline_chunkgen` (`75.84ms` / 25 chunks) | Full 26.3 seed/screen-packet parity & live-client `[!]` |
| `rad-tools` | `RadTools/` | Release packaging, version-package validation, provenance audit CLI | `VERIFIED` | 4 unit tests (`stage`, `notes`, `version_package::create`, `provenance::audit`) | Release-artifact smoke test & legal sign-off `[!]` |
| Examples / Ops | `examples/`, `config/`, `deploy/`, `dist/scripts/`, `.github/workflows/` | Guest Radon examples, TOML/properties templates, Pterodactyl eggs, PS1 scripts, Windows+Linux CI | `PARTIAL` | `compiled_wasm32_guest_radon_works` (Proxy & Server), Windows `fmt`/`clippy`/`test`/`doc` | Native Linux full test run & legal provenance `[!]` |

---

## 3. Externally Blocked Tasks (`[!]`)

1. **Real Minecraft Java `26.3` Client Validation:** Direct `RadServer`, `RadProxy`, `RadLimbo` switching/fallback, gameplay/containers/commands, and Mojang online authentication.
2. **External Panel / Multi-Hour Soak:** Reproducing the `~0.18%` CPU reading in the user's external panel and running a multi-hour live-client soak.
3. **Legal & Redistribution Review:** Resolving provenance/licensing for `RadCore/data/mc777/*.json` and `RadCore/src/packet/configuration_static_tags.rs` (`docs/PROVENANCE_CLEAN_ROOM.md`).
