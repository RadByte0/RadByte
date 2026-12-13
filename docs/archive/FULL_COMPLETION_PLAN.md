# RadByte Full Completion Plan
Starting point: `v0.6.2`, commit `de17561`.

## Main Objective
Complete and verify the agreed scope of every RadByte project:
- `RadCore`
- `RadAPI`
- `RadProxy`
- `RadLimbo`
- `RadServer`
- `RadVersions/common`
- `RadVersions/v26_3`
- `RadTools`
- Configuration, deployment, documentation, and release tooling

## Status Legend
- `[ ]` NOT STARTED
- `[~]` PARTIAL / IMPLEMENTED (needs verification)
- `[x]` VERIFIED
- `[!]` BLOCKED (external / manual / legal)

---

## PHASE 0 — COMPLETE REPOSITORY AUDIT AND SCOPE
- [x] Inventory every workspace crate, binary, module, configuration file, test suite, script, CI workflow, deployment file and public document. *(Documented in `docs/AUDIT_MATRIX.md`)*
- [~] Review all source files in manageable groups and record findings.
- [~] Trace public features from configuration and entry point through runtime, persistence, networking, error handling and tests.
- [x] Reconcile the existing readiness matrix and old plans with current code. *(Reconciled in `docs/AUDIT_MATRIX.md` & `docs/archive/PRODUCTION_READINESS_PLAN.md`)*
- [~] Identify dead paths, duplicate implementations, stale documentation, hardcoded data, unsupported cases and incomplete migrations. *(Removed duplicate `upsert_rad_properties` in `RadServer/src/version_selection.rs`; ongoing per-crate review in Phases 2–9)*
- [x] Inventory known behavior by Minecraft version (`RadVersions/common`, `RadVersions/v26_3`, `RadProxy`, `RadLimbo`, version packages).
- [x] Define exact supported operating systems, architectures and deployment modes. *(Documented in `docs/AUDIT_MATRIX.md` §1)*
- [x] Create a per-project completion matrix with evidence and remaining tasks. *(Documented in `docs/AUDIT_MATRIX.md` §2)*
- [x] Record real-client, legal and other externally blocked tasks separately. *(Documented in `docs/AUDIT_MATRIX.md` §3)*

## PHASE 1 — RAD.PROPERTIES CONFIGURATION REDESIGN
- [x] Review all readers and writers before changing the file format. *(Audited `RadCore/src/app/auto_update.rs` & `RadServer/src/version_selection.rs`)*
- [x] Keep the existing properties format and existing key compatibility.
- [x] Group settings into clearly commented sections (General auto-update, Components, Automatic restart policy, Minecraft version selection, Generated version metadata).
- [x] Add short, accurate comments explaining each option and its units.
- [x] Clearly distinguish user-editable settings from generated metadata.
- [x] Preserve existing values, unknown keys and user comments.
- [x] Avoid duplicate keys and destructive rewriting.
- [x] Ensure future backfills and metadata updates keep the file readable.
- [x] Test new installs, existing installs, missing keys, legacy migration, setup UI changes and version switching across all three services. *(Verified in `rad_properties_redesign_groups_sections_preserves_comments_and_deduplicates` & `ensure_rad_backfills_auto_restart_keys`)*
- [x] Document the final format and defaults. *(Documented in `docs/OPERATIONS.md` & inline section comments)*

## PHASE 2 — RADCORE COMPLETION
- [x] Inventory packet types and protocol states needed by each supported version.
- [x] Verify framing, VarInt, NBT, compression and encryption against independent fixtures, including malformed and boundary inputs. *(Added boundary/malformed tests in `codec.rs`, `nbt.rs`, `types.rs`, and converted `decode_payload` to an iterative stack machine so `MAX_NBT_DEPTH = 512` never overflows OS thread stacks.)*
- [x] Verify 26.3 packet layouts and version-specific protocol differences (`client::tests::independent_wire_fixtures_match_mc_26_3_protocol_777`).
- [x] Verify forwarding authentication, secrets and invalid-input handling (`security::forwarding::tests`).
- [x] Audit updater downloads, validation, staging, interrupted updates, restart behavior and recovery (`app::auto_update::tests`).
- [x] Verify configuration helpers, console UI, i18n and favicon handling *(added `load_favicon_data_uri` tests in `RadCore/src/lib.rs`)*.
- [x] Add fuzz/property tests where they meaningfully protect protocol boundaries *(deterministic boundary sweeps across `VarInt`/`VarLong` bit widths, malformed framing, and deep NBT)*.
- [x] Document public APIs, supported versions and limitations *(`#![warn(missing_docs)]` passes with zero warnings)*.

