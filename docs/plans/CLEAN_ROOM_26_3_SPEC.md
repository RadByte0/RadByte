# Clean-Room Implementation Spec — Minecraft 26.3 (RadVersions/v26_3)

**Wave:** 11 (Agent 1 inventory) · **Targets:** Waves 13–15 · **Status:** inventory/spec only — no code changed by this document.

## 0. Provenance, method, and evidence base

This spec is derived **only** from this repository (RadByte `main` working tree):

- `RadVersions/v26_3/src/**` (103 `.rs` files, inventoried with line counts below),
- `RadCore/src/packet/play/*` protocol constants (e.g. `LevelChunkWithLight` in
  `RadCore/src/packet/play/world.rs:93`, play-state ID `46`/`0x2E`),
- existing tests/benches: `RadVersions/v26_3/tests/survival_e2e.rs` (2,344 lines),
  `RadVersions/v26_3/benches/chunk_bench.rs` (301 lines, Criterion),
  `#[ignore]`d perf tests in `world/worldgen.rs:1436,1595` and `world/mod.rs:2750`.

No third-party Rust Minecraft server source (Paper/Fabric/Velocity/etc.) was opened,
copied, or translated. No Mojang `--reports` output was found in the repo
(no generated `reports/` tree; only `.github/ISSUE_TEMPLATE/bug_report.yml`).
`versions/26.3/server-26.3.jar` (62 MB) is present in-repo but was **not** decompiled
for this spec; §6 lists generating `--reports`/datapack goldens from it as an explicit
pre-work item for Waves 13–15, since several gaps below are only provable against goldens.

Vanilla-mechanics statements are limited to well-known, observable 26.3 behaviours
(protocol IDs, Anvil layout, 1:8 portal scaling, light values 0–15) cross-checked
against constants already in this repo (`DataVersion 5023`, protocol `777`,
sections `-64..320`, light sections `-1..=24`).

### Headline corrections to the task's presuppositions

The inventory contradicts several assumed gaps — these areas are **more complete**
than the brief implies, and the real gaps are narrower/different:

| Brief presupposition | Reality in repo |
|---|---|
| “existing sky/block light code if any” | Full packet-time lighting exists (`world/anvil/mod.rs` `to_packet_with_tables_and_neighbors_dim`, ~450 lines) with vertical pass + 3D BFS + neighbour border seeding + `ChunkPacketCache`. The gap is that light is **never stored, never persisted, never sent incrementally** (§1). |
| “grep UpdateLight” | There is **no `UpdateLight` packet type at all** in RadCore (`packet/play/mod.rs` registry has `LevelChunkWithLight => 46` only, no light-update entry). Live light changes after block place/break are therefore invisible to connected clients until a chunk resend. |
| Anvil roundtrip largely missing | Region I/O, vanilla chunk import/export, `entities/*.mca`, and `playerdata/*.dat` all exist with tests. Gaps are specific: light/heightmaps not written on save, block-state property fidelity on import, `poi/`, chunk-status/heightmap preservation (§2). |
| Portal 1:8 mapping a gap | 1:8 scaling exists (`net/tick.rs:1834-1842`, `div_euclid(8)` / `saturating_mul(8)`). Gaps are search radius, spawn safety, cooldown/portal-state fidelity, End-return specifics (§3). |
| `world/villagers.rs` “exists — assess” | It exists (242 ln) **and duplicates** `gameplay/villager.rs` (283 ln) with a different profession/trade model; only the `world/` schedule helper is wired into tick, only the `gameplay/` merchant type is stored in `ServerState`. Neither is reachable from a trade UI (§4.7). |
| Bosses to build | Two parallel boss models exist: `gameplay/bosses_and_beacons.rs` (167 ln, dragon crystal heal + wither charge/armour, beacon tiers — apparently unwired) and `gameplay/vehicles_bosses.rs` (205 ln, `BossState` wired into `ServerState.bosses`, spawned only via commands). Neither ticks from gameplay (§4.8). |
| A* pathfinding missing | Two A* implementations exist: `world/ai.rs:98 find_path_3d` and `gameplay/pathfinding.rs:64 find_mob_path`, with different cost/headroom rules. Gap is consolidation + vanilla traversal rules, not greenfield (§4.5). |
| `simulation_profile` in `config/` | **Absent.** No `simulation_profile`/`SimulationProfile` anywhere in the repo (grep: 0 hits). `RadVersions/v26_3/src/config/mod.rs` (2,295 ln) has `difficulty`, `game_mode`, `simulation_distance`, gamerule defaults hard-coded in `level.dat` writing, but no balanced/vanilla profile switch (§4.1). |
| `survival_e2e` tests to be written | `RadVersions/v26_3/tests/survival_e2e.rs` already exists (2,344 ln, ~25 tests incl. live TCP bot, crafting, smelting, mob combat, persistence). It contains **wall-clock assertions** (e.g. lines 969, 1011, 1491, 1627, 1633-1671) that must be converted to deterministic tick-count/Criterion gates (§5). |

### Top 10 gaps (ranked)

1. **Light is ephemeral**: computed only inside `ChunkColumn::to_packet_with_tables_and_neighbors_dim`
   (`world/anvil/mod.rs:919-1366`); `ChunkColumn` stores only optional preserved
   `vanilla_light` from disk (`mod.rs:245-252,271`), cleared on any edit (`world/mod.rs:1877`).
   No per-chunk light storage in `WorldState`, no incremental relight on block change,
   no `UpdateLight` packet in RadCore. Wave 13 Agent 1 core work.
2. **Saved chunks lose light and heightmaps**: production save path
   `world/mod.rs:72-78 encode_chunk_column_for_storage` always passes
   `template_raw_nbt=None`; the exporter (`anvil/mod.rs:1727-1883`) then writes
   sections with only `block_states`/`biomes` (plus `Y`), root gets only
   `DataVersion/xPos/yPos/zPos/LastUpdate/InhabitedTime/Status`. No `SkyLight`/`BlockLight`
   arrays, no `Heightmaps` compound. Every save→load forces full packet-time relight
   and loses neighbour border seeding from disk light.
3. **Anvil import drops most block-state properties**: `vanilla_block_entry_to_state_with`
   (`world/anvil/region.rs:44-112`) special-cases only wheat/water/redstone_lamp/
   redstone_wire/oak-spruce-birch log/lever; everything else falls back to
   `default_state` (facing, half, open, snow layers, etc. lost on import). Export
   (`state_to_vanilla_block_entry_with`, `region.rs:115 ff`) does write `Properties`,
   so roundtrip is asymmetric.
4. **No `simulation_profile` (balanced/vanilla) config**: absent from
   `config/mod.rs` `ServerConfigFile`/`ServerConfig` and from `config/templates/*`.
   All “balanced” simplifications (fixed fluid delays, abstract crop/fluid helpers in
   `sim/lighting_and_growth.rs`, `fluids_fire_gravity.rs`) are unconditional.
5. **Fluid/fire/gravity growth helpers are dead-code or partial**: `world/sim/fluids_fire_gravity.rs`
   (195 ln) and `mechanics.rs` (137 ln) are `#[allow(dead_code)]` pure helpers;
   the live path in `sim/mod.rs:1553-1731 step_fluid_spread` lacks flowing→source
   lava/water rules for falling cases, `pointed_dripstone` gravity (listed in helper
   `is_gravity_block_name` but not in live `is_gravity_block`, `sim/mod.rs:40-48`),
   fire spread (live: only extinguish when unsupported, `mod.rs:1239-1247`).
6. **Recipes: three disjoint systems, none is the full vanilla set**:
   hard-coded matches in `gameplay/inventory/mod.rs:539-1071` (`update_craft3x3_result`
   — oak-only planks/sticks/tools etc.), datapack loader for a **custom** JSON schema
   (`inventory/recipes.rs`, `<world>/datapacks/recipes/*.json`, numeric IDs, 3×3 exact-grid),
   and `inventory/vanilla_recipes.rs` (109 ln) which only deserialises `VanillaRecipeKind`
   + 3 scalar helpers (enchant costs, anvil XP, 6 brewing transitions) with no registry.
   No loader for vanilla `data/minecraft/recipe/*.json` (shaped pattern/key, shapeless,
   smelting/blasting/smoking/campfire, stonecutting, smithing) exists.
7. **Villager duplication + no trade surface**: `world/villagers.rs` (schedule,
   workstation→profession for 13 professions, golem/raid stubs) vs `gameplay/villager.rs`
   (5 professions, 1–2 offers each, tier unlock). `ServerState.villagers` holds the latter;
   tick uses only `VillagerSchedule::for_day_time` (`net/tick.rs:522`); no OpenScreen/trade
   packet path, no persistence, no gossip/price demand. Workstation claim exists only as a pure fn.
8. **Bosses duplicated and unwired**: `bosses_and_beacons.rs` (dragon phases/crystal heal,
   wither spawn-charge/armour, beacon tiers) is not referenced by `net/`; `vehicles_bosses.rs`
   `BossState` is stored (`net/mod.rs:584`) and command-spawned (`net/commands/mod.rs:1148-1155`)
   but never ticked — no dragon flight AI, crystal linkage to placed crystals, exit/memorial
   dragon-egg flow, respawn ritual, or wither block-destruction/projectiles; no boss-bar
   broadcast from tick (only `boss_bar_progress()` accessor).
9. **Natural spawning ignores real light**: `gameplay/entity.rs:1049 try_natural_spawn`
   fabricates `light = if is_night {0} else {15}` (line 1062) instead of reading chunk light;
   `survival::can_spawn_mob` (`survival.rs:36-50`) and `world/ai.rs:185 can_natural_spawn`
   encode two different rules (block-light==0 vs hostile==light 0 / passive ≥9). Depends on gap 1.
10. **Bed/sleep is a stub**: pure helpers exist (`gameplay/player_lifecycle.rs:82-106
    evaluate_bed_use/should_skip_night`, gamerule `players_sleeping_percentage` in
    `world/gamerules.rs:25`), but live use-item handling (`net/play/use_item_on.rs:421-431`)
    unconditionally sets `bed_spawns` + chat in Overworld daytime-or-night alike, never calls
    the helpers, never sets a sleeping state, and `net/tick.rs` has **zero** sleep/night-skip
    references — time never skips, monsters-nearby check absent, Nether/End bed explosion absent,
    `bed_spawns` is memory-only (not persisted in `SavedPlayerData`).

---

## 1. Lighting & growth — Wave 13 Agent 1

### 1.1 Current state (evidence)

| Area | File (lines) | What exists |
|---|---|---|
| Standalone BFS helper | `world/sim/lighting_and_growth.rs` (274) | `propagate_light_bfs(sources, is_sky, opacity)` (l.9): HashMap-based 6-dir BFS, sky downward-with-opacity-0 = no decay (l.48-52), hard Y clamp `-64..320` (l.41). Growth helpers: `step_crop_age` (l.87, light≥9 or nether wart), `step_grass_block`, `should_leaf_decay`, `leaf_distances_from_logs` (l.145), `should_melt_ice_or_snow` (block>11), copper stages. Unit tests only for the helper itself (l.219,230,251). **Not called by packet or tick code** (grep: only its own tests). Module is `#[allow(dead_code)]` in `sim/mod.rs:8`. |
| Packet-time lighting | `world/anvil/mod.rs` (2,674) `to_packet_with_tables_and_neighbors_dim` l.919-1366 | (a) Vanilla fast path l.948-990: if full-range, clean, `vanilla_light.is_some()` → emit preserved nibbles + recomputed MOTION_BLOCKING heightmap. (b) Else: column vertical skylight pass l.996-1032, 3D sky flood-fill seed scan l.1034-1096 + neighbour `vanilla_light` border seeding l.1098-1141 + BFS l.1143-1188; block-light emitter scan l.1212-1235 + neighbour seeding l.1237-1283 + BFS l.1285-1329. Light sections: 26 (`OVERWORLD_SECTIONS+2`, l.947); dimension window sliced l.1198-1202/1334-1338 (Nether/End `4..20` via `section_range_for` l.814). |
| Light tables | `world/anvil/region.rs:930-1066` | `block_light_emission_with` (hand table: glowstone/lava/fire/sea_lantern/shroomlight/jack_o_lantern/beacon/end_rod/lantern=15, torch/end_portal=14, nether_portal=11, soul=10, redstone torch=7, brewing=1) and `block_light_opacity_with` (transparent name list l.970-993, water/ice/cobweb=1, `*_leaves`=1, `*_glass`/`*_pane`=0, else collision-shape FULL⇒15 else 0). `LightTables::from_provider` builds 32,768-entry tables (l.1027). |
| Packet cache | `world/anvil/mod.rs:280-460` | `ChunkPacketCache` (512 entries / 32 MiB, `RwLock`), key = dim + tables_id + coords + window + centre fingerprint (revision+dirty+vanilla-light hash) + 4 neighbour border fingerprints (`packet_cache_key` l.870). Eviction via `remove_chunk` required on column replace (documented l.403-413). |
| Live growth tick | `world/sim/mod.rs` (1,875) | `SimAction::CropGrow` only for wheat range, fixed +20 ticks, no light/hydration check (l.1218-1238); leaf distance/decay recomputed live (`recompute_leaf_component` l.1739). No random-tick system: `DEFAULT_RANDOM_TICK_SPEED=3` constant exists (`lighting_and_growth.rs:5`) and gamerule is written to `level.dat`, but tick code never rolls random ticks per chunk section. |
| Protocol | `RadCore/src/packet/play/world.rs:93-159`, `mod.rs:1019` | `LevelChunkWithLight` (46/`0x2E`) with masks+arrays. **No `UpdateLight` packet type or registry entry anywhere in RadCore or v26_3.** |
| World store | `world/mod.rs` (2,965) | `chunks: FxHashMap<(DimensionId,i32,i32), Arc<ChunkColumn>>` (l.398); `set_block` clears `vanilla_light` (`anvil/mod.rs:699`, `world/mod.rs:1877`); `chunk_packet_in` l.667 ff. encodes neighbours; `WorldState` itself is behind `parking_lot::RwLock` in `ServerState` (`net/mod.rs:550`). Generation runs outside the world lock via `GenerationHandles` (test `generation_handles_are_independent_of_the_world_lock`, `world/mod.rs:2717`). |

