# RadByte Phase 0 Repository Audit & Completion Matrix
Baseline: `v0.6.2` (`de17561`) | Reference Plan: [FULL_COMPLETION_PLAN.md](file:///c:/Users/maksi/Documents/Projects/radbyte/docs/FULL_COMPLETION_PLAN.md)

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
| `rad-core` | `RadCore/` | Protocol 777 packets, VarInt/NBT/AES-CFB8, forwarding, `rad.properties` auto-update & `ConsoleUi` | `PARTIAL` | 60+ unit tests, 3 doctests, `protocol_bench.rs` | Phase 2 fuzz/boundary audit & API docs |
| `rad-api` | `RadAPI/` | Host/guest plugin ABI (`v1`/`v2`), WASM guest runtime contract | `PARTIAL` | 2 unit tests + compiled guest examples | Phase 3 full ABI/lifecycle/permission audit |
| `rad-proxy` | `RadProxy/` | Multi-mode MC proxy, forwarding, HAProxy, seamless restart, Radons, metrics | `PARTIAL` | 41 unit/E2E tests + `status_load_bench.rs` | Phase 4 resource-pack decision & live client `[!]` |
| `rad-limbo` | `RadLimbo/` | Waiting-room & fallback server; tracks Radon manifests (does not run WASM) | `PARTIAL` | 7 unit/E2E tests | Phase 5 live-client & slow-client tests `[!]` |
| `rad-server` | `RadServer/` | Launcher, EULA, version install/selection (`rad.properties`), DLL host | `PARTIAL` | 4 unit tests + 6 `headless_wire_e2e` | Phase 6 launcher/setup audit & live client `[!]` |
| `rad-version` | `RadVersions/common/` | Shared version-module ABI & world-compatibility contracts | `PARTIAL` | Workspace build/clippy | Phase 6 shared ABI contract docs |
| `rad-version-26-3` | `RadVersions/v26_3/` | MC 26.3 (`777`) game loop, Anvil `.mca`, entities, survival, redstone, commands | `PARTIAL` | 71 unit/E2E tests + 2 `--ignored` benchmarks | Phase 8 full 26.3 parity (XP, Anvil, Enchanting, Villagers, etc.) & live client `[!]` |
| `rad-tools` | `RadTools/` | Release packaging, version-package validation, provenance audit CLI | `PARTIAL` | Workspace build/clippy | Phase 9 full CLI/package failure tests |
| Examples / Ops | `examples/`, `config/`, `deploy/`, `dist/scripts/`, `.github/workflows/` | Guest Radon examples, TOML/properties templates, Pterodactyl eggs, PS1 scripts, Windows+Linux CI | `PARTIAL` | `compiled_wasm32_guest_radon_works`, `RadByte CI` | Phase 9 & 11 clean-install & legal provenance `[!]` |

---

## 3. Externally Blocked Tasks (`[!]`)

1. **Real Minecraft Java `26.3` Client Validation:** Direct `RadServer`, `RadProxy`, `RadLimbo` switching/fallback, gameplay/containers/commands, and Mojang online authentication.
2. **External Panel / Multi-Hour Soak:** Reproducing the `~0.18%` CPU reading in the user's external panel and running a multi-hour live-client soak.
3. **Legal & Redistribution Review:** Resolving provenance/licensing for `RadCore/data/mc777/*.json` and `RadCore/src/packet/configuration_static_tags.rs` (`docs/PROVENANCE_CLEAN_ROOM.md`).