## PHASE 3 — RADAPI AND RADON COMPLETION
- [x] Inventory ABI exports, WASM interfaces, hooks, capabilities and versions (`RadAPI/src/ffi.rs`, `RadAPI/src/v1/`, `RadAPI/src/v2/`).
- [x] Define the complete stable API surface for Proxy and Server (`RadAPI/src/v1/mod.rs`, `RadAPI/src/v1/wasm.rs`, `docs/RADON_API.md`).
- [x] Implement missing lifecycle, player, server and gameplay events/actions required by the agreed scope (`ProxyRadon`, `ServerRadon`, `WasmProxyRadon`, `WasmServerRadon`).
- [x] Verify ABI compatibility, version negotiation and error handling (`ffi::tests::ffi_exports_report_abi_and_supported_versions`, `cargo test -p rad-api --all-features`).
- [x] Verify permissions, host-action validation, memory/fuel limits and traps (`wasm_radon_enforces_memory_limits`, `wasm_radon_executes_fuel_metered_hook`, `wasm_server_radon_enforces_memory_limits_and_reads_config`).
- [x] Test loading, unloading, reload, failure isolation and shutdown (`RadonManager` / `ServerRadonManager`).
- [x] Test real compiled guest plugins against both supported hosts (`rad_proxy::radon::tests::compiled_wasm32_guest_radon_works` & `rad_version_26_3::radon::tests::compiled_wasm32_guest_radon_works`).
- [x] Document which services execute Radons and which only track manifests (`docs/RADON_API.md` §4).
- [x] Publish examples and compatibility documentation (`examples/radon-guest-example`, `examples/radon-guest-proxy`, `docs/RADON_API.md`).

## PHASE 4 — RADPROXY COMPLETION
- [x] Define the exact supported client/backend version and forwarding matrix (`docs/RADPROXY.md`).
- [x] Test routing, authentication, encryption, compression and reconnects (`e2e_status_and_ping`, `e2e_velocity_modern_forwarding`, `e2e_server_switch_compression_transcoding_and_fragmented_frames`, `e2e_play_disconnect_moves_to_fallback`).
- [x] Test modern, legacy and BungeeGuard forwarding where supported (`e2e_velocity_modern_forwarding`, `e2e_forwarding_profiles_none_legacy_bungeeguard`).
- [x] Verify trusted peers, HAProxy, anti-bot filtering and backend exposure (`e2e_haproxy_rejects_untrusted_peer_when_trusted_list_empty`, `net::haproxy::tests`, `net::filter::tests::rate_limit_and_concurrency_enforced`).
- [x] Verify server switching, fallback, auto-return and restart behavior (`e2e_play_disconnect_moves_to_fallback`, `e2e_seamless_restart_freezes_player_and_reconnects`, `e2e_play_brand_commands_and_bungeecord_switch`).
- [x] Verify Transfer and seamless restart behavior per supported protocol (`transfer_or_kick_all_routes_by_protocol_version`, `e2e_seamless_restart_freezes_player_and_reconnects`).
- [x] Complete and test admin commands, permissions and persistent access lists (`admin_ban_and_whitelist_commands_parse_and_declare`, `e2e_access_control_rejects_banned_and_non_whitelisted_players`).
- [x] Verify Radon hooks, hot reload and fault isolation (`radon::tests::*`, `e2e_proxy_hot_reload_from_disk`).
- [x] Verify metrics, health checks, configuration reload and update recovery (`metrics::*`, `e2e_proxy_hot_reload_from_disk`).
- [x] Decide explicitly whether resource-pack enforcement belongs in scope (`docs/RADPROXY.md`: transparent passthrough; proxy-level forced resource-pack enforcement is out of scope).
- [x] Load-test concurrent connections, slow clients and backend failures (`e2e_slow_client_and_abrupt_backend_disconnect_bounded`, `performance_baseline_proxy_concurrent_status`). *(Real Minecraft client validation remains `[!]` in Phase 10.)*