Known correctness smells to fix under this item (all in the packet-time path):

- Sky BFS seed scan (l.1034-1096) only queues cells with `cur>1` that can raise a
  neighbour, and skips `Uniform(0)` sections above `min_active_sec+1` (l.1040-1044) —
  under-hill/cave-mouth propagation depends on `min_active_sec` bookkeeping.
- Block-light neighbour seeding uses `level - (1+opacity)` (l.1274) while in-chunk BFS
  also uses `1+opacity` (l.1313), but sky uses `opacity.max(1)` (l.1084,1171) — the
  `propagate_light_bfs` helper uses yet another rule (`drop = op.max(1)`, 0 going down
  for sky). Three different attenuation rules must be unified to vanilla (opacity,
  min 1, except sky straight-down through opacity-0 keeps 15).
- Emission/opacity tables are name-list based; any block not listed and without a
  single FULL collision box is opacity 0 (e.g. slabs/stairs/fences correctly 0 for sky
  but wrong for block-light attenuation semantics of partial blocks — vanilla uses
  per-block light-opacity function, not collision coincidence).
- Heightmap sent is only MOTION_BLOCKING (kind 4, l.978/1350), recomputed by full
  column scan `packed_motion_blocking_heightmap_for` l.1372 (37 longs, 9 bits/col) on
  every dirty encode — no stored heightmaps (WORLD_SURFACE/OCEAN_FLOOR absent).

### 1.2 Required work (Wave 13 Agent 1)

1. **Stored light model**: add per-chunk `sky_light[26]` + `block_light[26]` nibble
   arrays (2048 B each, same layout as `VanillaChunkLight`) owned by `ChunkColumn`
   (replacing/augmenting `vanilla_light: Option<Box<…>>`), plus `light_dirty`/
   `light_revision` separate from content `revision`. Invariant: after generation,
   import, or any `set_block`, stored light is either valid or marked dirty with the
   dirty region recorded; packet encode **never** recomputes a clean column.
2. **Incremental BFS relight engine** (new code in `world/sim/lighting_and_growth.rs`
   or sibling `world/light.rs`): decrease phase (remove old light from changed
   block + neighbours, bounded by old level) then increase phase (re-propagate from
   emitters/sky, opacity from `LightTables`). Must handle: sky columns (top-down
   15 until opacity>0), cross-chunk borders (3×3 chunk neighbourhood, no loading of
   absent chunks — treat missing neighbour border as 0/15-sky-above as per vanilla
   “light propagates into unloaded chunk edges only from loaded data” rule to be
   pinned by golden tests, §6 Q1), dimension windows (Nether has no sky light —
   world/mod `dimension_window_slices…` test expects sky mask `0x3_FFFE`, empty `0x1`,
   17 arrays; End similar), section above/below padding sections.
3. **`UpdateLight` packet**: add `ClientboundUpdateLightPacket` to RadCore play
   registry (ID to confirm against 26.3 goldens — do **not** guess; task §6 Q2),
   wire `WorldState::set_block_in` → relight → per-player light-update broadcast
   (players viewing affected chunk ± border sections) in `net/play/{mod,mining,use_item_on}.rs`
   block-change paths, replacing today’s “nothing” behaviour. Chunk resend
   (`LevelChunkWithLight`) remains only for first send / dimension switch.
4. **Persist light**: exporter writes `SkyLight`/`BlockLight` ByteArrays per section
   from stored light (not stale template), importer keeps them (§2). Remove reliance
   on `template_raw_nbt` for light correctness.
5. **Random-tick growth** (same agent, second half): per-section random tick rolls
   driven by gamerule `randomTickSpeed` (default 3, `world/gamerules.rs`), dispatching
   to existing helpers (`step_crop_age` needs hydration/farmland rules, grass spread/decay,
   leaf decay already live, ice melt `should_melt_ice_or_snow`, tall plants, sapling
   growth hook). Keep `SimAction::CropGrow` scheduled path for vanilla profile only (§4.1).

### 1.3 Invariants / perf guardrails

- `generate_chunk ≤ 2.5 ms` per chunk (release, Criterion `benches/chunk_bench.rs`
  `generate_chunk/seeded_vanilla_overworld`): relight during generation must be
  inside generation (initial sky+block pass over the new column + border fix from
  already-loaded neighbours), budgeted like the existing `abi.rs:1090` “2 ms target”
  note. Packet encode of a clean column must be O(sections) copy only.
- **No global `RwLock<WorldState>` held during generation or BFS**: generation already
  runs lock-free (`GenerationHandles`); relight must follow the same pattern —
  snapshot `Arc<ChunkColumn>`s, compute light lock-free, publish via `Arc::make_mut`
  under a short write lock. `ChunkPacketCache` key must add light-revision (today it
  folds in `dirty`+vanilla-light hash, `anvil/mod.rs:887-897` — extend, don’t bypass).
- Determinism: BFS order must be fixed (queue discipline + tie-breaking) so light
  nibbles are byte-identical across runs/saves — required for golden tests.
- Memory: 26×2×2048 B ≈ 106 KB/chunk stored light; document cap interaction with
  `DEFAULT_MAX_CACHED_CHUNKS` (`world/mod.rs`) and packet cache 32 MiB.

### 1.4 Acceptance tests (deterministic, no wall-clock)

| # | Test (proposed name in `survival_e2e.rs` / unit) | Asserts |
|---|---|---|
| L1 | `survival_e2e_light_torch_place_and_break_updates_packet` | Flat bedrock arena, place torch → stored block-light at distance 1 = 13, distance 7 = 7 (level 14−7), capped by wall opacity; break → all-zero after decrease phase; client receives `UpdateLight` (or chunk resend pre-packet) with matching nibbles; re-encode clean = stored nibbles byte-equal. |
| L2 | `lighting_sky_column_and_overhang_bfs` (unit, `lighting_and_growth` tests) | Open sky column = 15 to ground; 1-thick roof → under-roof horizontal falloff 14,13,…; cave mouth side-entry matches golden nibble map (fixed seed/geometry, no RNG). |
| L3 | `lighting_cross_chunk_border_seeding` | Torch at chunk border (x=15) lights x=0 of east chunk; neighbour unload/reload preserves stored light; cache key misses when neighbour border changes (extend existing `neighbor_vanilla_light_change_misses_and_matches_direct`, `anvil/mod.rs:2277`). |
| L4 | `lighting_nether_no_sky_end_window` | Nether packet: sky arrays all-empty pattern from existing `dimension_window_slices_sections_light_and_heightmap` (`anvil/mod.rs:2033`); End likewise; stored sections sliced correctly. |
| L5 | `survival_e2e_growth_random_tick_light_gate` | Wheat at light(block+sky combined) <9 does not age over N ticks; ≥9 ages; nether wart ages in dark; grass decays under opaque cover (light<4) per `step_grass_block`. Fixed tick counts, seeded RNG. |
| L6 | Perf gate (Criterion, not `assert!(elapsed<…)`) | `generate_chunk` + initial light ≤2.5 ms median in `chunk_bench.rs`; relight of single-block change bounded (assert on visited-cell counter, deterministic, not time). |

---

## 2. Anvil roundtrip — Wave 13 Agent 2

### 2.1 Current state (evidence)

| Subsystem | File (lines) | State |
|---|---|---|
| Region file I/O | `world/anvil/region.rs` (1,558) | `AnvilRegion::read_chunk_payload_checked`/`read_subdir_chunk_payload_checked` (l.441/450), `read_all_payloads_from_file` (l.506), `write_chunk_payload` (l.562), `write_subdir_chunk_payload` (l.572), `_batch` (l.675) with sector-reuse/power-loss-safe rewrite (comments l.746-866), header cache + per-file locks (l.256-319). Subdir = `DimensionId::anvil_subdir()` (`world/worldgen.rs:76-82`: Nether `DIM-1`, End `DIM1`, Overworld root `region/`). |
| Chunk decode | `anvil/mod.rs:1519 decode_vanilla_nbt_chunk_with_metadata_and_provider` | Preserves `DataVersion`, `block_entities`, `block_ticks`, per-section `SkyLight`/`BlockLight` (2048 B) into `vanilla_light`, biome palettes+cells. `VanillaImportChunk` (`region.rs:33-42`). Unknown palette entries → `ForeignOrCorrupt` (hard fail, no quarantine). |
| Chunk encode | `anvil/mod.rs:1727 export_to_vanilla_nbt_with` + `:1887 export_to_vanilla_storage_bytes_with` (zlib) | Template-preserving root/sections; writes `block_states` (via `region.rs:179 encode_section_block_states_with`, Properties included l.173) + `biomes`. **Does not write `SkyLight`/`BlockLight` from `vanilla_light`/stored light** (only survives if template section already had them, since `sec_map` is retained l.1780). Production path passes `template=None` (`world/mod.rs:78`) ⇒ saved chunks have no light arrays at all. Root without template: `DataVersion=5023, xPos, yPos=-4, zPos, LastUpdate=0, InhabitedTime=0, Status=minecraft:full` (l.1745-1754) — **no `Heightmaps`, no `isLightOn`, no `block_ticks` unless present, `yPos` hardcoded -4**. |
| Block-entity/tick load | `world/mod.rs:895-980` | `load_all_block_entities_and_ticks_from_mca`, per-chunk variant, `extract_be_and_ticks` (l.946) — scans all dims on startup. `set_chunk_block_entities` (l.824). Live block entities themselves live outside chunks: `world/containers.rs` (513 ln, `containers.json`), `sim/furnace.rs:256 FurnaceStore` (`furnaces.json`), brewing stands in `ServerState` (`net/mod.rs:578`) — **not** synchronised into chunk `block_entities` on save (chests/furnaces would export as bare blocks in vanilla `.mca` unless separately merged). |
| Entities file | `gameplay/entity.rs` (3,993) l.2674-3086 | `load_dropped_items_from_world_mca`, `load_entities_in_chunk_from_mca` (l.2687), `load_entities_from_world_mca` (l.2718), `write_dropped_items_to_world_mca` (l.2916), `write_entities_to_world_mca` (l.3086) + manifest of written chunks (l.2924-3079). Roundtrip tests `dropped_items_vanilla_entities_mca_roundtrip` (l.3630), `mobs_and_items_vanilla_entities_mca_roundtrip` (l.3827). |
| `level.dat` | `world/mod.rs:108-387 LevelMetadata` | Gzipped named NBT load (cap 4 MiB, corrupt → quarantine `level.dat.corrupt[.N]`, missing → defaults) / atomic write with `level.dat_old` rotation. Fields: LevelName, RandomSeed (+`WorldGenSettings.seed` fallback), Time, DayTime, SpawnX/Y/Z (+ nested `spawn.pos` fallback), GameType, DataVersion=5023 default, hardcoded weather/GameRules subset (l.328-340: only 7 gamerules), dimensions map stub (l.342-357). **Unknown tags dropped on rewrite** (struct roundtrip, no unknown-field preservation). |
| Player data | `net/persistence.rs` (361) + `net/mod.rs:1412-1594` | `SavedPlayerData::to_nbt/from_nbt` (Pos, Rotation, Health, foodLevel, foodSaturationLevel, XpLevel/XpP/XpTotal, playerGameType, SelectedItemSlot, Dimension, Inventory w/ vanilla slot mapping + components, custom `rad_stats`). Load candidates: `players/data/<uuid>.dat`, `players/<uuid>.dat`, `playerdata/<uuid>.dat`, legacy JSON (l.1438-1457). Save mirrors to `playerdata/` too (l.1584). Stats JSON separate (`format_vanilla_player_stats` l.320, custom keys `radbyte:*`). **Missing vanilla fields**: `SpawnX/Y/Z`+`SpawnForced` player spawn, `seenCredits`, `abilities`, `EnderItems`, `recipes`/`unlocked_recipes`, `tags`, `attributes`, `effects`, `FallDistance`, `Motion`, `OnGround`, `Dimension` scale handling beyond name match, `LastDeathLocation`. |
| Migration | `world/migrate.rs` (444) | Legacy JSON (`playerdata/*.json`, `containers.json`, `furnaces.json`) item-ID remap (9 hardcoded IDs l.51-64), backup to `backups/pre-777-<ts>/`, dry-run, quarantine for ambiguous state 190 and truncated `.mca` (<8192 B), `schema_version.json` marker (v2/protocol 777), rollback (l.290). Region scan is size-only (l.220-250) — does not decode/repair chunks. Not wired into normal startup load (grep callers: own tests only). |
| Checkpoint (internal) | `anvil/mod.rs:537-670` | `encode_raw_checkpoint/decode_raw_checkpoint` — RadByte-internal hot-reload + `RAD1` storage format (`region.rs:8-28 detect_storage_format`). Must not be confused with vanilla roundtrip. |
| POI / structure starts | — | **Absent**: no `poi/*.mca` anywhere (grep `poi` = false positives only), no `StructureStarts`/`References` preservation on chunk export (template pass-through is the only mechanism). |

