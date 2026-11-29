# RadByte Production Readiness Plan
Starting point: `v0.6.0`, commit `2478470`.

## Status Legend
- `[ ]` Not started
- `[~]` Implemented but needs verification
- `[x]` Completed and verified
- `[!]` Blocked or requires external/manual testing

---

## PHASE 1 — REAL-CLIENT COMPATIBILITY (Critical)

- [ ] Start fresh RadServer, RadProxy and RadLimbo instances from a release package.
- [!] Connect a real Minecraft Java 26.3 client directly to RadServer. *(Requires external Minecraft Java 26.3 client)*
- [!] Connect the same client through RadProxy. *(Requires external Minecraft Java 26.3 client)*
- [!] Test connection to RadLimbo and switching back to RadServer. *(Requires external Minecraft Java 26.3 client)*
- [!] Test backend shutdown, fallback, restart and reconnect. *(Requires external Minecraft Java 26.3 client)*
- [!] Test movement, chat, commands, inventory, containers and disconnects. *(Requires external Minecraft Java 26.3 client)*
- [!] Test online authentication with a legitimate account. *(Requires external Mojang account + client)*
- [~] Test supported forwarding modes and document their required configuration. *(Headless/E2E verified in `RadProxy` & `RadVersions/v26_3`; real-client verification pending)*
- [ ] Create a client/backend compatibility matrix.
- [ ] Fix discovered bugs and add regression tests where practical.

## PHASE 2 — WORLD AND PLAYER DATA SAFETY (Critical)

- [~] Test clean shutdown while players and world simulation are active.
- [~] Test autosave, manual save, disconnect and process restart.
- [~] Test crash recovery and interrupted writes using disposable worlds.
- [~] Test backup and restore into a different directory.
- [ ] Test two players using the same container concurrently.
- [~] Test player, container, entity and block isolation between dimensions.
- [~] Test supported vanilla-world import and round-trip behavior on copies.
- [~] Document unsupported world data and migration limitations.
- [ ] Fix reproducible item loss, duplication or data corruption.

## PHASE 3 — BASIC SURVIVAL LOOP (High)

- [~] Obtain wood and craft basic materials.
- [~] Craft wooden, stone and iron tools using supported recipes.
- [~] Mine resources with appropriate tool behavior and drops.
- [~] Craft and use a furnace; verify fuel, output and persistence.
- [~] Obtain and consume food; verify health and hunger behavior.
- [~] Test damage, death, respawn and inventory behavior.
- [~] Test building, block updates and basic lighting.
- [~] Test common hostile and passive mobs.
- [~] Test survival progress after disconnect and server restart.
- [ ] Document gameplay that remains partial or unsupported.

## PHASE 4 — OPERATIONS AND OBSERVABILITY (High)

- [x] Add measured tick duration and tick-rate metrics to RadServer. *(Verified in `RadVersions/v26_3/src/lib.rs`, `net/tick.rs`: `radserver_tps_actual`, `radserver_ticks_total`, `radserver_tick_duration_ms`, `radserver_tick_duration_max_ms`; `cargo test -p rad-version-26-3` passes on Windows x64 `v0.6.0`)*
- [x] Add useful chunk, save and error metrics. *(Verified in `RadVersions/v26_3/src/lib.rs`, `net/tick.rs`: `radserver_loaded_chunks`, `radserver_saves_total`, `radserver_save_errors_total`, `radserver_last_save_duration_ms`)*
- [~] Confirm metrics endpoints behave correctly under failure and restart.
- [x] Document which settings each service can reload without restart. *(Documented in `docs/OPERATIONS.md` §1)*
- [!] Verify admin commands and permission checks with real clients. *(Headless/unit verified; real-client verification pending)*
- [x] Document that RadLimbo lists update manifests but does not execute Radons. *(Documented in `docs/OPERATIONS.md` §1 and `RadLimbo/src/main.rs`)*
- [~] Test failed downloads, interrupted updates and rollback/recovery. *(Unit tested in `RadCore::app::auto_update::tests::interrupted_and_oversized_downloads_preserve_existing_file_and_clean_temp`)*
- [x] Document setup, secure forwarding, backup, restore and upgrades. *(Documented in `docs/OPERATIONS.md` §§2–4 and `docs/RADPROXY.md`)*

## PHASE 5 — LOAD, SECURITY AND RELEASE VALIDATION (High)

- [~] Record hardware, OS, build settings and workload for every benchmark.
- [ ] Load-test proxy connections, slow clients and backend disconnects.
- [ ] Measure RadServer tick latency, memory, chunk activity and save latency.
- [ ] Run longer soak tests with players, entities and active chunks.
- [ ] Profile and optimize the largest measured bottlenecks.
- [ ] Repeat correctness tests after each significant optimization.
- [~] Run Windows and Linux build and test gates.
- [ ] Review authentication, forwarding secrets and backend exposure.
- [ ] Inventory release contents and continue the provenance audit.
- [ ] Test installation and startup from the actual release artifacts.
- [ ] Publish documented operating limits and unresolved issues.

## PHASE 6 — VANILLA PARITY ROADMAP (After production foundation)

- [ ] Maintain a feature checklist for each version module.
- [ ] Expand recipes, items, components and container behavior.
- [ ] Expand fluids, lighting, block updates and redstone.
- [ ] Expand mob spawning, AI, combat, breeding and trading.
- [ ] Implement remaining survival systems and advanced workstations.
- [ ] Expand commands, datapacks, advancements and structures.
- [ ] Decide whether world generation must match vanilla seeds exactly.
- [ ] Compare implemented behavior with the matching Minecraft version.
