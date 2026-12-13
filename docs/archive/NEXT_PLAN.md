# RadByte Next Plan: Production Validation and Vanilla Progress
Starting point: `main` at `dec011d`, `v0.6.1`.

## Objectives

1. Validate the existing implementation with a real Minecraft Java client.
2. Investigate and reduce unnecessary idle CPU use without breaking behavior.
3. Strengthen data safety and complete a reliable basic survival experience.
4. Continue version-specific vanilla parity after the production foundation.

## Status Legend
- `[ ]` Not started
- `[~]` Implemented but needs verification
- `[x]` Completed and verified
- `[!]` Blocked or requires external/manual testing

---

## PHASE 1 — REAL-CLIENT VALIDATION (Critical)

- [!] Test a real Minecraft Java 26.3 client directly against RadServer. *(Requires external Minecraft Java 26.3 client)*
- [!] Test the client through RadProxy to RadServer. *(Requires external Minecraft Java 26.3 client)*
- [!] Test RadLimbo, backend fallback, reconnect and switching. *(Requires external Minecraft Java 26.3 client)*
- [!] Check movement, chat, commands, inventory and containers. *(Requires external Minecraft Java 26.3 client)*
- [!] Test permissions and administrative commands. *(Requires external Minecraft Java 26.3 client)*
- [!] Test online authentication with a legitimate account when available. *(Requires external Mojang account + client)*
- [ ] Record OS, client version, forwarding mode, configuration and results.
- [ ] Fix reproducible failures and add regression tests where practical.

## PHASE 2 — IDLE CPU INVESTIGATION AND OPTIMIZATION (High)

Question: *"The monitoring graph shows approximately 0.18% CPU. Which process and activity cause this usage? Can unnecessary idle CPU use be reduced without affecting correctness, responsiveness or scheduled work?"*

- [x] Identify exactly which process the graph measures: RadServer, RadProxy, RadLimbo, the monitoring panel, or a combination. *(Identified `ConsoleUi::ProcessMetricsSampler` measuring the single running service process via `GetProcessTimes`/`/proc/self/stat`, plus TUI/panel behavior; documented in `docs/IDLE_CPU_INVESTIGATION.md` §1)*
- [x] Determine how the panel calculates CPU percentage, including its sampling interval, rounding and whether it normalizes by core count. *(`(delta_cpu_ns / wall_ns) * 100.0` every `1.0 s`; `100.0%` = 1 logical thread, not normalized by core count)*
- [x] Measure each service independently in release mode with zero players. *(Measured `rad-server.exe`, `rad-proxy.exe`, and `rad-limbo.exe` `--nogui` over 10s & 30s: all `0.0000s` CPU / `< 0.05%` of 1 core)*
- [x] Record OS, hardware, core count, runtime configuration, monitoring method and measurement duration. *(Recorded in `docs/IDLE_CPU_INVESTIGATION.md`: Windows 10.0.26300, Ryzen 9 9900X3D 24 logical cores, `TotalProcessorTime`)*
- [~] Compare headless and terminal UI modes where applicable. *(Headless `--nogui` measured; `ConsoleUi` TUI polling/redraw loops audited and optimized; interactive TTY vs panel comparison pending)*
- [x] Profile idle wakeups, CPU time and allocations before changing code.
- [x] Investigate tick loops, console refreshes, metrics collection, automatic-update checks and other periodic tasks.
- [x] Measure with metrics and automatic updates enabled and disabled. *(30s `rad-server.exe` comparison with both off vs both on: `0.0000s` CPU in both modes)*
- [x] Reduce only work shown by profiling to be unnecessary. *(Reduced `ConsoleUi` accept/log polling `50ms->250ms` and `200ms->500ms` + diff-gated TUI redraws, `signal_poll` `200ms->500ms`, and empty-`sim_area` portal/furnace lock skips)*
- [x] Preserve scheduled ticks, network responsiveness, updates, shutdown behavior and world persistence.
- [x] Compare before/after measurements over repeated idle runs.
- [x] Run gameplay, networking, shutdown and persistence regression tests. *(`cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` passed)*

## PHASE 3 — PERSISTENCE AND RECOVERY (Critical)