### 2.2 Gaps for full Vanilla/Paper-26.3-equivalent roundtrip

“Paper-equivalent” here means only the on-disk contract: a world directory written by
RadServer must load in vanilla 26.3 (and vice versa) without losing blocks, light,
block entities, entities, or player state. (No Paper-specific formats are in scope.)

1. Export writes stored light + heightmaps (`HEIGHTMAP`/`MOTION_BLOCKING`/
   `WORLD_SURFACE`/`OCEAN_FLOOR` as vanilla writes — confirm set from goldens, §6 Q3)
   and correct `yPos` per dimension window; preserves `Heightmaps`, `isLightOn`,
   `Status`, `LastUpdate` if template present; when `template=None` still emits a
   vanilla-valid chunk.
2. Import property fidelity: replace name-special-cases in
   `vanilla_block_entry_to_state_with` with generic provider-driven
   name+`Properties` → state resolution (registry state-property matching, as
   `state_with_properties` already used elsewhere); unknown name/property combos →
   quarantine-listed error, not silent `default_state`. Symmetric check with export.
3. Block-entity sync: on save, merge live stores (`containers.json` chests,
   `FurnaceStore`, brewing stands) into chunk `block_entities` NBT (and split on
   load — today `load_all_block_entities_from_mca` extracts compounds but gameplay
   stores are JSON-side; define single source of truth per BE type). Signable/
   banner/beacon/jukebox/spawner/piston BE payloads currently pass through opaquely —
   keep opaque pass-through, add golden test proving byte-stability.
4. `level.dat` unknown-tag preservation (keep raw `Data` compound, overlay known
   fields), full GameRules read/write (today 7 of `world/gamerules.rs` set written;
   load ignores `GameRules` entirely — check `try_load_from_dir` l.239-276: no gamerule parse),
   `WorldGenSettings` dimensions/generator/seed preservation, `Player` compound in
   single-player-style files (read if present).
5. Playerdata to vanilla completeness (§2.1 missing fields) + `players/data/` as the
   primary path (currently load tries it first l.1438 but save’s primary is
   `playerdata/` + mirror — pick canonical pair and test vanilla-written fixture load).
   `stats/*.json` custom-key divergence (`radbyte:blocks_broken` vs vanilla
   `minecraft:mined` etc.) — at minimum stop corrupting vanilla stats files on load/save.
6. `entities/*.mca`: verify written-record manifest logic (l.2924-3079) against
   vanilla expectations (empty-chunk records, `DataVersion`, entity `UUID`/`Pos`/
   `Motion` completeness); add fixtures: vanilla-written entities file → RadServer load
   → re-save → vanilla-readable (parse with RadByte’s own decoder + field assertions).
7. `poi/*.mca`: minimum viable = preserve-on-template-pass-through + never delete
   unknown dimension files; full POI generation only if villager workstation claiming
   (§4.7) is implemented in vanilla profile.
8. Chunk-status guard: refuse to overwrite (or quarantine) chunks whose `Status`
   is not `minecraft:full` on import instead of decoding partial chunks as full.

### 2.3 Test strategy (all deterministic file-fixture tests)

| # | Test | Asserts |
|---|---|---|
| A1 | `anvil_roundtrip_fixture_all_features` | Build chunk with: varied palette states+properties, biome cells, torch (block light), roof (sky gradient), chest BE, furnace BE, block_tick. Export (template=None) → decode → fields/states/light/BE/ticks equal; re-export → stable (second export nibble-equal to first). |
| A2 | `anvil_import_property_fidelity` | Table of (name, Properties) → expected state via provider for ≥40 representative blocks (stairs facing/half, slabs type, door half/open, bed part/facing, repeater delay/powered/locked, piston extended). No silent default fallback. |
| A3 | `anvil_saved_chunk_has_light_and_heightmaps` | `save_dirty_chunks` on dirty generated chunk → raw NBT contains 2048-B `SkyLight`/`BlockLight` per non-empty section + `Heightmaps`; reload via fresh `WorldState` yields `vanilla_light`/stored light equal to pre-save packet light. |
| A4 | `level_dat_roundtrip_preserves_unknown_tags_and_gamerules` | Fixture `level.dat` with extra tags + full GameRules → load → mutate time → write → unknown tags present, gamerules intact, `DataVersion` unchanged. |
| A5 | `playerdata_vanilla_fixture_roundtrip` | Vanilla-shaped `<uuid>.dat` fixture (all §2.2.5 fields) → `SavedPlayerData::from_nbt` → `to_nbt` preserves fields; live join restores spawn/XP/inventory incl. components (extend `net/tests/persistence.rs` patterns). |
| A6 | `entities_mca_roundtrip_manifest` | Spawn mob+item, save, restart `EntityManager` from `.mca` only, assert identity/pos/hp/item; save again, assert no duplicate/loss across dims (extend `entity.rs:3827` test). |
| A7 | `migrate_dry_run_then_apply_then_clean` (exists, extend) | Existing `world/migrate.rs` tests (l.330,388) + new: truncated/corrupt `.mca` quarantined not loaded; rollback restores bytes (hash-compare). |
| A8 | Golden interop (manual→automated) | World dir written by RadServer opened by vanilla 26.3 dedicated server jar headless (`--reports`/`check`datafixer path or plain boot+stop) — record outcome; keep as documented manual gate until CI fixture exists. Do not fabricate a pass. |

---

## 3. Nether / End / portals — Wave 13 Agent 3

### 3.1 Current state (evidence)

| Subsystem | File (lines) | State |
|---|---|---|
| Portal frame logic | `world/portals.rs` (525) | `try_light_nether_portal` (l.19; X/Z axis search, width 2–21, height 3–21, obsidian frame verified l.128-143), `invalidate_broken_nether_portal` (l.163, BFS clear), `try_activate_end_portal` (l.220; 3×3 ring, eye-state heuristic `st < min+4` l.236), `find_or_create_nether_portal` (l.282; search ±16 x/z, y `MIN+4..120` l.303-307; else builds minimal 2×3 frame with obsidian floor + 3×4×3 air clear l.345-381), `ensure_end_spawn_platform` (l.394; 5×5 obsidian at y=48, x 98–102, z −2–2). Tests: real-registry portal test (l.444, skipped if package dir absent), mob-roster parse test (l.422). |
| Portal travel | `net/tick.rs:1726-1869 step_player_portals_with_scratch` | Per-player `(ticks_in_portal, cooldown)` in `ServerState.portal_state` (`net/mod.rs:543`). Nether: threshold 80 ticks survival / 1 creative (l.1824), cooldown 80 (l.1828), **1:8 scaling present** (l.1834-1838: `div_euclid(8)` overworld→nether, `saturating_mul(8)` back), target via `find_or_create_nether_portal`, then `switch_player_dimension_at` + broadcast created blocks (l.1852-1868). End: instant on contact (cooldown 40), End→Overworld spawn = config spawn (l.1804-1809), Overworld→End = platform `(100.5,49,0.5)` (l.1812). Called every tick (l.578). |
| Portal lighting/breaking hooks | `net/play/use_item_on.rs:673`, `net/play/mod.rs:1883-1891`, `use_item_on.rs:573-596` | Flint-and-steel path lights nether portal; eye-of-ender on frame calls `try_activate_end_portal`; block-break of obsidian/nether_portal calls `invalidate_broken_nether_portal`. End-frame mining is blocked (`mining.rs:61-62`). |
| Nether generation | `world/vanilla/nether.rs` (570) | `VanillaNetherGenerator::generate_chunk` (l.278) + datapack path (l.384); 5 biomes via `biome_at` (l.257: wastes/crimson/warped/soul-sand/basalt with simple noise thresholds); terrain fills to bedrock ceiling/floor pattern with biome surface swaps (l.332-344). **No structures**: grep for fortress/bastion/ruined_portal in `nether.rs` = only `region_structure_chunk` import (l.12); no fortress/bastion placement, no glowstone/gravel patches guarantee, no lava-sea level correctness beyond `NETHER_LAVA_LEVEL` const (l.35 area palette). |
| End generation | `world/vanilla/end.rs` (474) | Heuristic main island (`dist<96` cone l.243-251, bedrock at centre l.249-251) + outer islands `dist≥1000` noise (l.252-262) + `place_obsidian_pillars` (l.401); datapack path (l.277) with documented caveats (l.104-109: `end_outer_islands` stub ⇒ only main island; biome heuristic). **No End City, no gateway portals, no chorus generation beyond palette field, pillar heights approximate** (doc l.275). |
| Overworld structures/features | `world/vanilla/structures.rs` (2,456), `features.rs` (4,804) | 14 `StructureKind`s (l.101-116) with placement sets for template kinds (village/outpost/ruined portal/shipwreck/ocean ruin/igloo/pyramids/monument…), procedural mineshaft/stronghold/buried treasure; `stronghold_chunks(seed)` ring (l.446; test asserts 128, `vanilla/mod.rs:1806`); template resolution/rotation/mirror (l.482-633). Features: tree palette for 9 wood types + huge mushrooms, cactus/sugar-cane/kelp, ores via `ORE_STEP` (l.16-17), geode blocks — datapack-driven decoration exists for Overworld. |

### 3.2 Gaps

1. **Portal search fidelity**: search box ±16 blocks / y≤120 and “nearest by squared
   distance” (l.302-318) diverges from vanilla (search ~128-block radius in target
   dimension, prefers portal in same plane/closest by scaled distance, Y clamping to
   dimension bounds, portal-plane matching). Created portal is always X-facing 2×3 at
   clamped `base_y ∈ [MIN+8,110]` with dirt-block clearing — no vanilla “find safe spot”
   (lava/water avoidance in Nether, obsidian-platform guarantee), no linking memory
   (portal↔portal pairing) so return trips may create a second new portal.
2. **Portal block rules**: `try_light_axis` accepts only air/fire/existing-portal
   interiors and full obsidian frame including corners — vanilla allows corners to be
   any solid block; crying obsidian not rejected explicitly; axis detection order and
   portal `axis` property state (`min_state` vs `min_state+1`, l.145-149) assume
   contiguous 2-state layout — verify against registry, don’t assume.
