# RadByte Production Readiness Plan
Starting point: `v0.6.0`, commit `2478470`.

## Status Legend
- `[ ]` Not started
- `[~]` Implemented but needs verification
- `[x]` Completed and verified
- `[!]` Blocked or requires external/manual testing

---

## PHASE 1 — REAL-CLIENT COMPATIBILITY (Critical)

- [x] Start fresh RadServer, RadProxy and RadLimbo instances from a release package. *(Verified on Windows x64 `v0.6.0` from `dist/`: `rad-limbo.exe`, `rad-server.exe --nogui`, and `rad-proxy.exe` all started and bound TCP ports `46101`, `46102`, `46103` cleanly)*
- [!] Connect a real Minecraft Java 26.3 client directly to RadServer. *(Requires external Minecraft Java 26.3 client)*
- [!] Connect the same client through RadProxy. *(Requires external Minecraft Java 26.3 client)*
- [!] Test connection to RadLimbo and switching back to RadServer. *(Requires external Minecraft Java 26.3 client)*
- [!] Test backend shutdown, fallback, restart and reconnect. *(Requires external Minecraft Java 26.3 client)*
- [!] Test movement, chat, commands, inventory, containers and disconnects. *(Requires external Minecraft Java 26.3 client)*
- [!] Test online authentication with a legitimate account. *(Requires external Mojang account + client)*
- [~] Test supported forwarding modes and document their required configuration. *(Headless/E2E verified in `RadProxy` & `RadVersions/v26_3`; real-client verification pending)*
- [x] Create a client/backend compatibility matrix. *(Documented in `docs/RADPROXY.md` based on `RadProxy` E2E & `headless_wire_e2e`)*
- [ ] Fix discovered bugs and add regression tests where practical.

## PHASE 2 — WORLD AND PLAYER DATA SAFETY (Critical)

- [x] Test clean shutdown while players and world simulation are active. *(Verified in `RadServer/tests/headless_wire_e2e.rs` `headless_production_persistence_shutdown_crash_backup_restore` & `headless_wire_two_players_craft_chest_autosave_and_full_process_restart`)*
- [x] Test autosave, manual save, disconnect and process restart. *(Verified in `headless_wire_two_players_craft_chest_autosave_and_full_process_restart` & `e2e_world_time_sync_on_join_and_persists_across_rejoin_and_restart`)*
- [x] Test crash recovery and interrupted writes using disposable worlds. *(Verified in `headless_production_persistence_shutdown_crash_backup_restore`: abrupt kill + corrupt `.tmp` files across `level.dat`, `playerdata`, `containers`, `region/*.mca`)*
- [x] Test backup and restore into a different directory. *(Verified in `headless_production_persistence_shutdown_crash_backup_restore`: backup copy to `restored_server_dir` + reboot & full chest/component/player verification)*
- [x] Test two players using the same container concurrently. *(Verified in `RadVersions/v26_3` `e2e_block4_components_runtime_recipe_reload_and_two_viewer_chest_sync` and `e2e_two_player_concurrent_chest_components_and_death_respawn_restart`)*
- [x] Test player, container, entity and block isolation between dimensions. *(Verified in `e2e_dimension_respawn_isolation_and_reconnect` & `e2e_dimension_isolation_blocks_containers_furnaces_physics_and_entities`)*
- [x] Test supported vanilla-world import and round-trip behavior on copies. *(Verified in `vanilla_mca_nbt_chunk_imports_sections_and_palette`, `vanilla_import_preserves_properties_metadata_biomes_and_separates_rad1`, `vanilla_export_preserves_unknown_fields_and_roundtrips_mca`)*
- [x] Document unsupported world data and migration limitations. *(Documented in `docs/STORAGE_FORMAT.md` §3)*
- [ ] Fix reproducible item loss, duplication or data corruption.

## PHASE 3 — BASIC SURVIVAL LOOP (High)