- [x] Repeat save, shutdown, crash-recovery and restore tests. *(Verified in `headless_production_persistence_shutdown_crash_backup_restore` & `headless_wire_two_players_craft_chest_autosave_and_full_process_restart`)*
- [x] Verify player and container state with multiple simultaneous players. *(Verified in `e2e_block4_components_runtime_recipe_reload_and_two_viewer_chest_sync` & `e2e_two_player_concurrent_chest_components_and_death_respawn_restart`)*
- [x] Verify isolation between dimensions. *(Verified in `e2e_dimension_respawn_isolation_and_reconnect` & `e2e_dimension_isolation_blocks_containers_furnaces_physics_and_entities`)*
- [x] Test vanilla-world import and round trips on disposable copies. *(Verified in `vanilla_mca_nbt_chunk_imports_sections_and_palette`, `vanilla_import_preserves_properties_metadata_biomes_and_separates_rad1`, & `vanilla_export_preserves_unknown_fields_and_roundtrips_mca`)*
- [x] Review unsupported data handling and update the storage documentation. *(Documented in `docs/STORAGE_FORMAT.md`)*
- [ ] Fix any demonstrated corruption, item loss or duplication.

## PHASE 4 — COMPLETE THE BASIC SURVIVAL EXPERIENCE (High)

- [~] Verify the wood-to-tools-to-ore-to-furnace progression with real clients. *(Headless/unit verified; real-client verification `[!]`)*
- [~] Verify food, hunger, damage, death and respawn. *(Headless/E2E verified; real-client verification `[!]`)*
- [~] Verify common mob interactions and basic lighting. *(Headless/E2E verified; real-client verification `[!]`)*
- [~] Verify multiplayer containers and progression after restart. *(Headless/E2E verified; real-client verification `[!]`)*
- [ ] Fix discrepancies discovered during the playtest.
- [x] Record remaining vanilla differences. *(Documented in `docs/GAMEPLAY_LIMITATIONS.md`)*

## PHASE 5 — PRODUCTION LOAD AND RELEASE CHECKS (High)

- [x] Run proxy connection and slow-client stress tests. *(Verified in `performance_baseline_proxy_concurrent_status` & `e2e_slow_client_and_abrupt_backend_disconnect_bounded`)*
- [~] Run a longer server soak under a documented representative workload. *(200-tick × 100-mob soak verified; multi-hour live-client soak pending)*
- [x] Measure tick latency, memory, chunk activity and save latency. *(Recorded in `docs/PERFORMANCE_BASELINE.md`)*
- [x] Optimize measured bottlenecks and repeat relevant tests. *(Anvil batch-save optimization `41.19ms` -> `6.78ms`, 6.07× faster)*
- [x] Verify release artifacts on Windows and Linux. *(Windows `dist/` verified + GitHub Actions `RadByte CI` green on `ubuntu-latest` & `windows-latest`)*
- [x] Review forwarding security and backend exposure. *(Documented in `docs/OPERATING_LIMITS.md` §1)*
- [~] Continue the provenance and redistribution review. *(Inventory in `docs/RELEASE_INVENTORY.md`; legal review open in `docs/PROVENANCE_CLEAN_ROOM.md`)*
- [x] Document supported workloads and known limitations. *(Documented in `docs/OPERATING_LIMITS.md` & `docs/GAMEPLAY_LIMITATIONS.md`)*

## PHASE 6 — VANILLA PARITY BY VERSION (Ongoing)

- [x] Maintain a version-specific feature and verification matrix. *(Tracked in `docs/RADBYTE_FEATURE_CHECKLIST_26_3.md`)*
- [~] Expand recipes, item components and containers. *(Added `blast_furnace`, `smoker`, `bone_meal`, `white_bed`, `oak_door`, `oak_trapdoor`, `oak_fence_gate`, `stone_pressure_plate`, `oak_pressure_plate`, and `redstone_torch` crafting, plus tool `damage`/`max_damage`/`unbreakable` durability tracking on mining & melee; full vanilla recipe book pending)*
- [~] Expand fluids, lighting, redstone and block behavior. *(Added fluids, redstone repeaters/pistons/lamps/doors/levers/buttons, block lighting, and `bone_meal` crop growth; broader redstone/fluid parity pending)*
- [~] Expand mob AI, spawning, breeding and villager trading. *(Added passive mob breeding via `Interact`, `love_ticks`, `breed_cooldown`, baby growth, and natural day/night Overworld mob spawning; villager trading pending)*
- [~] Add advanced workstations and remaining survival systems. *(Added `BlastFurnace` & `Smoker` workstations with 2× cook/fuel rates, category filtering, crafting recipes, UI opening, persistence, plus Overworld `*_bed` respawn points; `Anvil`/`Enchanting`/`Brewing` pending)*
- [~] Expand commands, datapacks, advancements and structures. *(Added `/seed`, `/say`, `/clear`, `/kill`, and `/difficulty` with permission checks and `DeclareCommands` registration; advancements/structures pending)*
- [ ] Test each feature against the matching Minecraft version.