3. **End portal**: eye-in-frame detection (`st < min+4`) is a heuristic over state IDs;
   ring check tolerates any Y provided by caller and searches 5×5 centres (l.239) but
   doesn’t verify frame orientation/eye-facing states needed for dragon-fight lock;
   no End gateway return, no exit-portal creation on dragon death (§4.8), `ensure_end_spawn_platform`
   overwrites blocks unconditionally (destroys player builds if called again — callers
   must gate on “first entry”, currently called on every transit l.1811).
4. **Nether generation**: add fortress + bastion structure sets (reuse
   `structures.rs` placement/template machinery or procedural builders), nether
   vegetation/ore features (nether quartz, ancient debris, glowstone clusters, crimson/
   warped trees, soul-sand patches) — currently surface-block swaps only. Confirm
   height `0..128` vs dimension window `0..256` interplay in packet slicing (existing
   test `anvil/mod.rs:2071` expects that).
5. **End generation**: outer-island density function (replace stub), End City +
   gateway placement on outer islands, chorus trees, pillar crystal placement hooks
   (§4.8 dragon needs crystal positions matching pillars, incl. two pink-crystal pillars).
6. **Dimension travel edge cases**: portal cooldown in ticks vs vanilla 300-tick
   nether-portal cooldown config, entity (non-player) portal travel (absent — mobs/items
   never transition), falling-into-portal dismount, respawn-dimension memory
   (`Respawn` packet dimension field already sent — verify on bed-spawn respawn §4.9).

### 3.3 Acceptance tests

| # | Test | Asserts |
|---|---|---|
| P1 | `survival_e2e_portal_1_to_8_roundtrip` (live bot or tick-level) | Enter portal at overworld (80,64,80) → arrive nether near (10, y,10) feet-block is portal-exit; return → overworld near original portal (same created/existing portal, no second portal built); cooldown prevents immediate re-trigger for exactly the configured ticks (tick counters, not sleeps). |
| P2 | `portal_lighting_frame_rules` (unit) | Corners non-obsidian allowed; crying obsidian frame rejected; width 2/21, height 3/21 boundaries; axis property correct for X and Z frames; broken frame clears exactly connected portal blocks (extend `portals.rs:444`). |
| P3 | `end_portal_ring_activation_and_platform_once` | 12 frames + 12 eyes → 3×3 `end_portal`; transit → End platform intact; second transit does not clear a block placed on platform. |
| P4 | `nether_structure_presence_seeded` | Fixed seed scan: fortress start chunk exists within expected region grid and generates nether-brick blocks; bastion template/procedural blocks present (counts, deterministic). |
| P5 | `end_outer_islands_and_city_seeded` | Fixed seed: outer island blocks beyond 1000 blocks exist; ≥1 End City bounding box intersects generated chunks; gateway block present in ring. |
| P6 | Perf | `find_or_create_nether_portal` search bounded: assert expansion counter ≤ configured cap (deterministic), no world-lock held during search (snapshot pattern). |

---

## 4. Survival parity gaps — Waves 14–15

### 4.1 `simulation_profile` (balanced/vanilla) — the config switch

**Current:** no such setting anywhere. Related existing knobs in
`config/mod.rs` (2,295 ln): `ServerConfigFile` fields include `difficulty` (l.163),
`game_mode`, `simulation_distance` (l.96), `max_mobs`, `tps`, `hardcore`, `pvp`;
writers for TOML (`write_server_toml` l.967) and properties; `config/templates/radserver.toml`
mirrors them. Sim behaviour is hard-wired per-subsystem today (see §4.2).

**Required (Wave 14 Agent 1):** add `simulation_profile: "balanced" | "vanilla"`
(default `balanced` for compat) to `ServerConfigFile`/`ServerConfig`, TOML+properties
roundtrip, validation, and a single `SimulationProfile` struct consumed by tick/sim:

| Behaviour | balanced (current default) | vanilla |
|---|---|---|
| Random ticks | off / fixed schedules (current `CropGrow +20t`) | gamerule `randomTickSpeed` rolls per section |
| Fluids | current fixed delays (`sim/mod.rs:381-401`) | vanilla delays + full interaction table |
| Mob spawning | `try_natural_spawn` fabricated light | stored-light-based spawn rules (§4.4) |
| Pathfinding | current A* (either impl) | vanilla traversal + recalc stagger |
| Light | stored light, UpdateLight (§1) | same (profile must not change protocol/light correctness) |
| Advancements/recipes | subset acceptable | full sets (§4.6, §4.3) |

Acceptance: `config_profile_roundtrip` (TOML+properties+extra file, invalid value rejected);
`survival_e2e_profile_vanilla_random_ticks_wo_light` vs balanced counterpart proving the
switch actually gates the named behaviours (tick-count assertions).

### 4.2 Redstone / fluids / gravity (world/sim/*)

| File (lines) | Live? | State / gap |
|---|---|---|
| `world/sim/redstone.rs` (2,118) | Yes | Wire state/power (`RedstoneWireState` l.29, `from/to_state_id_with` l.45/85), `update_redstone_around_in` (l.1254), lever/button/repeater/comparator/piston/openable/TNT fns (l.929-1602). Gaps: comparator container-signal reading uses helper in `mechanics.rs:27` (fraction-based, no per-container inventory-formula), repeater lock behaviour only via `repeater_info_with` partials, observer/sculk/daylight/tripwire absent (grep: no `observer` in sim — confirm in-code), quasi-connectivity/piston BUD absent, wire dot/cross toggle exists (l.929) but shape rules untested against goldens. |
| `world/sim/mod.rs` (1,875) | Yes | Scheduled ticks (`SimAction` 13 kinds l.550-565), caps 256/tick active, 4096 scanned, 65,536 pending (l.437-440), suspension by `SimulationArea`, persistence `sim_queue.json` (l.902-1090), loaded vanilla `block_ticks` ingestion (`schedule_loaded_tick` l.1050 — note `SimAction::decode_tag` l.604 only knows RadByte’s 13 tags; vanilla `block_ticks` types (`random_tick`, fluid vanilla names…) will mostly decode to `None` and be dropped). |
| `world/sim/fluids_fire_gravity.rs` (195) | **Dead code** (`#[allow(missing_docs, dead_code)]`, `sim/mod.rs:5`) | Pure helpers: flow drop, infinite-water rule, lava×water interaction table (incl. basalt case l.47), `step_fire` (l.71), gravity name list incl. `pointed_dripstone` (l.91), own `FallingBlockEntity::step_tick` (l.117) — **duplicates** live fluid logic in `sim/mod.rs:1553` and live falling blocks (`mod.rs:677 FallingBlockEntity`, tick l.1458). Live fluid gaps vs vanilla: falling lava onto water stone-forming handled only water→lava downward + horizontal both ways (l.1647-1717) but lava→water falling case and blue-ice basalt missing live; no fluid `level` 8+ “falling” decay correctness for horizontal after fall; no snow/ice interaction, no bubble columns/kelp growth hooks. |
| `world/sim/mechanics.rs` (137) | Dead code (`sim/mod.rs:10`) | `PISTON_PUSH_LIMIT=12`, comparator evaluate, container signal, hopper cooldown state, `PrimedTnt` + explosion damage helper. Live piston push limit is enforced inside `redstone.rs update_piston_at_in` separately — pick one owner. |
| `world/sim/furnace.rs` (578) | Yes | `FurnaceKind::{Furnace,BlastFurnace,Smoker}` (l.6 ff), smelt results + fuel ticks via registries, `FurnaceStore` JSON persistence (l.256), area ticking. Gap: smelting table is registry-helper based (`smelt_result_with`) — must be driven by recipe set (§4.3); campfire cooking absent entirely. |
| `world/sim/block_shapes.rs` (394) | Yes (internal) | Shape-sensitive block detection → `UpdateShape` scheduled checks. |

**Required (Wave 14 Agent 2):** adopt-or-delete each dead helper (wire `fluids_fire_gravity::resolve_fluid_interaction`/`step_fire` into live `step_fluid_spread`/`FireExtinguish` path or remove duplicates); fire spread/burnout with flammability + rain + `doFireTick` gamerule; pointed-dripstone gravity + dripstone drip; falling-block hardening (concrete powder + water l.1470 area exists — extend tests); vanilla `block_ticks` decode mapping table (type name → `SimAction`, unknown → quarantine count, never silent drop); redstone gaps above at least observer + comparator container reading, or explicitly defer with tracking tests marked `#[ignore]` with reason.

Acceptance: `survival_e2e_fluid_lava_water_matrix` (4 interaction cases × source/flowing × falling, exact block assertions after fixed tick counts); `fluid_infinite_water_and_decay`; `fire_spread_burnout_rain_gamerule`; `gravity_dripstone_and_concrete_powder_hardening`; `redstone_wire_power_attenuation_and_repeater_delay` (fixed ticks); `block_ticks_vanilla_import_not_dropped` (fixture chunk with each vanilla tick type → pending count per type).

### 4.3 Recipes & workstations (gameplay/inventory/*)

| File (lines) | State |
|---|---|
| `gameplay/inventory/mod.rs` (2,917) | `PlayerInventory`, container clicks (`apply_container_click*` l.1072 ff), furnace clicks (l.418), crafting result l.539-1071: `update_craft3x3_result` hard-coded pattern matching (oak planks only input variants l.574-598, sticks l.600-606, tools per material l.620-689, bow/arrows l.799-815, sled/crafting-table etc. l.821-971) + 2×2 path `update_craft_result` (l.994, planks/sticks only). No tag/ingredient abstraction (`#planks`), no shaped-mirroring beyond explicit alternates, no recipe book/unlock state. |
| `gameplay/inventory/recipes.rs` (104) | Custom datapack loader: `<world>/datapacks/recipes/*.json`, schema `{id, ingredients:[i32;9], result_item_id, result_count}` — **not** vanilla schema; matcher exact 3×3 position-wise (l.84). Cap 4096 recipes / 64 KiB file. This is a RadByte extension format; keep, but do not confuse with vanilla. |
| `gameplay/inventory/vanilla_recipes.rs` (109) | `VanillaRecipeKind` enum (9 kinds l.10-29) + `VanillaRecipeDef {kind, result: Option<Value>}` (l.32-37) — result-only stub, no ingredients/pattern/cookTime/XP parsing, no loader, no matcher. Helpers: `enchanting_slot_costs` (l.41), `anvil_xp_cost` (l.53, ≥40 too-expensive), `brew_potion` (6 transitions l.67-77). |
| `gameplay/crafting.rs` (149) | Generic `CraftingGrid` + `match_shaped/match_shapeless` over `&str` item names — used by tests only, not by inventory click path. |
| `enchanting.rs` (165) | `EnchantmentKind`, `compute_enchant_offers` (bookshelf count), `apply_enchant_offer` — table UI wiring in inventory/mod exists partially; enchantment pool/treasure-level rules thin. |
| `brewing.rs` (382) | `BrewingStandState` tick (400-tick brew l.5), `PotionKind/Form/Modifier`, ingredient application via `brew_potion` subset, `BrewingStandStore` (memory, `ServerState` l.578). |
| `anvil.rs` (312) | `compute_anvil_result/apply_anvil_craft`: rename (max 50 chars l.6), combine/repair with prior-work cost, `MAX_ANVIL_SURVIVAL_COST` gate. |
| `workstations.rs` (231) | Smithing: `NETHERITE_UPGRADES` const list + `match_smithing_upgrade` preserving components (l.6-40 ff). Stonecutter: `STONECUTTER_RECIPES` const subset (stone/cobble/deepslate/bricks family) + `craft_stonecutter`. No smithing-trim (armor trim templates/patterns) despite enum kind existing. |
| `loot_and_clicks.rs` (305) / `loot_functions.rs` (144) | `max_stack_size_for_item`, click modes, loot table roll (pools/entries) + mcfunction loot-function parsing stub. |

**Required (Wave 14 Agent 3):** one vanilla recipe registry loaded from the 26.3
datapack (`versions/26.3` datapack extraction — §6 Q4): shaped (pattern+key with tags),
shapeless, smelting/blasting/smoking/campfire (cook time + XP), stonecutting (full
vanilla list), smithing transform + trim. Replace hard-coded `update_craft3x3_result`
internals with registry matching (keep the 2×2 subgrid semantics + mirrored shaped
matching), keep custom `recipes.rs` as an *additional* datapack layer with documented
precedence. Furnace kinds consume registry (delete parallel smelt tables or generate
them from registry). Smithing-trim templates apply `data_component` trim data.