## PHASE 5 — RADLIMBO COMPLETION
- [!] Test real-client login, spawn, chat, lobby/hub and reconnect behavior. *(Headless status/ping/modern-forwarding/tags verified in `RadLimbo/src/net/tests.rs`; live Minecraft client test remains externally blocked.)*
- [x] Verify supported versions and forwarding modes (`e2e_limbo_status_and_ping`, `e2e_limbo_rejects_invalid_modern_forwarding`, `limbo_configuration_tags_work_with_synthetic_provider`).
- [x] Verify reload behavior and document which settings require restart (`e2e_limbo_malformed_frame_and_reload`, `docs/OPERATING_LIMITS.md`).
- [x] Verify metrics, health checks, updates and clean shutdown (`spawn_limbo_metrics_server`, `RadLimbo/src/auto_update.rs`, `stop` command).
- [x] Clearly explain that the `radons` command lists update manifests and does not execute Radon plugins unless plugin execution is added to scope (`RadLimbo/src/main.rs` & `docs/OPERATING_LIMITS.md`).
- [x] Test fallback, connection limits, malformed input and slow clients (`e2e_limbo_malformed_frame_and_reload`, `e2e_limbo_rejects_invalid_modern_forwarding`).
- [x] Document deployment and operational limits (`docs/OPERATING_LIMITS.md`).

## PHASE 6 — RADSERVER AND VERSION ARCHITECTURE
- [x] Audit launcher setup, EULA flow, JRE/data installation and version selection (`version_install::tests::*`, `version_selection::tests::*`).
- [x] Verify version package validation, hashes, loading and error handling (`verify_loaded_library_info_accepts_match_and_rejects_mismatches`, `headless_refuses_missing_version_package_without_opening_port`, `version_package::tests::*`).
- [x] Verify shared version ABI and compatibility with each supported module (`abi::boundary_tests::*`, `abi_tests::c_abi_version_info_and_registry_queries_work`).
- [~] Test fresh install, restart, upgrade, rollback and missing/corrupt packages. *(Unit/missing-package tests pass; 6 `headless_wire_e2e` tests requiring a staged `versions/26.3` Mojang data package are `NOT RUN` in clean repo without external Mojang assets.)*
- [x] Verify server configuration, permissions, commands and observability (`config::tests::*`, `net::access::identity_review_tests::*`, `net::commands::tests::*`, `abi_tests::metrics_http_server_reports_health_metrics_and_404`).
- [x] Test authentication and trusted proxy deployment (`net::login::identity_validation_tests::*`, `config::tests::authenticated_forwarding_requires_nonempty_secret`).
- [~] Verify startup and shutdown across supported operating systems. *(Windows `x86_64` verified locally; native Linux `x86_64` full-suite execution tracked via CI / `[!]`.)*
- [x] Define requirements for adding future version modules (`docs/VERSION_ARCHITECTURE.md` §4).