- [x] Obtain wood and craft basic materials. *(Verified in `RadVersions/v26_3` `gameplay::inventory::crafting_tests::wood_to_planks_sticks_and_wooden_pickaxe_progression` & `craft3x3_supports_shifted_2x2_and_tools`)*
- [x] Craft wooden, stone and iron tools using supported recipes. *(Verified in `wood_to_planks_sticks_and_wooden_pickaxe_progression` & `craft3x3_supports_shifted_2x2_and_tools`)*
- [x] Mine resources with appropriate tool behavior and drops. *(Verified in `RadVersions/v26_3` `net::play::mining::tests::fallback_harvest_checks_tool_tiers` & `package_hardness_and_tool_are_used_only_when_complete`)*
- [x] Craft and use a furnace; verify fuel, output and persistence. *(Verified in `e2e_furnace_ui_smelts_and_persists_across_reload` & `e2e_dimension_isolation_blocks_containers_furnaces_physics_and_entities`)*
- [x] Obtain and consume food; verify health and hunger behavior. *(Verified in `m4_mob_loot_and_food_consumption_restores_hunger`)*
- [x] Test damage, death, respawn and inventory behavior. *(Verified in `e2e_server_survival_fall_damage_mob_combat_and_respawn` & `e2e_two_player_concurrent_chest_components_and_death_respawn_restart`)*
- [x] Test building, block updates and basic lighting. *(Verified in `e2e_server_block_break_and_place`, `world::sim::redstone::tests::repeater_powers_forward_wire_and_extends_piston`, & `world::tests::basic_lighting_updates_when_light_source_placed_and_removed`)*
- [x] Test common hostile and passive mobs. *(Verified in `mob_spatial_buckets_ai_and_combat_work`, `passive_mob_flees_when_damaged_and_projectile_hits_mob`, `e2e_authoritative_bow_projectile_hits_mob_damages_and_despawns`)*
- [x] Test survival progress after disconnect and server restart. *(Verified in `headless_wire_two_players_craft_chest_autosave_and_full_process_restart`)*
- [x] Document gameplay that remains partial or unsupported. *(Documented in `docs/GAMEPLAY_LIMITATIONS.md`)*

## PHASE 4 — OPERATIONS AND OBSERVABILITY (High)

- [x] Add measured tick duration and tick-rate metrics to RadServer. *(Verified in `RadVersions/v26_3/src/lib.rs`, `net/tick.rs`: `radserver_tps_actual`, `radserver_ticks_total`, `radserver_tick_duration_ms`, `radserver_tick_duration_max_ms`; `cargo test -p rad-version-26-3` passes on Windows x64 `v0.6.0`)*
- [x] Add useful chunk, save and error metrics. *(Verified in `RadVersions/v26_3/src/lib.rs`, `net/tick.rs`: `radserver_loaded_chunks`, `radserver_saves_total`, `radserver_save_errors_total`, `radserver_last_save_duration_ms`)*
- [x] Confirm metrics endpoints behave correctly under failure and restart. *(Verified `/health`, `/metrics`, and `404` in `RadVersions/v26_3` `abi_tests::metrics_http_server_reports_health_metrics_and_404`, and `RadProxy/src/metrics/http.rs` tests)*
- [x] Document which settings each service can reload without restart. *(Documented in `docs/OPERATIONS.md` §1)*
- [!] Verify admin commands and permission checks with real clients. *(Headless/unit verified; real-client verification pending)*
- [x] Document that RadLimbo lists update manifests but does not execute Radons. *(Documented in `docs/OPERATIONS.md` §1 and `RadLimbo/src/main.rs`)*
- [x] Test failed downloads, interrupted updates and rollback/recovery. *(Verified in `RadCore::app::auto_update::tests::interrupted_and_oversized_downloads_preserve_existing_file_and_clean_temp` & `staged_update_rollback_and_recovery_preserve_existing_binary`)*
- [x] Document setup, secure forwarding, backup, restore and upgrades. *(Documented in `docs/OPERATIONS.md` §§2–4 and `docs/RADPROXY.md`)*