Acceptance: `survival_e2e_vanilla_recipe_registry_counts` (per-kind loaded counts >0
and golden counts recorded, no invented numbers); per-kind craft tests (one shaped
mirrored, one shapeless with tag ingredient, smelt/blast/smoke/campfire cook+XP,
stonecutter full-list sample, smithing upgrade + trim preserves components);
`recipe_book_unlock_persists` if unlock state added to playerdata (§2.2.5).

### 4.4 Mob spawn-by-light

Current: three overlapping rule-sets — `gameplay/survival.rs:36 can_spawn_mob`
(hostile: light==0; passive: light≥9), `world/ai.rs:185 can_natural_spawn`
(monster: block_light==0, distance 24–128, category caps 70/10/15/5 l.174-181, plus
`MobCapLimits` l.748: hostile 70/passive 15/per-chunk 4, cooldown 400t), and live
`entity.rs:1049 try_natural_spawn` (fabricated light l.1062, 18–28 block ring,
local cap 16 within 48 blocks l.1071-1080, night/difficulty gates, surface scan
y 1..=160 l.1092). Tick caller exists in `net/tick.rs` (spawn attempts).

**Required (Wave 15 Agent 1, depends §1):** single spawn module reading stored
sky/block light (vanilla rule for 26.3 to be pinned: hostile surface spawns require
block-light 0 under the post-1.18+ full-brightness change — verify, §6 Q5; do not
assume `light==0` vs `≤0` variants per category/dimension), biome spawn tables +
weighting (currently 4-way hash pick l.1111-1117), structure/pack spawns out of scope,
monsters-only in Nether/End tables, persistent/trickle caps per chunk + global,
despawn sphere (`ai.rs:208 evaluate_despawn` exists: >128 hard, >32+600t soft).

Acceptance: `survival_e2e_spawn_light_gates` (torch-lit pad vs dark pad vs sky-lit
pad × hostile/passive × day/night, fixed ticks+seed, spawn counts); `spawn_caps_per_chunk_and_global`; `despawn_distances`.

### 4.5 Pathfinding (A*)

Current: `world/ai.rs:98 find_path_3d` (Manhattan, steps +1, drops −1..−3, 2-high
headroom implicit, no water/fence/door rules, allocations `HashMap` per call) and
`gameplay/pathfinding.rs:64 find_mob_path` (step-up headroom check l.132-135, drop
headroom l.141-154, water penalty `f32→i32` cast l.161 — fractional penalties truncate!).
`entity.rs` uses `find_mob_path` (l.1797) with waypoint following (`SmoothMobBody`
in `ai.rs:466`, staggered recalc `should_recalc_path` l.581, 10-tick cycle).
`world/ai.rs` `find_path_3d` appears used only by tests.

**Required (Wave 15 Agent 1):** delete or demote one implementation; vanilla
traversal: walk/step-up-1/drop≤3 (configurable per mob), no-goal-in-wall, water
avoidance/swim nodes for aquatic, fence/closed-door blocking, path-node cap +
partial-path-to-nearest, recalc stagger retained (deterministic cost assert:
 expansions counter). Perf: zero-allocation hot loop reuse (scratch maps) — assert
via counter, not time.

Acceptance: extend `pathfinding.rs` tests (wall detour, ledge, landing-headroom
already l.182/215) + `door_fence_water_costs`, `partial_path_when_goal_unreachable`,
`recalc_stagger_counts` (exists in survival_e2e l.975 — keep, de-flake timing assert).

### 4.6 Combat / projectiles

Current: `gameplay/combat.rs` (128) cooldown multiplier, crit, sweeping, shield-disable
(axe), armor/toughness/EPF, sharpness/smite/bane, unbreaking — pure fns with tests.
`effects_and_projectiles.rs` (203): `ProjectileKind` + `ProjectileState::step_tick`
(gravity/drag), `StatusEffectManager` (add/tick_all, poison/wither dps l.148).
`entity.rs` (3,993): `ProjectileEntity`, spawn/tick, bow-charge in tick (`net/tests/blocks_gameplay.rs:1230` bow→arrow→mob damage live test), damage application, knockback, death/loot drops, breeding (`accepts_breeding_item`, `step_breeding`), taming states in `ai.rs:269`.

**Required (Wave 15 Agent 2):** fill vanilla gaps provable in-repo: fall-damage
(`survival.rs:30` exists, wire-check in tick), shield blocking directionality +
axe-disable cooldown, crit from fall/sprint conditions, projectile hitbox vs
block-shape collision (today point/step based — verify), trident/pearl on-hit
effects, damage-type scaling by difficulty (`net/tick.rs:1030 scaled_damage` exists),
knockback resistance per mob kind, mob attack damage table (`MobKind::max_hp` l.136
exists; attack damage accessor to audit).

Acceptance: `survival_e2e_combat_formulas_table` (cooldown/crit/sweep/armor/EPF
numeric table, deterministic), `projectile_gravity_drag_hit` (fixed velocity, exact
tick of hit), `shield_block_and_axe_disable_ticks`.

### 4.7 Villagers / trade