## PHASE 7 — WORLD AND PLAYER DATA SAFETY
- [x] Audit world, chunk, entity, block-entity and player data ownership (`docs/STORAGE_FORMAT.md`, `RadVersions/v26_3/src/world/`).
- [x] Verify dimension isolation for blocks, entities, containers and simulation (`containers_are_isolated_by_dimension_and_conserve_items`, `nether_and_end_portals_work_with_real_registries`).
- [x] Verify concurrent container access and item conservation (`container_store_atomic_roundtrip`, `containers_are_isolated_by_dimension_and_conserve_items`).
- [~] Test autosave, manual save, disconnect and graceful shutdown. *(Unit/atomic snapshot tests pass; `headless_production_persistence_shutdown_crash_backup_restore` & `headless_wire_two_players_craft_chest_autosave_and_full_process_restart` are `NOT RUN` without staged `versions/26.3`.)*
- [x] Inject interrupted writes and crashes in disposable test environments (`storage_boundary_tests::*`, `corrupt_or_foreign_mca_chunk_is_protected_from_overwrite`, `invalid_saved_data_is_preserved_and_blocks_future_snapshots`).
- [x] Test backup and restoration into a separate directory (`rad_version::tests::backup_world_dir_rejects_unsafe_paths_and_restores_cleanly`).
- [~] Test vanilla 26.3 import/export on copies with a field-by-field comparison. *(`block_entities_mca_roundtrip_preserves_chests_and_furnaces`, `block_ticks_mca_roundtrip_preserves_sim_queue`, `playerdata_nbt_roundtrip_preserves_state_and_inventory`, `real_vanilla_chunk_decodes` pass; live vanilla 26.3 client/server world copy parity remains `[!]`.)*
- [x] Preserve unsupported data where possible; otherwise reject or document it (`corrupt_or_foreign_mca_chunk_is_protected_from_overwrite`, `docs/STORAGE_FORMAT.md`).
- [x] Verify migration, rollback, unknown data and corrupt-file handling (`world::migrate::tests::*`, `rad_version::tests::world_compatibility_handles_all_states_without_mutating_source`).
- [x] Document exactly which vanilla world data is supported (`docs/STORAGE_FORMAT.md` §3).