## PHASE 5 — LOAD, SECURITY AND RELEASE VALIDATION (High)

- [x] Record hardware, OS, build settings and workload for every benchmark. *(Recorded in `docs/PERFORMANCE_BASELINE.md`)*
- [x] Load-test proxy connections, slow clients and backend disconnects. *(Verified `performance_baseline_proxy_concurrent_status`: 50 concurrent status connections in 7.15ms, and `e2e_slow_client_and_abrupt_backend_disconnect_bounded`: slow 1-byte client & 10-client abrupt backend disconnect)*
- [x] Measure RadServer tick latency, memory, chunk activity and save latency. *(Measured in `RadVersions/v26_3` `performance_baseline_chunkgen`: 0.837ms/chunk gen, 0.000ms/tick idle sim, 38.30ms for 25-chunk Anvil save)*
- [~] Run longer soak tests with players, entities and active chunks. *(Verified `soak_baseline_entities_and_chunks`: 200 ticks × 100 mobs = 28.98ms / 0.145ms per tick; multi-hour live-client soak pending)*
- [x] Profile and optimize the largest measured bottlenecks. *(Identified per-chunk Anvil `.mca` open/header-rewrite I/O as largest bottleneck: `save_25_chunks` = `41.19ms` in `v0.6.1` `--release`; batched region writes in `AnvilRegion::write_subdir_chunk_payload_batch` + `WorldState::save_dirty_chunks` reduced `save_25_chunks` to `6.78ms`, 6.07× faster)*
- [x] Repeat correctness tests after each significant optimization. *(Repeated `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` after the batched Anvil write optimization)*
- [x] Run Windows and Linux build and test gates. *(Verified locally on Windows x64 `v0.6.1` and via GitHub Actions `RadByte CI` run `46212845910` passing both `ubuntu-latest` and `windows-latest` matrix jobs: `fmt`, `clippy`, `test`, `doc`)*
- [x] Review authentication, forwarding secrets and backend exposure. *(Reviewed & documented in `docs/OPERATING_LIMITS.md` §1; enforced by `authenticated_forwarding_requires_nonempty_secret`)*
- [~] Inventory release contents and continue the provenance audit. *(Release binary & script inventory with SHA-256 hashes documented in `docs/RELEASE_INVENTORY.md`; legal/redistribution provenance review in `docs/PROVENANCE_CLEAN_ROOM.md` requires external legal review)*
- [x] Test installation and startup from the actual release artifacts. *(Verified `dist/` fresh-dir startup for `rad-limbo.exe`, `rad-server.exe`, and `rad-proxy.exe`)*
- [x] Publish documented operating limits and unresolved issues. *(Published in `docs/OPERATING_LIMITS.md` §§2–3 and `docs/GAMEPLAY_LIMITATIONS.md`)*

## PHASE 6 — VANILLA PARITY ROADMAP (After production foundation)

- [x] Maintain a feature checklist for each version module. *(Tracked in `docs/RADBYTE_FEATURE_CHECKLIST_26_3.md` and `docs/GAMEPLAY_LIMITATIONS.md`)*
- [~] Expand recipes, items, components and container behavior. *(Added 3×3 tools, armor tiers, bucket/shears/bow/arrow/ladder/shield crafting + expanded furnace smelting; full vanilla recipe book pending)*
- [ ] Expand fluids, lighting, block updates and redstone.
- [ ] Expand mob spawning, AI, combat, breeding and trading.
- [ ] Implement remaining survival systems and advanced workstations.
- [ ] Expand commands, datapacks, advancements and structures.
- [x] Decide whether world generation must match vanilla seeds exactly. *(Decision documented in `docs/STORAGE_FORMAT.md` §5: deterministic custom seeded worldgen; exact vanilla terrain via Anvil world import)*
- [ ] Compare implemented behavior with the matching Minecraft version.