Assessment (see Top-10 #7): consolidate to **one** model. Recommendation: keep
`gameplay/villager.rs::VillagerMerchant` as runtime store (`ServerState.villagers`),
fold `world/villagers.rs` profession-from-workstation (13 professions l.23-41),
schedule (l.54), level thresholds (l.79) into it; delete duplicate enums/types;
make `RaidState`/golem-spawn helpers either wired or removed.

**Required (Wave 15 Agent 3):** full vanilla trade tables per profession×level
(demand/pricing multipliers, special prices/hero-of-the-village discount, restock
2×/day with workstation + schedule gating, gossip/reputation minimal),
workstation claiming via POI-lite (block-position registry in memory first; `poi/*.mca`
persistence optional per §2.2.7), trade UI OpenScreen + merchant click handling wired
to live inventory (today `execute_trade` never touches player slots), villager entity
linkage in `EntityManager` (MobKind::Villager exists), persistence into
`entities/*.mca` (brain/profession/xp fields).

Acceptance: `villager_trade_full_loop` (claim lectern→librarian offers, trade consumes
player items + grants output + villager XP, level-up unlocks tier, restock gating by
work/schedule ticks), `special_price_discount_hero_effect`, `golem_spawn_rule` (existing
helper test l.231 kept).

### 4.8 Bosses (Ender Dragon / Wither), beacons

Assessment (Top-10 #8): merge `bosses_and_beacons.rs` logic (dragon crystal heal
`tick_crystal_heal`/`on_crystal_destroyed`, respawn XP 12,000/500 l.141-150 tests;
wither `INVULNERABLE_TICKS`, `tick_spawn_charge`, armour state l.70-139; beacon tier
ranges l.139 ff) into the wired `vehicles_bosses.rs::BossState` or vice-versa — one
owner, ticked from `net/tick.rs`.

**Required (Wave 15 Agent 4):** dragon: spawn on End entry at main island, crystal
linkage to `place_obsidian_pillars` positions (§3.2.5), healing beam blocks flight AI
degrees (perching/strafing phases from `EnderDragonPhase`), death → exit portal +
egg + XP, respawn ritual (4 crystals on exit portal); wither: skull-block T-soulsand
spawn detection in block-place path, charge/invulnerable/armour-half phases, skull
projectiles + block destruction, death → nether star; beacons: block-entity tick
(base tiers exist as helper `beacon_range_for_tier`), effect application + beam.
Boss-bar packets broadcast on tick for tracked players.

Acceptance: `boss_wither_spawn_charge_armour_death_loot` (extend `bosses_and_beacons.rs:155` test into tick-level), `boss_dragon_crystal_heal_and_respawn` (extend l.141), `beacon_tier_effects`.

### 4.9 Advancements & bed/sleep

Advancements: `gameplay/advancements.rs` (81) is a `BTreeSet<String>` tracker with
7 `CORE_ADVANCEMENTS` (l.6-14); `ServerState.advancements` exists (`net/mod.rs:576`);
grant sites: grep shows command-driven only. **Gap:** no criteria evaluation
(inventory pickup, block break/place, dimension enter, dragon kill…), no tree
(parent/child, tab), no packet sync (`AwardAdvancements`/`SelectAdvancementTab` —
check RadCore registry, none found in v26_3 grep), no persistence (not in
`SavedPlayerData`).

Bed/sleep: see Top-10 #10. `player_lifecycle.rs` helpers unwired; `use_item_on.rs:424`
sets spawn unconditionally in Overworld; `bed_spawns` memory-only; respawn flow
(`net/tests/blocks_gameplay.rs:1528`) uses it but never sleeps/skips night.

**Required (Wave 15 Agent 5):** advancement criteria hooks at existing event sites
(pickup/break/place/craft/kill/dimension/dragon), full 26.3 advancement JSON tree
loaded from datapack (counts as golden, §6 Q6), grant packets + playerdata persistence
(`recipes` unlock reuse §4.3); bed: gate spawn-setting on night/thunder + no-monsters
radius (helper exists), sleeping state per player, night-skip at percentage
(`should_skip_night` + gamerule), Nether/End explosion outcome, respawn-anchor parity
in Nether, persist `SpawnX/Y/Z`+dimension in playerdata, wake/interrupt on damage/leave.

Acceptance: `survival_e2e_advancement_criteria_grants` (scripted actions grant exact
IDs, revoke-all command path), `survival_e2e_bed_sleep_skips_night` (2 players, 50%
gamerule, fixed ticks → day_time jumps to morning, spawn persisted across restart),
`bed_explodes_in_nether` (damage + block clear assertions, no wall-clock).

---

## 5. Cross-cutting: acceptance, perf guardrails, sequencing

### 5.1 Master table (subsystem × current × gap × wave/agent × acceptance)

| Subsystem | Current state (file:lines) | Gap | Wave/Agent | Acceptance test |
|---|---|---|---|---|
| Stored light + relight | packet-time only, `anvil/mod.rs:919-1366`; helper `sim/lighting_and_growth.rs:9` dead | stored nibbles, incremental BFS, unified attenuation | 13/A1 | L1–L4 (§1.4) |
| UpdateLight packet | **none** in RadCore | new packet type + broadcast wiring | 13/A1 | L1 |
| Random-tick growth | `sim/mod.rs CropGrow` wheat-only; helpers dead | gamerule rolls, crop/grass/ice/sapling rules | 13/A1+14/A1(profile) | L5 |
| Anvil light/heightmap save | exporter omits both, `world/mod.rs:78` | write from stored light; correct `yPos`/`Heightmaps` | 13/A2 | A3 |
| Anvil import fidelity | default-state fallback, `region.rs:44-112` | generic property resolution | 13/A2 | A2 |
| Block entities sync | JSON stores vs chunk compounds split | merge on save/load | 13/A2 | A1 |
| level.dat | struct-only, unknown tags lost, gamerules unread `world/mod.rs:239` | raw-compound preservation | 13/A2 | A4 |
| playerdata | major fields present `net/persistence.rs:83`; spawn/effects/recipes missing | vanilla completeness + canonical path | 13/A2 | A5 |
| entities/*.mca | load/write + manifest `entity.rs:2674-3086` | fixture-prove vanilla interop | 13/A2 | A6, A8 |
| poi/*.mca | absent | preserve; generate only if §4.7 needs | 13/A2 (preserve) | A1 variant |
| Nether portals | logic+1:8 travel `portals.rs`, `net/tick.rs:1726` | search/link/safety fidelity | 13/A3 | P1, P2 |
| End portal/platform | ring heuristic, overwrite platform | registry-state ring check, once-only | 13/A3 | P3 |
| Nether gen | biomes/terrain `vanilla/nether.rs:278`; no structures | fortress/bastion/features | 13/A3 | P4 |
| End gen | main island + stub outer `vanilla/end.rs:104-109` | outer islands, city, gateways, chorus | 13/A3 | P5 |
| simulation_profile | absent (`config/mod.rs`) | balanced/vanilla switch + consumers | 14/A1 | §4.1 |
| Redstone | live core `sim/redstone.rs:1254`; gaps observer/comparator/BUD | fill or explicitly defer | 14/A2 | §4.2 tests |
| Fluids/fire/gravity | live partial `sim/mod.rs:1553`; helpers dead `fluids_fire_gravity.rs` | unify, fire spread, dripstone, basalt live | 14/A2 | §4.2 tests |
| Recipes registry | hard-coded + custom-schema + enum stub (§4.3) | vanilla datapack registry, all 9 kinds | 14/A3 | §4.3 tests |
| Workstations | smithing-upgrade + stonecutter-subset `workstations.rs` | trim, full stonecutter, UI wiring audit | 14/A3 | §4.3 tests |
| Spawn-by-light | fabricated light `entity.rs:1062`; 3 rule sets | stored-light single module | 15/A1 | §4.4 tests |
| Pathfinding | 2× A* (`ai.rs:98`, `pathfinding.rs:64`) | consolidate, vanilla traversal | 15/A1 | §4.5 tests |
| Combat/projectiles | pure fns + live bow test | hitbox/damage-type/shield fidelity | 15/A2 | §4.6 tests |
| Villagers/trade | duplicated models, no UI (§4.7) | consolidate, trade tables, UI, persist | 15/A3 | §4.7 tests |
| Bosses/beacons | duplicated, unticked (§4.8) | merge, tick, dragon/wither loops | 15/A4 | §4.8 tests |
| Advancements | set-only tracker, 7 IDs | criteria, tree, packets, persist | 15/A5 | §4.9 tests |
| Bed/sleep | helpers unwired, stub handler | full sleep/night-skip/explode/persist | 15/A5 | §4.9 tests |

### 5.2 Perf guardrails (normative for Waves 13–15)

- `generate_chunk ≤ 2.5 ms` (release Criterion median,
  `benches/chunk_bench.rs:154 bench_generate_chunk`), including initial stored-light
  computation after §1. Existing reference points: `abi.rs:1090` (≈2 ms target note,
  release-only), ignored baseline `worldgen.rs:1437 performance_baseline_chunkgen`
  (prints per-chunk generate/encode/save/sim ms), parallel benchmark
  `survival_e2e.rs:1633` (256 chunks <1500 ms — wall-clock, convert per below).
- **No global lock in hot paths**: `ServerState.world: RwLock<WorldState>`
  (`net/mod.rs:550`) must not be held across generation, BFS relight, A* searches,
  or recipe loads. Pattern already proven: `GenerationHandles` lock-free generation
  (`world/mod.rs:1695 ff`, test l.2717) and snapshot-then-write in tick
  (`net/tick.rs:1756-1764`). New code must follow it; review checklist item.
- Tick budgets: `MAX_SCHEDULED_PER_TICK=256` / scanned 4096 (`sim/mod.rs:437`)
  retained; new random-tick and relight work must expose deterministic work counters
  (cells visited, nodes expanded) asserted in tests instead of elapsed time.
- **Wall-clock asserts to remove/convert in `survival_e2e.rs`**: lines 969
  (`<50ms×40`), 1011 (`<2ms`), 1491 (`<20ms`), 1627 (`<25ms×200`), 1666-1671
  (256-chunk <1500 ms). Replace with: fixed-tick functional asserts (keep) +
  Criterion benches in `chunk_bench.rs` (new groups: `relight_single_block`,
  `to_packet_clean_stored`, `find_mob_path_*`) run ignored/release-only, mirroring
  `world/mod.rs:2750`/`worldgen.rs:1436` precedent. CI must never assert elapsed time.

### 5.3 Sequencing dependencies

```
13/A1 stored light + UpdateLight ──┬─► 13/A2 anvil light persist/import fidelity (A1–A3)
                                   ├─► 15/A1 spawn-by-light, growth rules
                                   └─► 13/A3 dimension-window light checks (P-gens)
13/A2 block-entity sync ─────────────► 15/A3 villager workstation/BE persistence, 15/A4 beacon BE
14/A1 simulation_profile skeleton ──► 14/A2 sim rules, 15/A1 spawn/path profile branches
14/A3 recipe registry ──────────────► 14/A2 furnace kinds, 15/A3 trade outputs (item validity), 15/A5 recipe-unlock advancements
13/A3 End gen (pillars/city) ───────► 15/A4 dragon crystals/phases
15/A3 villager consolidate ─────────► 15/A5 gossip/hero advancements (optional)
```

Within Wave 13, A1 (light model in `ChunkColumn`) and A2 (exporter) touch the same
types — land A1’s stored-light fields first, then A2 writes them; A3 is independent
except for packet-slicing tests. Wave 14/15 survival items must not assert light- or
recipe-dependent behaviour before their Wave-13/14 prerequisites land; mark such tests
`#[ignore]`-with-reason only where the dependency is scheduled, never as silent skips
(existing silent-skip pattern in `portals.rs:447` is the anti-example — new tests must
fail loudly when fixtures are missing in the dedicated golden-test job).

---

## 6. Open questions

1. **Cross-chunk light into unloaded chunks**: what exact border behaviour do vanilla
   26.3 goldens show when a neighbour is absent (treat as sky-15 above / 0 sides)?
   Needed before freezing the §1.2 BFS border rule.
2. **UpdateLight packet numeric ID + field layout in protocol 777**: must be taken
   from generated goldens/`--reports` (26.3 jar), not guessed from older versions.
   RadCore currently has no such type.
3. **Vanilla heightmap set written to Anvil chunks in 26.3** (MOTION_BLOCKING only,
   or also WORLD_SURFACE/OCEAN_FLOOR?) and `isLightOn` semantics on import of
   RadServer-written chunks.
4. **Datapack extraction source**: is `versions/26.3/server-26.3.jar` the approved
   extract source for recipe/advancement/structure JSONs in CI, and where do extracted
   fixtures live (repo size/secrets constraints)? No `--reports` output exists today.
5. **Spawn light rule for 26.3**: exact block-light threshold for hostile spawns per
   dimension/category (the in-repo `==0` rules predate stored light) — pin by golden
   observation, incl. Nether fortress/monster-room exceptions (likely deferred).
6. **Advancement tree source**: full 26.3 advancement JSON set from datapack, or a
   curated subset? Affects §4.9 scope and playerdata size.
7. **simulation_profile defaults**: does `balanced` remain default for existing worlds
   (migration of `radserver.toml`/`rad.properties` in `config/templates/`), and does
   profile belong in `level.dat` GameRules instead of server config for portability?
8. **Villager consolidation owner**: `gameplay/villager.rs` (store) vs `world/villagers.rs`
   (schedule/workstation) — §4.7 recommends merge into gameplay; confirm no external
   API (RadON guest ABI) depends on either path.
9. **Boss ownership**: same question for `bosses_and_beacons.rs` vs `vehicles_bosses.rs`;
   also whether dragon/wither are in-scope for Wave 15 or explicitly deferred post-15.
10. **POI scope**: is memory-only workstation registry acceptable for Wave 15, with
    `poi/*.mca` preserve-only, or is full POI persistence required for “vanilla profile”?
11. **Perf budget owner**: confirm 2.5 ms/chunk includes initial light (this spec
    assumes yes) and on what hardware/CI runner the ignored baseline tests run.
12. **`block_ticks` vanilla type mapping**: complete list of 26.3 chunk `block_ticks`
    type strings to map onto `SimAction` (§4.2) — needs golden fixture chunk.

---

## 7. External clean-room architecture study (Room 1 → requirements only)

Source: an isolated read-only Analyst studied the **public** architecture, engineering
gates, deployment and benchmark methodology of a reference Rust Minecraft server project
(`hthoene/soulshale`, Apache-2.0) via repo metadata/docs/manifests/workflows only.
**No source code was opened, quoted, or paraphrased**, and no private type/function names
were recorded. The items below are restated as RadByte requirements/invariants (not as
implementation instructions). Our primary target remains MC 26.3 (protocol 777); where the
reference targets 26.4, treat items as forward-looking for Wave 18.

### 7.1 Architecture requirements (for Waves 13–16)

- **R-A1 Layered crates, down-only deps.** Separate crates for foundations/OS access,
  formats/data, world model, gameplay, server wiring, edge transports (Java net,
  multiversion, Bedrock), plugin host/ABI/SDK, and program shells. A published dependency
  table must match manifests (lint-checked in CI). → Wave 16 decomposition target shape.
- **R-A2 One owner per state piece.** A world has exactly one owning thread at a time;
  cross-world effects apply after the owning phase, in world order; tick parallelism is
  fork–join (workers read/copy, owner applies). No global mutable game statics besides
  immutable tables and per-thread scratch.
- **R-A3 Deviations are rules.** Every non-Vanilla behaviour and tuning knob is one
  catalogue rule with a value per profile (`vanilla` tick-exact except security fixes;
  `balanced` default optimised); precedence env > file > profile, documented.
  → `simulation_profile` design (Wave 14/A1) must follow this form.
- **R-A4 Replaceable slots at startup only.** Scheduler, chunk storage, generator, light
  engine, entity tracker, player-data store are trait slots filled once at startup; hot
  paths call the filled implementation directly (no per-call indirection/locks).
- **R-A5 Encode once, fan out.** Chunk/entity updates encoded once, shared to viewers
  (per-client-family translation at the edge); storage I/O batched on disk threads;
  generation+light on a background pool, packets only on net threads. On <2-core budgets
  background work runs only in leftover tick time.
- **R-A6 Bounded untrusted input.** Packet/NBT/stored-file decoding carries explicit
  size/depth/time budgets; malformed input = per-connection/per-chunk error, never panic.
- **R-A7 Single OS seam.** Only the platform layer (+ shells) touches OS APIs; counts as
  the auditable home for Linux cgroup/cpu-quota and cdylib concerns.
- **R-A8 Protocol ≠ gameplay.** Pure codecs (no I/O), a net pipeline (states/auth/
  encryption/compression), and multiversion translation are separate layers; any Bedrock
  frontend reuses net+protocol over virtual connections.
- **R-A9 Own-format storage only if convertible.** Any compact own region format must keep
  Vanilla `level.dat`/player/saved-data shapes, read-back-compare before replacing,
  keep backups, self-describe inside the world folder, and export back to Anvil.
  Existing worlds keep their found format by default. (RadByte decision: Anvil-first;
  own-format is optional Wave-16+ material, not required for 26.3 parity.)
- **R-A10 Test harness as a crate.** Headless world builder + scenario runner + trace/
  golden store + in-memory clients in their own crate; scenarios run identically serial
  and parallel. → Wave 17 bot harness placement.

### 7.2 Engineering-gate requirements (Wave 11/12)

- **R-G1 Pin everything:** exact toolchain file, digest-pinned CI actions/images,
  checksum-pinned tools; only base images auto-update.
- **R-G2 Unsafe budget:** per-crate `unsafe` counts in a checked-in baseline; counts may
  only decrease (lowered in the same change); unlisted crates `forbid(unsafe_code)`;
  unsafe only at OS/ABI/FFI boundaries, each justified. *(Implemented by Wave 11 A2.)*
- **R-G3 Size budget:** generated per-artifact byte-size baseline; CI hard-fails >5%
  growth on the fast profile, release warns only; baseline updates generated by tooling,
  reviewed like code. *(Implemented by Wave 11 A2.)*
- **R-G4 Provenance:** CI header scan (foreign copyright/SPDX/@author/decompiler
  artefacts/obfuscated names/forbidden binaries) + manifest of data artifacts with
  origins; Mojang code/data never committed — extracted per-machine from
  checksum-pinned jars. *(Wave 11 A3 delivered `provenance.toml`; clone-detection
  nightly is future work.)*
- **R-G5 Dependency hygiene:** cargo-deny gate (advisories, permissive licences, no
  wildcards, single registry); generated-file freshness `--check` modes in CI.
- **R-G6 Test discipline:** nextest CI profile with **zero retries** and slow-timeouts;
  sharded jobs; missing/stale goldens fail loudly; micro-bench smoke inside test jobs.
- **R-G7 Clean-code lints:** no unwrap/expect/panic outside tests in core code; every
  `allow` justified; function ≤150 lines, file ≤1,500 lines targets; no fused
  multiply-add where bit-exact float parity matters.
- **R-G8 Supply-chain signing:** release checksums signed; installer verifies checksum
  and signature when tooling present. *(RadByte: Ed25519 `SHA256S.sig`, Wave 10.)*

### 7.3 Deploy requirements (Wave 12)

- **R-D1 Scratch/minimal multi-arch images** (amd64+arm64, built on host arch, no
  emulation): server image = static binary + licences + owned data dir (+ minimal glibc
  files and busybox applets only if needed for panel/plugin sidecars); proxy image even
  stricter. Pinned digests.
- **R-D2 Binary family contract:** baseline static binary default; glibc sidecar only
  when plugins/Java present; CPU-feature step-up build auto-selected when supported
  (bit-identical); health via binary's own subcommand; SIGTERM = save-and-exit grace;
  full env configurability with panel-safe empty handling; panel `STARTUP` compatibility.
- **R-D3 Root installer (Linux/systemd):** checksum+signature-verified download,
  version smoke-test before swap, atomic bin swap, locked nologin system user,
  hardened service+console socket, EULA gate before autostart, remembered choices
  (re-run = update), uninstall keeps worlds unless purge. Small-machine guards
  (memory ceiling, OOM preference for system processes, leave-one-core affinity)
  are opt-in.
- **R-D4 Jar wrapper for jar-only panels:** small Java starter unpacks the
  SHA-256-verified native binary per OS/arch on first run, requires exec-allowed
  folder (loud failure otherwise), adapts terminal-vs-panel console, propagates
  signals/exit codes, documents that panel `-Xmx` does not cap the native process.
- **R-D5 Panel eggs generated** from config schema, freshness-checked; versions list
  drives dropdowns and moving tags (only newest version moves `latest`).
- **R-D6 Live operations:** no-downtime in-place update path on Linux with fallback to
  old binary; scheduled restarts; player-data store must refuse (not overwrite) on
  unreadable data.

### 7.4 Benchmark requirements (Wave 17)

- **R-B1 Behaviour-matched pairs only** (`vanilla` vs Mojang, `balanced` vs Paper);
  never compare across profiles or hardware-baseline eras.
- **R-B2 Fixed caging:** cgroup CPU pinning+quota and memory ceiling (main 4c/8GiB,
  weak 1c/1GiB), no swap; bots on reserved cores via loopback; overloaded runs
  (host load >1.0/CPU) invalidated; fixed seed, view=sim=10, offline, fresh world
  per scenario, reference JVM flags recorded.
- **R-B3 Bot honesty:** headless bots (login/walk/fly/keepalive/receive-counting),
  "bots are not players" caveat in every report; identical bots for all servers.
- **R-B4 Frozen metric definitions:** idle RSS/CPU over 30 s empty-ticking; start =
  cold (new world) and warm (restart) to status-ping readiness; MSPT mean/p50/p95/p99/
  max for ours every-tick vs references via 5 s `/tick query` polling; per-player
  metrics (RSS/player, out-KB/s/player, join time+p95, RTT p95, chunks/s/bot,
  waiting %, CPU-ms/chunk, full-view p95, chunk-wait p50/p95, missed %, holes %,
  rubber-band teleports).
- **R-B5 Scenario floor:** startup/idle, redstone clocks, 500-cow farm, 4,000-animal
  farm, 2,000-monster hunt, 400-villager village, off-screen mobs, 2,000 dropped
  items, 1,024 hoppers, TNT chains, fluids, bulk light toggles, save-flush, 101×101
  pregen (median-of-3 incl. load-from-disk), 1c1g movement, proxy relay 100/500,
  flying delivery (creative/elytra/boat speeds), spread-out 100/250/500, join storm
  (rate+burst), many-close ramp 100→5000 (60 s steps). Typed outcomes `n/a|error|failed`.
- **R-B6 Publication gate:** auto-publish only within band vs last published (25%),
  regression vs median-of-last-3 ≤8% beyond 0.5 ms noise floor, replicate spread ≤20%;
  per-scenario widenings in a checked-in gate file; timestamped JSON archive + history;
  generated reports only, never hand-edited.
- **R-B7 Weak-hardware scenario mandatory** (1c/1GiB, sprint+flight through new
  terrain, teleport count reported).
- **R-B8 Parity before perf claims:** tick-exact golden scenarios vs pinned Mojang jar
  (fast tier per-push, bulk nightly), serial+parallel verify, missing/stale goldens fail.

### 7.5 Survival-parity checklist additions (26.3 → 26.4 forward)

Observable-behaviour parity incl. RNG call order and tick order; internal layout free:
worldgen bit-parity goldens per seed; mob AI/pathfinding/spawn+despawn rule
completeness (incl. persistence rules, activation ranges as profile rules, collision
boxes, tame/anger triggers, vehicle mount/dismount); redstone/fluid/gravity/TNT/light
at bulk scale; menus with click/drag/craft revalidation; raids/boss bars/portals with
cross-dimension travel rules; End generation rules (crystals, pillar, dragon arena);
sleep/night-skip, weather/time sync; exploit defaults by profile (duplication mechanics
off in `balanced`, on in `vanilla`; security caps always on); full Brigadier command
surface + datapack dynamic registries; real-client per-version sessions for multi-version.

### 7.6 Analyst caveats (unverified)

No `.rs` contents were inspected (by design); no binary was downloaded or run; CI outcomes
and live benchmark numbers were not verified (headline vs generated-table discrepancies
were noted by the Analyst and must not be copied as our targets without our own runs);
licence/provenance policy was summarised, not audited. Treat all external numbers as
methodology input only — RadByte targets remain our own measured baselines.

*End of spec. Companion inventory evidence: file/line references throughout are to the
RadByte working tree at time of writing; re-grep before implementing, as Waves 10–12
code (e.g. `world/sim/state_oracle.rs`, `Checkpoint`) is moving underneath this spec.*

---

## 8. Wave 22 external clean-room study (requirements only)

### 8.1 Source & method (metadata/docs only, no source code accessed)

Source: the public repository `hthoene/soulshale` (Apache-2.0, default branch `main`,
latest changelog entry `0.1.0-beta.34`, targets Minecraft 26.4), studied read-only on
2026-12-16 through the GitHub CLI/API (`gh repo view`, `gh api`). Evidence read:
repository metadata; the recursive git tree (path names only); `README.md`;
`CHANGELOG.md`; `benchmarks/README.md`; `benchmarks/1c1g/README-1c1g.md`;
`docs/architecture/README.md`, `docs/architecture/server-and-config.md`,
`docs/architecture/region-threading.md`, `docs/architecture/world-access.md`;
`docs/worlds.md`; `docs/development.md`; the manifests/build files `Cargo.toml`,
`Dockerfile`, `rust-toolchain.toml`, `.cargo/config.toml`; and
`crates/soulshale-worldgen/tests/goldens/STRUCTURES.md`.

**No `.rs` file was opened, downloaded, quoted, translated or paraphrased.** No private
function/struct/type name of the reference is recorded in this section; only
directory/file names, documentation statements, manifest keys and public feature lists.
No reference binary was downloaded or run, and no CI outcome or benchmark was reproduced
by us. The reference targets 26.4 while we target 26.3 (protocol 777); 26.4-only items are
forward-looking (Wave 18), as in §7.

### 8.2 Worldgen/structure/loot gaps → requirements

Reference-side evidence is limited to public path names and docs: `soulshale-worldgen`
has `behaviour`, `biome`, `carver`, `density`, `feature/kinds/{end,terrain,tree,vegetation}`,
`generator`, `material`, `noise`, `slot`, `structure/kinds/{jigsaw,ocean_monument,woodland_mansion}`,
`template`; its golden names include `aquifer`, `base`, `biome`, `carver`, `chunk`,
`density`, `feature`, `light`, `material`, `noise`, `structure_decoration`,
`structure_large`, `structure_references`, `structure_starts`, `structure_terrain`. The
structure-goldens document records 48 structure piece types, at least one start for every
structure of the 26.4 data pack, and lists stubbed structure types separately. RadByte-side
evidence: §1–4 plus the file names under
`RadVersions/v26_3/src/world_core/worldgen/vanilla/` (`aquifer`, `biome`, `biome_ids`,
`carver`, `datapack`, `density`, `density_json`, `end`, `features`, `loot_functions`, `mod`,
`nether`, `noise`, `oracle`, `random`, `structures`, `surface`).

Every golden named below is recorded from our pinned 26.3 server jar with our own
extractor (§6 Q4); no external golden is imported.

| Area | Current RadByte state | Required behaviour (ours) | Acceptance criterion |
|---|---|---|---|
| W1 Structure starts/references | Export is template pass-through only; no `StructureStarts`/`References` written or preserved (§2.1 “POI / structure starts”); `poi/*.mca` absent | A chunk saved by us keeps every structure start and reference (and POI when generated) so a Vanilla server reads the same starts; imports preserve them | `structure_starts_references_anvil_roundtrip`: fixture chunk with starts from ≥3 structure sets → save → vanilla-shaped NBT field compare → reload equal; nothing lost over repeated save/load cycles |
| W2 Structure-set coverage | 14 `StructureKind`s plus procedural mineshaft/stronghold/buried treasure (§3.1); Nether none and End city/gateway absent (§3.2) | Every structure type in our pinned 26.3 data pack has a real generator or a checked-in deferred entry with reason; structure sets select and order starts like Vanilla; no silent skip | `worldgen_structure_coverage`: table-driven over data-pack structure ids; each finds a start in a bounded fixed-seed search or matches a deferred entry; per-type counts > 0 |
| W3 Jigsaw assembly semantics | Template rotation/mirror exists (§3.1); pools/processors/junctions not evidenced in §0–7 | Jigsaw pools with element types, processors, projection, junctions, rotation/mirror and piece bounding boxes match Vanilla for all jigsaw structures | `structure_golden_<id>` per family: start chunk, bounding box, ordered piece list (type, box, rotation/mirror, junctions) equal to our 26.3 golden |
| W4 Terrain adaptation | Not covered by §0–7 (verify in code before implementing) | Structures using thin/box/encapsulate/bury adaptation shape terrain exactly, deterministically | `structure_terrain_adaptation_golden` per adaptation kind: post-terrain section block hashes equal golden |
| W5 Structure decoration | Live block entities sit outside chunks (§2.1); no structure-decoration golden | Containers carry loot-table id + seed, spawners their data, template entities spawn once; decoration is deterministic | `structure_decoration_golden`: sorted block-entity list and entity list per structure equal golden; a seeded chest rolls identical items on open |
| W6 Biome decoration families | Overworld datapack decoration; tree palette for 9 wood types, ores, geode (§3.1); End features absent (§3.2) | Every feature type the 26.3 data pack places in our target biomes (tree, vegetation, terrain, end families) is implemented or quarantined; placement modifiers (count, rarity, square, height range, biome filter) match; cross-chunk writes update light (§1) | `feature_golden_<family>` over a 3×3 chunk area: decoration counts and section hashes equal golden; `feature_cross_chunk_write_relights` |
| W7 Carvers | `vanilla/carver.rs` present; no carver parity fixture in §0–7 | Every carver type and configuration used by 26.3 generates bit-exactly, including cross-chunk masking | `carver_golden`: fixed seed/window; block-level hash of carved chunk equal golden; carver work counted |
| W8 Loot tables (data driven) | Roll of pools/entries plus mcfunction stub (§4.3: `loot_and_clicks.rs`, `loot_functions.rs`) | Full datapack schema: pools/rolls/bonus rolls; entries (item, tag, empty, alternatives, sequence, group); conditions/predicates; functions (set_count, set_components, enchant_randomly, copy_*, explosion_decay, …); number providers; block/entity/chest/gift/fishing sources; `/loot` command | `loot_table_golden_matrix`: N Vanilla tables × fixed seeds → item ids/counts/components equal expected; every condition and function kind exercised by ≥1 fixture; `/loot give/spawn/insert/replace` tests |
| W9 Loot ↔ world generation | Generated structure chests not synchronised into chunk block entities (§2.1 block-entity merge gap) | A generated container stores table id + seed and is merged into chunk block entities on save, so opening it later yields the intended roll | `generated_chest_loot_seed_roundtrip`: generate → save → reload → open with a fixed player → items equal the direct roll |

### 8.3 Survival/AI/blocks gaps → requirements

Reference-side evidence is limited to public module-family names in `soulshale-game`
(`block/{container,dispenser,hopper,piston,place,redstone,technical,trial_spawner,update}`,
`mob/{brain,goals,nav,path,spawn,tame,projectile,combat,attack,boss/{dragon,warden,wither},fam/…}`,
`survival`, `enchant`, `effect`, `advancements`, `raid`, `poi`, `vehicle`, `riding`,
`minecart`, `menu/container`, `map`, `scoreboard`), the plugin-ABI snapshot names
(`advancements`, `ai`, `bossbars`, `loot`, `raids`, `recipes`, `structures`, `trim`,
`worldgen`, …) and the public parity-scenario names (`redstone_*`, `repeater_chain`,
`torch_burnout`, `update_order`, `trade_*`, `progress_*`, `player_bed_*`, `projectile_*`,
`vehicle_*`, `soak_*`). The reference documents these scenarios as tick-by-tick
comparisons against Vanilla and states that mob AI, path finding and entity behaviour must
match tick for tick. Mapped onto our §4 gaps:

| Gap (§4) | Current RadByte state | Required behaviour (ours) | Acceptance criterion |
|---|---|---|---|
| S1 Profile switch (§4.1) | No `simulation_profile` anywhere | One rule catalogue with a value per profile; every non-Vanilla shortcut is a named rule; precedence env > file > profile; hot reload swaps between ticks | `config_profile_roundtrip` plus `survival_e2e_profile_vanilla_random_ticks_wo_light` vs balanced, proving each named behaviour is actually gated |
| S2 Redstone/fluids/gravity (§4.2) | Live redstone core; dead helper modules; partial fluids/fire | Vanilla tick-exact redstone including observer, comparator container signal, piston update order and quasi-connectivity; one owner for fluids/fire/gravity; Vanilla `block_ticks` names mapped, never silently dropped | Fixed-tick scenario traces vs our 26.3 goldens (`repeater_chain`, `torch_burnout`, `update_order`, fluid lava/water matrix) plus the §4.2 named tests |
| S3 Recipes/workstations (§4.3) | Three disjoint recipe systems; trim missing; UI wiring partial | One Vanilla recipe registry (all 9 kinds, tags, mirrored shaped matching), full stonecutter list, smithing transform + trim, data-driven brewing, recipe unlocks | `survival_e2e_vanilla_recipe_registry_counts` with recorded golden counts; per-kind craft tests; trim preserves components |
| S4 Spawn-by-light (§4.4) | Fabricated light in the live path; three overlapping rule sets | One spawn rule set reading stored sky/block light, biome tables and weights, per-chunk and global caps, despawn sphere; pack spawns | `survival_e2e_spawn_light_gates` (torch/dark/sky-lit pads × category × day/night), `spawn_caps_per_chunk_and_global`, `despawn_distances` |
| S5 Pathfinding (§4.5) | Two A* implementations with different rules | One pathfinder with Vanilla traversal (step-up, drops, headroom, fences/doors, water), partial path when unreachable, staggered recalculation, zero-allocation reuse | Door/fence/water cost tests, `partial_path_when_goal_unreachable`, expansion counters asserted instead of time |
| S6 Combat/projectiles (§4.6) | Pure formula helpers plus live bow test | Vanilla damage-type scaling, shield direction/axe disable, crit conditions, projectile collision against block shapes and entities, per-mob knockback resistance | `survival_e2e_combat_formulas_table`, `projectile_gravity_drag_hit` (exact hit tick), `shield_block_and_axe_disable_ticks` |
| S7 Villagers/trade (§4.7) | Two merchant models, no trade UI, memory-only workstation state | One merchant model: full per-profession/level offers, demand/special prices and reputation discount, restock gating by workstation and schedule, live trade UI, persistence | `villager_trade_full_loop`, `special_price_discount_hero_effect`, `trade_offers_prices_refresh_after_reputation` |
| S8 Bosses/beacons (§4.8) | Two parallel boss models, neither ticked from gameplay | One ticked boss model: dragon phases/crystal healing/death+respawn, wither charge/armour/skull projectiles, beacon effects and beam, boss-bar broadcast | `boss_dragon_crystal_heal_and_respawn`, `boss_wither_spawn_charge_armour_death_loot`, `beacon_tier_effects` |
| S9 Advancements/bed (§4.9) | Advancement tracker is a set of 7 ids; sleep helpers unwired | Criteria evaluated from the 26.3 advancement tree at existing event sites, packets synced, progress persisted; sleep state, night skip at the gamerule percentage, Nether/End explosion, spawn persisted | `survival_e2e_advancement_criteria_grants`, `survival_e2e_bed_sleep_skips_night` (2 players, fixed ticks), `bed_explodes_in_nether` |

### 8.4 Memory/footprint & startup requirements (methodology-level)

Methodology observations (concept level, from public docs only; no design is copied and no
external number is a target):

- **Deployment shape:** the default server is one static (musl) binary on an empty container
  base; a glibc sidecar and Java runtime exist only for plugins; multi-arch images are
  cross-built on the build host without emulation.
- **Ownership shape:** one owner per piece of state; replaceable systems are filled once at
  startup; no global mutable game state (process-wide statics only immutable tables,
  caches and per-thread scratch).
- **Lazy lifecycle:** world generators are built when a world needs them and released when
  idle; chunks nobody is near stay packed; cached chunk packets are kept compressed;
  structure templates and advancement data load on demand; memory is given back while the
  server is empty.
- **Bounded buffering:** caps on pending saves, packets and connections; view-distance
  step-down under memory pressure; huge pages off for small budgets; allocator arena
  strategy sized from the memory budget.
- **Allocation shape:** a per-tick arena and buffer reuse; no tracing GC, so the risks are
  leaks, fragmentation and unbounded caches rather than pauses.
- **Parallel shape:** a world is owned by one thread; parallel work is fork–join with
  propose/commit (workers read, the owner applies); per-player pure work runs ahead only
  where the result is provably identical; the tile mode is an explicit rule that is off in
  the vanilla profile; no lock is shared with lowered-priority workers.
- **Storage shape:** file I/O on dedicated threads, compression on worker threads,
  autosave spread over a tick budget, bounded pending writes, a crash-safe region index and
  read-back verification on conversion.
- **Startup shape:** data loads in parallel, generators are built in the background, and
  readiness is defined as answering a status ping; the benchmark measures cold (new world)
  and warm (restart) start to that point, idle RSS/CPU over 30 s of empty ticking, and a
  1-core/1-GiB lane.
- **Measurement shape:** cgroup-pinned fixed hardware, host-load invalidation, identical
  bots for all servers, “bots are not players”, generated results from machine-readable
  JSON, and regression thresholds (relative band plus noise floor) instead of one-off
  claims.

Requirements (ours; R-M ids are normative for Waves 13–17 and the benchmark gate):

- **R-M1 Idle footprint.** An empty, ticking server with zero players stays within its idle
  budget: RSS over a 30 s window on the standard 4c/8GiB lane (median of 3) and on the
  1c/1GiB lane. Acceptance: initial ceilings 128 MiB (standard) / 192 MiB (weak); afterwards
  no >10 % regression against the median of the last 3 recorded runs. The ceilings are ours
  to review, never copied from another project's headline.
- **R-M2 Start to ready.** Time from process start to the first successful status ping,
  cold (new world) and warm (existing world), median of 5. Acceptance: initial ceilings
  warm ≤ 2 s and cold ≤ 5 s on the standard lane, ≤ 10 s on the weak lane; a >10 %
  regression gate applies afterwards. The measurement is scripted and reproducible, never
  hand-observed.
- **R-M3 Lazy build and release.** No world generator, structure template, advancement
  data, chunk packet or player data stays resident when nothing needs it, and every lazily
  built subsystem has an explicit release point. Acceptance: `memory_lazy_release`: start,
  load and unload a world, wait for autosave, then RSS is within 16 MiB of the post-start
  baseline; instrumented counters show zero resident advancement/template entries after the
  release point.
- **R-M4 Bounded buffering.** Every cross-thread or disk queue (inbound/outbound packets,
  pending saves, chunk jobs, plugin tasks) has a documented cap and a slow-consumer test.
  Acceptance: `memory_bounded_queues`: with a stalled disk and a non-reading client, RSS
  stays under the cap and the server keeps ticking; no queue grows without a bound.
- **R-M5 Encode once, fan out.** A chunk or entity update is encoded once per (version,
  client family) and shared by all viewers; caches hold the compressed form with a byte cap
  and LRU. Acceptance: counter test - N viewers of the same chunk version produce exactly
  1 encode; cache size never exceeds its cap during a 100-player flight.
- **R-M6 Hot-path budget.** No heap allocation or lock per block, entity or chunk section
  inside the tick; scratch buffers are reused. Acceptance: allocation counters over a fixed
  scenario (1 000 mobs, 10 000 block changes) show zero net allocations beyond bounded
  per-tick scratch; a lock-order test covers every new lock.
- **R-M7 Idle CPU and wake.** An empty ticking server uses ≤ 2 % of one core over the 30 s
  idle window, and no thread spins after waking from sleep. Acceptance: `bench_idle_cpu`
  plus a 60 s post-join window on the weak lane with CPU < 5 % of one core while no player
  moves.
- **R-M8 Weak hardware.** On 1 CPU/1 GiB, one player sprinting and flying through new
  terrain with movement checks on is never teleported and stays within the cgroup.
  Acceptance: `weak_hardware_sprint_fly`: 0 server teleports, peak RSS < 90 % of the limit,
  MSPT p99 < 50 ms; a view-distance step-down may happen but must be logged and restored
  after several calm minutes.
- **R-M9 Save and shutdown.** Saves are spread by a tick budget, pending writes are
  capped, shutdown saves everything. Acceptance: `save_flush_budget`: 10k dirty chunks
  flush within a documented budget (initial 5 s on the standard lane) without exceeding the
  pending-write cap; SIGTERM exits after a verified save; every region file reads back with
  a clean checksum.
- **R-M10 Pregeneration is flat.** Pregenerating 10 201 chunks must not grow RSS with the
  area. Acceptance: RSS delta from start ≤ 64 MiB during pregen and back within 16 MiB
  after the chunks unload; throughput is recorded but not gated initially.
- **R-M11 Long-run stability.** No monotonic growth under churn. Acceptance: a 2 h soak
  (chunk load/unload cycles, entity spawn/despawn, periodic saves) shows a post-warm-up RSS
  slope ≤ 2 MiB/h and a final RSS ≤ start + 32 MiB; repeated with 10 players joining and
  leaving.
- **R-M12 Resolve once.** Registries, tags, block-state property handles and similar tables
  are resolved at load, not per lookup. Acceptance: a lookup micro-benchmark shows no
  allocation on the hot path, and the loaded data's memory appears in the startup memory
  report.
- **R-M13 Startup phase accounting.** Every startup phase (config, data load, world open,
  spawn preparation, listener) is timed and reported in machine-readable form; the status
  ping is the single readiness point. Acceptance: `startup_phases_trace` parses the report,
  asserts phase order, and asserts that no phase waits on a lower-priority worker when the
  work could run inline (the “busy machine” stall class).
- **R-M14 Optimisation is a rule.** Every memory/perf shortcut that changes observable
  behaviour is a rule with a vanilla value; benchmarks run on `balanced`, parity on
  `vanilla`. Acceptance: the vanilla run of the benchmark suite changes no parity golden.

### 8.5 Open questions / unverified

- **Headline vs generated numbers:** the README states 47 MiB idle and 0.5 s start; the
  latest generated benchmark tables show 57.6–58.9 MiB idle and 0.48–0.63 s start (5.7 s
  on the 1c/1GiB lane). 47 MiB appears only as an older history value. None of these were
  reproduced by us, and they are not our targets.
- **Methodology only:** with no source opened we cannot verify how any result is produced,
  nor whether the documentation matches the code.
- **mmap storage:** not described in the public docs. The documented mechanisms are I/O
  threads, batching, zstd-compressed own-format records with checksums and two index copies.
  Treat mmap as unconfirmed.
- **Structure coverage:** the structure-goldens document says goldens include every
  structure of the 26.4 data pack but also lists stub structure types separately; runtime
  generation of every type is not proven, and 26.4 differs from our 26.3 pack.
- **Loot-table completeness** is inferred from crate directory names and changelog
  statements; the exact predicate/function set was not verified.
- **Benchmark environment** (Ryzen 5 5560U, LXC, Linux) differs from our machines; our
  gates must run on our own pinned lane.
- **Which state the 47 MiB headline reflects** (paused/sleeping server vs empty ticking) is
  not stated next to the number; the benchmark window measures empty ticking.
- **The 0.5 s start** is a start of a fresh/small world without plugins; large worlds, data
  packs or the plugin/Java layer may differ.
- **Public issue and release titles** beyond the changelog were not surveyed; no claim here
  rests on them.