## PHASE 8 — MINECRAFT 26.3 GAMEPLAY COMPLETION *(Full 26.3 Parity Gate — tracked separately from basic survival)*
- [x] Complete mining, drops, tool tiers, durability and item components *(basic survival scope verified in `mining::tests::*`, `block_drop_tests::*`, `held_tool_durability_damages_respects_unbreakable_and_breaks`)*.
- [~] Complete crafting, smelting, food, hunger, health, damage and death *(core survival recipes, blast furnace/smoker, vitals, and combat verified in `crafting_tests::*`, `furnace::tests::*`; full vanilla recipe book remains open per `docs/GAMEPLAY_LIMITATIONS.md`)*.
- [x] Complete movement, collision, fluids, lighting and block updates *(verified in `rad_version::shapes`, `basic_lighting_updates_when_light_source_placed_and_removed`, `world::sim`)*.
- [x] Complete container interaction and item conservation (`containers::tests::*`).
- [~] Implement XP orbs, collection, levels, costs and persistence *(`SetExperience` packet, vanilla XP curve `xp_for_next_level`, `PlayerXpState`, `XpLevel`/`XpP`/`XpTotal` NBT persistence, mob-kill XP, respawn reset, and `/xp` command implemented & unit-tested; standalone world XP orb entities remain open)*.
- [~] Verify multiplayer synchronization and death/restart behavior *(two-player headless E2E exists in `headless_wire_two_players_craft_chest_autosave_and_full_process_restart`, `NOT RUN` without staged `versions/26.3`; live client `[!]`)*.
- [~] Complete anvil repair, renaming and associated XP costs *(core `anvil::compute_anvil_result` & `apply_anvil_craft` engine with 12% combine bonus, material repair, renaming, prior-work penalty, 39-level cap, and XP level consumption implemented & unit-tested; live `AnvilMenu` packet wiring remains open)*.
- [~] Complete enchanting, brewing and their item/component behavior *(core `brewing::BrewingStandState` 400-tick cycle/fuel/recipes & `enchanting::compute_enchant_offers` bookshelf scaling/lapis/XP cost engines implemented & unit-tested; live menu packet wiring remains open)*.
- [~] Complete other workstation menus and recipes in the feature inventory *(`workstations::match_smithing_upgrade` Netherite upgrades & `stonecutter_outputs`/`craft_stonecutter` implemented & unit-tested; live menu packet wiring remains open)*.
- [~] Complete block-state interactions, scheduled/random ticks and fluids *(core interactions/ticks/fluids implemented; full vanilla parity open)*.
- [~] Complete redstone components, update order, timing and block entities *(wire, levers, lamps, repeaters, pistons verified in `redstone::tests::*`; comparator/observer/quasi-connectivity parity open)*.
- [~] Verify explosions, fire, gravity and other world interactions *(core TNT/gravity/fire ticks implemented; full vanilla parity open)*.
- [~] Complete mob spawning, AI, pathfinding, combat, drops and persistence *(11 core archetypes verified in `gameplay::entity::tests::*`; full vanilla roster/AI parity open)*.
- [~] Complete breeding, growth, taming and other species-specific behavior *(`passive_mob_breeding_spawns_baby_and_sets_cooldown` verified; full species parity open)*.
- [~] Implement villager professions, trades, restocking and related behavior *(`villager::VillagerMerchant` professions, trade offers, XP leveling, and restocking implemented & unit-tested; live merchant entity/screen wiring remains open)*.
- [~] Complete vehicles, bosses and dimension-specific entities *(`vehicles_bosses::VehicleState`, `BossState` for EnderDragon/Wither, and `DimensionMobKind` spawn rules implemented & unit-tested; live entity spawn/packet loop wiring remains open)*.
- [~] Complete biomes, structures, dimensions and survival progression *(Overworld/Nether/End dimension isolation & portals verified in `portals::tests::*`; vanilla structure generation open)*.
- [~] Complete commands, permissions, selectors and command execution *(`commands::tests::*` verified; full vanilla selector/command parity open)*.
- [~] Complete datapacks, recipes, loot, tags, functions and advancements *(custom JSON recipes, `loot_functions::LootTable`, `parse_mcfunction` + `/function` command, `AdvancementTracker` + `/advancement` command implemented & unit-tested; full vanilla datapack/predicate parity remains open)*.
- [~] Complete scoreboards, statistics and other scoped server features *(`ScoreboardState` objectives/scores/display slots, `/scoreboard` command, and `PlayerStats` implemented & unit-tested; clientbound scoreboard display packets remain open)*.
- [~] Compare every feature family against the 26.3 reference *(tracked in `docs/RADBYTE_FEATURE_CHECKLIST_26_3.md` & `docs/GAMEPLAY_LIMITATIONS.md`)*.
- [x] Preserve the documented custom deterministic worldgen option (`docs/STORAGE_FORMAT.md` §5, `worldgen::tests::*`).
- [ ] Treat exact vanilla seed parity as its own explicit completion gate *(not implemented; `docs/STORAGE_FORMAT.md` §5)*.
- [x] Do not claim exact seed parity unless independently verified *(explicitly disclaimed in `docs/STORAGE_FORMAT.md` §5 & `docs/GAMEPLAY_LIMITATIONS.md`)*.
- [~] Verify imported vanilla worlds separately from newly generated terrain *(`real_vanilla_chunk_decodes` passes; live vanilla 26.3 world copy test `[!]`)*.

## PHASE 9 — RADTOOLS, PACKAGING AND DEPLOYMENT
- [x] Audit every RadTools command and its failure behavior (`RadTools/src/release.rs`, `version_package.rs`, `provenance.rs` — 4 unit tests added & passing).
- [x] Verify version package creation, validation and integrity checks (`version_package::tests::create_rejects_existing_destination_and_missing_inputs`, `RadCore::version_package::tests::*`).
- [x] Verify release packaging for each supported OS and architecture (`release::tests::*`, `.github/workflows/release.yml`).
- [x] Check deployment files, examples and environment variables (`deploy/egg-*.json`, `examples/radon-guest-*`).
- [x] Verify archive contents, hashes, notices and documentation (`docs/RELEASE_INVENTORY.md`, `docs/OPERATIONS.md`).
- [~] Test installation from actual generated release artifacts. *(Release staging/notes verified in `RadTools`; live release-artifact smoke test on Windows/Linux tracked in Phase 11 `[!]`.)*
- [x] Document backup, upgrade, rollback and recovery (`docs/OPERATIONS.md`, `docs/VERSION_ARCHITECTURE.md`).

## PHASE 10 — CPU, PERFORMANCE AND RELIABILITY
- [~] Reproduce the approximately 0.18% CPU reading in the same panel. *(Analyzed in `docs/IDLE_CPU_INVESTIGATION.md` across TUI vs `--nogui`; live external panel reproduction remains `[!]`.)*
- [x] Identify which process or container the panel measures and how it calculates CPU percentage (`docs/IDLE_CPU_INVESTIGATION.md` §1).
- [x] Compare headless, interactive TUI and external-panel measurements (`docs/IDLE_CPU_INVESTIGATION.md` §2).
- [x] Record hardware, OS, build, configuration, sampling interval and duration (`docs/IDLE_CPU_INVESTIGATION.md`, `docs/PERFORMANCE_BASELINE.md`).
- [x] Profile idle wakeups and CPU time before making further changes (`docs/IDLE_CPU_INVESTIGATION.md`).
- [x] Reduce measured unnecessary work without changing required tick behavior (`ConsoleUi` event-driven wakeup & idle `--nogui` path).
- [x] Measure actual tick latency, memory, chunk work and save latency (`performance_baseline_chunkgen`: `seeded_25_chunks=75.84ms`, `sim_100_ticks=0.01ms`, `save_25_chunks=23.26ms`; `performance_baseline_proxy_concurrent_status`: `50_concurrent_status=7.39ms`).
- [~] Run proxy connection/slow-client tests and a multi-hour server soak. *(`e2e_slow_client_and_abrupt_backend_disconnect_bounded` & `soak_baseline_entities_and_chunks` exist; multi-hour wall-clock soak remains `[!]`.)*
- [x] Profile bottlenecks and compare repeatable before/after results (`docs/IDLE_CPU_INVESTIGATION.md`, `docs/PERFORMANCE_BASELINE.md`).
- [x] Verify gameplay, update, shutdown and persistence after optimization (`cargo test --workspace`).
- [x] Document tested player counts and workloads (`docs/PERFORMANCE_BASELINE.md`, `docs/OPERATING_LIMITS.md`).

## PHASE 11 — REAL-CLIENT AND RELEASE GATES
- [!] Test Minecraft Java 26.3 directly against RadServer. *(Externally blocked: requires live official MC 26.3 client.)*
- [!] Test Proxy -> Server and Proxy -> Limbo -> Server. *(Headless E2E verified; live MC 26.3 client test `[!]`.)*
- [!] Test fallback, backend restart, reconnect and player state. *(Headless E2E verified; live MC 26.3 client test `[!]`.)*
- [!] Test survival, containers, commands and admin permissions. *(Unit/headless verified; live MC 26.3 client test `[!]`.)*
- [!] Test online authentication with a legitimate account. *(Externally blocked: requires legitimate Mojang/Microsoft session.)*
- [!] Test representative client/backend versions in the published matrix. *(Headless E2E verified for `4–777`; live client tests `[!]`.)*
- [~] Run Windows and Linux formatting, lint, build and test gates. *(Windows `x86_64` `fmt`, `clippy`, `test`, `doc` verified locally; native Linux `x86_64` run tracked via CI / `[!]`.)*
- [!] Run data-dependent end-to-end tests with documented prerequisites. *(6 `headless_wire_e2e` tests require locally staged `versions/26.3` Mojang assets; `NOT RUN` here.)*
- [~] Run release-artifact smoke tests on each supported platform. *(Windows `x86_64` `cargo build --workspace --release --locked`, `rad-tools stage-release`, and `wasm32-unknown-unknown` guest builds verified; Linux `x86_64` release-artifact smoke test remains `[!]`.)*
- [!] Complete the provenance inventory and obtain the necessary redistribution/legal review. *(`rad-tools audit-provenance` automated scan available; legal sign-off is an external `[!]` gate.)*
- [!] Resolve release-blocking failures and document any external blockers. *(External blockers documented in `docs/AUDIT_MATRIX.md`, `docs/OPERATING_LIMITS.md`, and `docs/PROVENANCE_CLEAN_ROOM.md`.)*
