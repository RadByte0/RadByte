# Clean-Room Worldgen Spec — Minecraft 26.3 Parity (Structures, Features, Generator Order)

**Wave:** 20 (Analyst Room 1, read-only) · **Status:** spec only — no RadByte code changed by this document.
**Companion:** `docs/plans/CLEAN_ROOM_26_3_SPEC.md` §3 (portal/Nether/End gaps), §5.2 (perf guardrails).

## 0. Provenance, method, and evidence base

### 0.1 RadByte evidence (our repo, read-only)

The brief named `RadVersions/rad-world/src/worldgen/**`; that path does not exist in this
working tree. The actual generator lives at
`RadVersions/v26_3/src/world_core/worldgen/` (`mod.rs`, 1,429 ln) and
`RadVersions/v26_3/src/world_core/worldgen/vanilla/`:

| File (ln) | Role in this spec |
|---|---|
| `mod.rs` (1,754) | `VanillaOverworldGenerator::generate_chunk` (l.941), aquifer build/fallback, optional statistical carvers, optional datapack ores, decoration + structure calls, heuristic `ore_state_for` (l.1582) |
| `structures.rs` (2,355) | `StructureKind` (14 variants, l.101-116), `PLACEment`/`PROCEDURAL_SETS`, `region_structure_chunk` (l.257), `stronghold_chunks` (l.446), `place_structures_in_chunk_with_templates` (l.1305) |
| `nether.rs` (841) | `VanillaNetherGenerator::generate_chunk` (l.292), `biome_at` (l.271), datapack path (l.462), biome surface decoration, fortress placeholder (l.365-379) |
| `end.rs` (649) | `VanillaEndGenerator::generate_chunk` (l.299), `biome_at` (l.279), `place_obsidian_pillars` (l.479), `place_chorus` (l.532), documented outer-island stub (l.175-182) |
| `features.rs` (4,641) | `FeaturePalette`, `TreeKind`/`tree_candidates_for_biome` (l.375), `BiomeDecoration` profiles (l.451 ff), `decorate_chunk_named` (l.1986), `place_monster_rooms` (l.1873), datapack ore resolution (`VanillaFeatureSet::resolve` l.2627, `place_ore_features` l.3008) |
| `carver.rs` (1,648) | `parse_configured_carver` (l.498), `CarvingMask` (l.612), `CarverRng::starts` (l.907), `statistical_worm_mask` (l.1140) |
| `biome.rs` (2,191), `biome_ids.rs` (244), `density.rs` (776), `density_json.rs` (923), `noise.rs` (298), `aquifer.rs` (817), `surface.rs` (1,622), `random.rs` (420), `datapack.rs` (1,207), `oracle.rs` (451) | Climate/biome lookup, density/noise evaluation, aquifer substance, surface rules, seeded RNG forks, datapack loading, vanilla-chunk oracle comparison |

Tests/benches inspected by name/grep only where noted: `RadVersions/v26_3/tests/survival_e2e.rs`
(worldgen tests at l.1014, 1084, 1270, 1314, 1345, 1384, 1455; see §6) and
`RadVersions/v26_3/benches/chunk_bench.rs` (`bench_generate_chunk` l.154,
`seeded_vanilla_overworld` l.171).

### 0.2 Public reference evidence (hthoene/soulshale — names/docs only)

Studied **only** via `gh` repo view, the recursive git-tree listing (5,075 paths), the
top-level `README.md`, the workspace/worldgen `Cargo.toml` manifests (package-purpose
descriptions and dependency key names), public release tag names, and one public
documentation file (`crates/soulshale-worldgen/tests/goldens/STRUCTURES.md`, a Markdown
golden-format description). **No `.rs` file was opened, downloaded, quoted, or paraphrased,
and no internal type/function names from that repo are recorded here.** Where this spec says
"publicly known to exist", it means only that a directory/file *name* of that kind appears in
the public tree, or that the public doc lists that structure id at least once in its
26.4 golden set.

Reference caveats that bound every claim below:

- The reference `main` branch targets **Minecraft 26.4** (`0.1.0-beta.33+mc26.4` is the
  newest public release tag; earlier public releases include `+mc26.3` tags). Its golden
  doc describes a 26.4 data pack. Structure *presence* therefore transfers to 26.3 only as
  "publicly known to exist in the reference", not as proof of identical 26.3 placement,
  loot, or template content. RadByte's parity target remains 26.3.
- Tree names confirm a dedicated worldgen crate
  (`crates/soulshale-worldgen/`, described in its manifest as vanilla world generation
  covering noise, density functions, biomes, surface rules, carvers, features and
  structures) with subtrees named `structure/`, `feature/`, `carver/`, `biome/`,
  `density/`, `noise/`, `template/`, `generator/`, plus golden test-data files named
  `aquifer.json`, `base.json`, `biome.json`, `carver.json`, `chunk.json`, `density.json`,
  `feature.json`, `light.json`, `material.json`, `noise.json`, `structure_starts.json`,
  `structure_references.json`, `structure_terrain.json`, `structure_decoration.json`,
  `structure_large.json`. These are *file names only*; their contents were not inspected
  (except the Markdown doc above).
- The public doc's golden worlds cover overworld seed 0 and a second overworld seed,
  nether seed 42, and end seed 1. It lists 88 starts / 6,212 pieces across 44 of 48 piece
  types, with every 26.4 structure id appearing at least once. That is a coverage claim
  about the reference's test data, **not** a RadByte target copied verbatim; §6 turns the
  *method* (fixed-seed golden worlds, per-step snapshots) into RadByte requirements.

### 0.3 Headline RadByte gaps (ranked, worldgen only)

1. **No jigsaw structure engine.** RadByte's 14 `StructureKind`s cover single-template and
   small procedural structures. Vanilla 26.3 jigsaw structures — villages as full jigsaw
   assemblies, bastions, mansions, trial chambers, ancient cities, end cities — have no
   pool/element machinery in `structures.rs` (file comment l.122-124 admits "jigsaw kinds
   beyond these need a pool engine"). Publicly known to exist in the reference tree by
   name: `structure/kinds/jigsaw/` subtree, `structure/kinds/end_city.rs`,
   `structure/template_piece.rs`, `template/` subtree.
2. **Nether structures are a placeholder.** Heuristic `nether.rs` stamps an 8×8
   nether-brick slab at one region-derived chunk (l.365-379) — no fortress corridors,
   no bastion, no nether ruined portal, no fossil. Datapack path has no structure pass
   at all. Publicly known by name in the reference tree:
   `structure/kinds/nether_fortress.rs`, `structure/kinds/nether_fossil.rs`,
   `structure/kinds/ruined_portal.rs`.
3. **End structures absent.** No End City, no end ship, no gateway ring in `end.rs`;
   datapack `end_outer_islands` is a documented stub (l.179-182) so only the main island
   generates on that path. Publicly known by name: `structure/kinds/end_city.rs`;
   the public doc lists end-city starts (including ships) in its large-structure goldens.
4. **Missing Overworld structure kinds entirely:** woodland mansion, trail ruins, trial
   chambers, ancient city, mineshaft-mesa variant, beached-shipwreck variant as a kind,
   cold/warm ocean-ruin split as kinds. Public doc lists all of these ids in 26.4.
5. **Carvers are opt-in and approximate.** Configured carvers are parsed, but the live
   pass is `statistical_worm_mask`, gated off by default
   (`with_statistical_carvers`, `mod.rs:500,731,1269`) and documented as "statistically
   distributed, not vanilla-exact" (l.1323-1329).
6. **Phase order diverges from vanilla** (§3): structures are stamped *after* decoration
   with no structure-start/reference phase, no terrain adaptation ("beardifier"), and
   only ±1-chunk (±2 for monuments) neighbour rebuild — large structures (mansion,
   trial chambers, end city, bastion) cannot be represented correctly by this scheme.
7. **Underwater decoration is thin:** `features.rs` grep shows a `kelp` palette field but
   no coral/seagrass/sea-pickle/vine placement symbols; warm-ocean coral features —
   publicly known by name in the reference tree under `feature/kinds/tree/coral.rs` and
   `feature/kinds/vegetation/` — have no RadByte counterpart found.

---

## 1. Mandatory structures per dimension (26.3 parity)

Categories: **required-for-parity** = a survival player must be able to find it in a
fresh 26.3 world with correct biome binding and seed determinism; loot/entity fidelity
can trail block-level presence by one wave. **nice-to-have** = parity-visible but
deferrable behind an explicit tracking test; absence must be loud (counted in the
§6 sweep), never silent.

Universal requirements for every entry: placement derived only from
`(world_seed, structure_set_salt, region/chunk coords)` (§4); origin biome sampled
chunk-independently (RadByte already does this for its template kinds,
`structures.rs:1383-1386` — keep as the invariant for all new kinds); cross-chunk
clipping must be generation-order independent (§4.3).

Public-reference column: "known by name" = a file/dir name in the public tree or an id
in the public doc's golden list. No implementation detail is asserted.

### 1.1 Overworld

| Structure | Cat. | Biome / dimension binding (vanilla 26.3) | RadByte today | Publicly known in reference | Minimal acceptance (blocks / entities / loot) |
|---|---|---|---|---|---|
| Village — plains | required | `#has_structure/village_*` temperate biomes (plains/forest/etc. via plains variant) | Partial: `Village` kind, plains folder via `village_folder` fallback list (`structures.rs:287-299`); single/whole template stamp, no jigsaw town layout, no villager spawns wired to gen | Doc: plains village in goldens; tree: `mob/fam/village/` subtree (gameplay, not gen) | Houses + paths + well blocks present at seeded origin; ≥1 workstation block; villager/cat spawn table entries exist in proto-chunk entity list (§6 probe) |
| Village — desert / savanna / snowy / taiga | required | desert; savanna; snowy_plains/snowy_taiga; taiga family | Partial: folder map exists (`structures.rs:282-302`) incl. snowy←snowy_taiga, taiga←old-growth taigas | Doc: all 5 variants present (desert ×2, plains, savanna, snowy, taiga) | Same probe per variant; wrong-variant template in a biome (e.g. desert houses in taiga) must fail the sweep |
| Pillager outpost | required | Overworld land biomes excluding ocean/river/beach/deep-dark etc. (RadByte approximation `structures.rs:310-319`) | Exists: template set, spacing 32/8, ~0.2 frequency roll (l.1392-1404) | Doc: 1 in goldens | Tower blocks + cage; pillager spawns; chest loot table id recorded in block-entity probe |
| Ruined portal (Overworld variants: standard/desert/jungle/mountain/ocean/swamp) | required | All Overworld biomes; variant chosen by origin biome | Partial: single `RuinedPortal` kind, spacing 40/15 (l.133-138), one template keyword — variant selection not modelled as separate kinds | Doc: standard ×2, desert, jungle, mountain, ocean ×3, swamp (+ nether ×1) | Obsidian frame fragment + crying obsidian + ruined chest; variant matches origin biome in sweep |
| Abandoned mineshaft | required | Any Overworld biome, underground (spacing 1, frequency roll) | Partial: per-chunk Bernoulli ≈0.004 + procedural `build_mineshaft` (l.1340-1355); comment admits approximation | Doc: mineshaft ×16; tree: `structure/kinds/mineshaft.rs` | Rails/torch/planks/shaft wood present; chest + chest-minecart entity probe |
| Mineshaft (mesa/badlands variant) | nice-to-have | Badlands family | Missing as variant | Doc: mineshaft_mesa ×5 | Badlands origin ⇒ mesa palette (terracotta-tinted supports) in probe |
| Dungeon / monster room (feature, not structure-set) | required | Underground, most non-ocean biomes; step-3 decoration in vanilla order | Exists: `place_monster_rooms` inside decoration (`features.rs:1873`), spawner + chests + wall hole; unit tests l.3791 ff | Tree: `feature/kinds/terrain/monster_room.rs` | Cobble/mossy-cobble box, central `spawner` block entity with SpawnData, 1-2 chest block entities; biome rejection test exists (l.3825) — extend to sweep |
| Desert pyramid (temple) | required | desert only | Exists: procedural set 32/8 (`structures.rs:182-186,1473`) | Doc: 1; tree: `structure/kinds/desert_pyramid.rs` | Sandstone pyramid, TNT trap room, 4 chests (loot ids in probe) |
| Jungle temple | required | jungle / sparse_jungle / bamboo_jungle | Exists: procedural (`structures.rs:188,1476`) | Doc: 1; tree: `structure/kinds/jungle_temple.rs` | Mossy cobble, lever/dispenser trap, chests |
| Stronghold | required | Overworld, 128 ring starts around origin (seed-derived ring) | Partial: `stronghold_chunks(seed)` ring (l.446) but only a procedural *portal room* is built at ring chunks (l.1356-1369) — no corridor library, no library/end-portal-room fidelity beyond the room | Doc: stronghold ×6; tree: `structure/kinds/stronghold.rs` | At ≥1 ring chunk: stone-brick corridors present; portal room with 12 frame blocks + silverfish spawner probe. Full library = nice-to-have inside required kind |
| Shipwreck / beached shipwreck | required / nice | Oceans, beach, river, stony shore; beached on beaches | Partial: one `Shipwreck` kind (`structures.rs:320-322`), no beached split | Doc: shipwreck ×2, beached ×1; tree: `structure/kinds/shipwreck.rs` | Hull planks partially buried/item-submerged; chest(s) + map-loot table in probe |
| Ocean ruin — cold / warm | required | Cold/frozen oceans (cold) vs warm/lukewarm oceans (warm) | Partial: single `OceanRuin` kind gated `bare.contains("ocean")` (l.323) | Doc: cold ×1, warm ×1; tree: `structure/kinds/ocean_ruin.rs` | Stone-brick ruins + chest; cold/warm material split probed per origin biome |
| Ocean monument | required | Deep oceans (`#is_deep_ocean`) | Exists procedurally, spacing 32/5, ±2-chunk rebuild (`structures.rs:1451-1491`); interior room layout simplified | Doc: monument ×1, 3 large starts; tree: `structure/kinds/ocean_monument/` subtree | Prismarine/brick shell at origin; elder-guardian spawn entries; gold-block + sponge-room probe exists in unit tests (l.2259) — promote to sweep |
| Buried treasure | required | beach / stony_shore, spacing-1 frequency set, offset [9,0,9] per chunk | Exists: chest 2 under sand patch (l.1315-1339) | Doc: buried treasure ×2; tree: `structure/kinds/buried_treasure.rs` | Chest block entity at seeded offset in probed beach chunks; frequency counted in sweep (not every chunk) |
| Igloo | required | Snowy biomes (list at `structures.rs:324-333`) | Exists: 3-template stack when templates resolve (l.1412-1441); basement variant depends on template | Doc: igloo ×1; tree: `structure/kinds/igloo.rs` | Snow-brick dome; basement probe: ladder shaft + zombie-villager/cleric spawner entries when basement variant rolled |
| Swamp hut (witch hut) | nice-to-have | swamp / mangrove_swamp | Exists procedurally (l.194-198,1486) | Doc: swamp hut ×1; tree: `structure/kinds/swamp_hut.rs` | Hut blocks + witch spawn entry; cauldron probe |
| Abandoned campsite | nice-to-have | Forest-family biomes (list l.346 ff) | Partial: template kind, spacing 37/8 | Doc: 18 variants listed (forest ×2 named) | Campfire/tent blocks; chest probe |
| Woodland mansion | nice-to-have | Dark forest / forest-adjacent (rare, large) | **Missing** — no kind | Doc: mansion ×1 (531-580 pieces, 29-30 chunks); tree: `structure/kinds/woodland_mansion/` | Deferred: sweep must *count* mansion absence as known-gap, not pass silently |
| Trail ruins | nice-to-have | Temperate biomes, buried | **Missing** | Doc: trail ruins ×1 | Deferred as above; terrain-adaptation ("bury") noted in §3 |
| Trial chambers | nice-to-have | Underground, multi-biome | **Missing** | Doc: trial chambers ×3 | Deferred; spawner-vault blocks are its probe when implemented |
| Ancient city | nice-to-have | deep_dark only, deep underground | **Missing** | Doc: ancient city ×2 | Deferred; sculk/wool-sensor blocks + warden spawn probe when implemented |

### 1.2 Nether

| Structure | Cat. | Binding | RadByte today | Publicly known | Minimal acceptance |
|---|---|---|---|---|---|
| Nether fortress | required | Nether wastes biomes; random-spread set | **Placeholder only:** 8×8 nether-brick slab at region chunk, spacing 27/4 (`nether.rs:365-379`); datapack path: nothing | Doc: fortress ×2; tree: `structure/kinds/nether_fortress.rs` | Nether-brick corridor/bridge blocks over ≥2 chunks; blaze/wither-skeleton spawner probes; chest loot ids |
| Bastion remnant (units / hoglin stable / treasure / bridge) | required | Nether biomes by set; 4 start-pool variants | **Missing** | Doc: bastion ×1 in starts, 4 variants in large goldens; jigsaw subtree by name | Blackstone shell + bastion chest + hoglin/piglin-brute spawn probes per variant |
| Ruined portal (Nether variant) | required | Nether (own set) | **Missing** (Overworld kind only) | Doc: ruined portal nether ×1 | Frame fragment in netherrack; chest probe |
| Nether fossil | nice-to-have | Soul sand valley, buried | **Missing** | Doc: nether fossil ×2; tree: `structure/kinds/nether_fossil.rs` | Bone blocks (6 orientations across seeds) in soul-sand probe strip |

Note the §3.2.4 gap carried over from `CLEAN_ROOM_26_3_SPEC.md`: nether terrain height
window (`0..128` heuristic fill vs `0..256` dimension window) must be settled before
fortress Y placement is probed.

### 1.3 The End

| Structure | Cat. | Binding | RadByte today | Publicly known | Minimal acceptance |
|---|---|---|---|---|---|
| End city (+ end ship variant) | required | Outer islands (`dist` beyond main island), end_highlands/midlands | **Missing** — no kind, no placement in `end.rs` (grep: only pillars/chorus/portal frame) | Doc: end city ×1 in starts, 4 large starts (2 with ship); tree: `structure/kinds/end_city.rs` | Purpur/end-stone-brick tower blocks on outer island; shulker spawn entries; ship variant: elytra item-frame probe |
| End gateway (return portal ring) | required | Ring of gateways ~outer-island radius around origin island | **Missing** — `end.rs` places only the obsidian entry platform area via pillars/frame helpers; no gateway block | Doc: gateway mechanics implied by end-city goldens; not separately verifiable from names alone | `end_gateway` block present in ring probe at fixed seed; teleport target block-range asserted |
| Exit portal / dragon arena | required (not a gen structure) | Main island centre | Partial: `place_obsidian_pillars` + `place_end_portal_frame` in `end.rs:339-341,468-470`; dragon-fight linkage is Wave-15 boss scope (§4.8 of companion spec) | — | Crystal positions must match pillar tops (two pink-crystal pillars) — probe counts crystals per pillar at seed |
| Chorus trees (feature) | required | Outer islands end_highlands/midlands | Partial: `place_chorus` scatter of short stalks (`end.rs:532`) — not tree-shaped plants | Tree: `feature/kinds/end/chorus.rs` | Chorus plant/flower blocks in branching columns in outer-island probe |

---

## 2. Biome features & decorations — required set vs RadByte state

Status per feature: **exists** (live on the default/heuristic path or datapack path as
noted), **partial** (palette/config parsed or heuristic approximation, off by default,
or shape-only), **missing** (no placement code found by grep in the cited file).

### 2.1 Vegetation & trees (Overworld, `features.rs`)

| Feature | Vanilla 26.3 expectation | RadByte state |
|---|---|---|
| Oak/birch/spruce/pine/jungle/acacia/dark-oak/mangrove/cherry/pale-oak trees per biome | Per-biome `trees_*` placed features; counts vary 0.05/chunk (plains) to ~16 attempts (dark forest) | **exists/partial:** `tree_candidates_for_biome` (l.375) maps biome→`TreeKind` list (plains→oak-only, forest→mixed, birch forest, dark forest, taiga families, jungle incl. mega); `BiomeDecoration` profiles carry per-biome trees/grass/flowers expectations (l.537-567). Shape fidelity (trunk/foliage decorators) is heuristic, not datapack-placed-feature exact |
| Huge mushrooms (red/brown) | Dark forest / mushroom fields | **exists:** included in dark-forest profile comment (l.552); `TreeKind` list — verify mushroom-field biome coverage in sweep |
| Short grass / tall grass / ferns | `patch_grass_*` per biome, biome-specific densities | **exists (calibrated):** profile grass/tall fields (l.453-458); comment l.543-547 notes forest grass calibrated to measured counts (≈2.9/chunk) rather than raw patch count — sweep must use ranges, not exact counts, until datapack path is default |
| Flowers (per-biome species) | Biome flower patches; flower forest dense | **partial:** single `flower` palette slot = poppy fallback (`features.rs:70,188`); per-species biome flowers not modelled |
| Leaf litter | Forest floor under oak/birch (`place_on_ground` decorator) | **partial:** palette slot with short-grass fallback (l.62-65,187); real state wired only via `leaf_litter_state` override (`mod.rs:1283`) |
| Cactus, sugar cane, dead bush, vines, dripstone plants, glowing lichen | Desert/beach/jungle/lush-caves features | **partial:** dripstone/lichen *blocks* exist in palettes (`features.rs` header l.1 "cave-biome decoration"); cactus/sugar-cane placement not verified by grep in this pass — treat as **unverified**, probe in §6 |
| Kelp, seagrass, sea pickles | Ocean/river floors; kelp beds in oceans | **partial/missing:** `kelp` palette field exists (l.102,226) but no kelp/seagrass placement symbol found by grep; sea pickles absent → **missing** for pickles |
| Coral (tube/brain/bubble/fire/horn), coral fans/blocks | Warm/lukewarm oceans only | **missing:** no coral symbols in `features.rs`; publicly known by name in reference tree (`feature/kinds/tree/coral.rs`) |
| Ice spikes / icebergs / frozen-ocean features | Icy biomes | **partial:** surface-rule snow/ice in `surface.rs` + heuristic snow above y>115 (`mod.rs:1482`); iceberg/spike shaped features unverified |
| Pumpkin/melon patches, reeds, lily pads, bamboo | Scatter features per biome | **unverified** in this pass — §6 sampling must enumerate, not assume |

### 2.2 Ores by Y and host rock (general vanilla 26.3 knowledge)

Vanilla ore *features* (data-driven `ore_*` configured features) use triangular/trapezoid
vertical distributions and per-feature size/count, in stone or deepslate host depending on
Y (deepslate transition from y=0 down, fully deepslate below y≈-8 with noise). Representative
26.3 ranges (shape-correct, not an exhaustive table — the datapack is the source of truth
when `RADBYTE_VANILLA_DATAPACK_DIR` path is used):

| Ore | Stone range (peak) | Deepslate range | Notes |
|---|---|---|---|
| Coal | −64…320 (triangle/exponential near surface) | deep variant <0 | Everywhere stone |
| Iron | −64…256 (two distributions) | deep variant <0 | — |
| Copper | −16…112 | deep variant | Veins with exposed air/raw-copper blob |
| Gold | −64…32 | deep variant | Badlands bonus distribution near surface |
| Redstone | −64…−32 (peak ≈−56) | deep variant | Deep only |
| Lapis | −64…32 (peak ≈−16) | deep variant | Rare |
| Diamond | −64…16 (peak ≈−64) | deep variant | Deep only |
| Emerald | −256…320 in mountains only (single ore in stone) | mountains | Biome-gated (stony peaks family) |

RadByte state: **partial, two paths.** (a) Heuristic path (`ore_state_for`, `mod.rs:1582-1599`):
single noise threshold `ore_v > 0.90` (l.1573) bucketed by hard Y bands —
diamond/emerald −64…−16, redstone −15…15, lapis 16…32, gold 33…48, iron 49…72,
copper 73…96, coal above — with deepslate variants when the base cell is deepslate
(transition approximated at `mod.rs:1546-1552`). Counts/shapes are *not* vanilla
distributions. (b) Datapack path: `VanillaFeatureSet::resolve` + `place_ore_features`
(`features.rs:2627,3008`) replace the heuristic only when
`with_data_driven_features(true)` was set and features resolved (`mod.rs:965`);
default `data_driven_features=false` (l.727). Companion-spec §4.3 recipe-registry work
is the model: datapack-driven must become the default-once-proven path, heuristic kept
only as documented fallback with a loud counter in tests.

Nether ores: heuristic `nether.rs` places ancient debris band y 8…22 and quartz/gold by
noise parity (l.332-344) plus `place_nether_veins` — shape-approximate; datapack path has
no ore pass. End: none (correct — vanilla End has no ore features).

### 2.3 Carver rules

Vanilla: cave carvers (`cave`, `cave_extra_underground`, `nether_cave`) and canyon
carver, started per chunk from `carver` biome lists with probability/3D-noise worm
paths, applied *after* surface,_carving solid stone/dirt/gravel (not fluids/bedrock
floor rules), able to breach the surface.

RadByte: **partial/opt-in.** `carver.rs` parses configured cave/canyon carvers from the
datapack (`parse_configured_carver` l.498, providers l.127-454) and implements
`statistical_worm_mask` (l.1140) + `CarverRng::starts` (l.907); `mod.rs` applies it only
when `statistical_carvers && !configured_carvers.is_empty()` (l.1269), only for
`cave`/`cave_extra_underground`/`canyon` (l.1343-1346), carving non-fluid/non-bedrock
cells (l.1359-1365). Default generator construction leaves it **off** (l.481,731) with the
cave *density* functions (`is_cave` cheese/spaghetti/noodle heuristic, `mod.rs:1451`)
providing cave air on the heuristic path instead. Parity work: make the configured-carver
pass default-once-proven with the same golden method as §6; until then the sweep must
report carver mode per chunk.

### 2.4 Nether/End decoration

| Feature | RadByte state |
|---|---|
| Nether surface biome paint (nylium/soul sand/basalt+blackstone/gravel) | **exists (heuristic):** `decorate_biome_surfaces` `nether.rs:390` |
| Glowstone clusters, lava-lake baseline, quartz/gold veins, ancient debris | **exists (heuristic):** `ensure_lava_baseline`, `place_nether_ore_veins`, `place_glowstone_clusters` calls l.360-363 |
| Crimson/warped fungi trees, nether sprouts/roots, weeping/hanging roots | **missing** (no symbols found) — forests currently read as paint-only |
| Basalt columns/deltas shaped features | **partial:** 1×1 column subset in surface paint (l.430-442) |
| End chorus trees | **partial:** stalk scatter `place_chorus` (see §1.3) |
| End spikes (obsidian pillars) | **exists:** `place_obsidian_pillars` (heights approximate, companion §3.2.5) |

---

## 3. Generator phase order

### 3.1 Required order (vanilla, conceptual; corroborated by the public doc's step list)

1. **Structure starts** — decide starts per chunk from seed+structure sets (chunk-independent).
2. **Structure references** — chunks within 8 of a start register a reference, so every
   chunk that a large structure touches knows it must decorate.
3. **Biomes** — 4×4×4 biome cells from climate router.
4. **Base terrain** — density fill **with structure terrain adaptation**: structures that
   bury/encapsulate/beard modify density near their bounding boxes before fill
   (stronghold/trial-chambers "bury", ancient city "beard box", fossil/trail-ruins adaptations).
5. **Surface** — material rules over the filled columns (needs structure-adapted heights).
6. **Aquifers/fluids** — integrated with fill/surface in vanilla's noise chunk; conceptually
   resolved before carvers see fluids.
7. **Carvers** — cave/canyon worms cut stone (and breach surface), respecting carver biome lists.
8. **Biome decoration** — placed features in vanilla step order (ores step 6 of that order
   family), *interleaved* with structure decoration: structure template pieces are placed
   in the decoration phase by the same region mechanism, with neighbour-read radius.
9. **Entities + heightmaps + light seeding** — proto-chunk entities from structure spawns
   and feature spawns; heightmaps primed. (Stored-light computation is Wave-13 scope in
   the companion spec §1; generation-time initial light must stay inside the §5 budget.)

### 3.2 RadByte current order (Overworld `VanillaOverworldGenerator::generate_chunk`, `mod.rs:941-1321`)

Bird's-eye (single fused pass, no proto-chunk stages):

1. Biome cells 4×4×4 up front (l.973-987) — *before* terrain (vanilla: after starts/refs, before terrain — position roughly compatible).
2. Column density scratch for all 256 columns (l.995-1036).
3. Per-column block fill with **aquifer substance inline** (l.1088-1092) or heuristic fluid
   fallback, **surface rule or heuristic surface+ores inline** (l.1114-1123, 1216-1253).
4. Optional statistical carvers (l.1269-1271) — off by default (§2.3).
5. Optional datapack ores (l.1272-1281) — off by default (§2.2).
6. `decorate_chunk_named` — trees/flora/cave decoration + monster rooms (l.1286-1295).
7. `place_structures_in_chunk_with_templates` **last** (l.1309-1318): starts recomputed
   per chunk from ±1 neighbouring regions (±2 for monuments), templates clipped into the
   column (`structures.rs:1370-1496`).

Divergences to close for parity, in dependency order:

- **No starts/refs phase, no persisted `StructureStarts`:** RadByte recomputes candidate
  starts from neighbouring regions each chunk. This is determinism-sound for small
  structures but cannot express (a) terrain adaptation (structures sit *on* final terrain
  instead of shaping it), (b) structures larger than the ±1/±2 rebuild window
  (mansion 29-30 chunks, trial chambers, bastions, end cities — public doc's large-structure
  list), or (c) reference-ordered overlapping starts. Wave-20 work must introduce an
  explicit starts+references computation (in-memory, chunk-independent) even if it is
  recomputed rather than persisted — persisted `StructureStarts` NBT is companion §2
  Anvil scope, not a prerequisite.
- **Structures after decoration:** a structure stamped last can overwrite feature blocks
  (trees inside houses) and cannot be carved through correctly (carvers ran before).
  Vanilla interleaves at decoration step order; RadByte must at minimum stamp structures
  *before* flora decoration or mask feature placement inside structure bounding boxes.
- **Aquifer/surface inline is acceptable** as an implementation fusion *provided* the
  observable order (fluids before carvers, surface before carvers) holds — it currently
  does on the datapack path; on the heuristic path `is_cave` air is decided during fill
  (l.1098), i.e. caves exist before surface rules run, which is a documented approximation.
- **Nether** (`nether.rs:292-382`): fill → lava baseline → ore veins → biome surfaces →
  glowstone → fortress placeholder slab. No carver stage (vanilla nether has `nether_cave`
  carvers + worm tubes in density), no structure decoration stage.
- **End** (`end.rs:299-344`): fill → pillars → portal frame → chorus. No city/gateway
  decoration stage; outer-island density is heuristic on the default path and stubbed on
  the datapack path (l.175-182).

---

## 4. Determinism criteria

### 4.1 Same seed ⇒ identical chunks (hash equality)

- For any `(seed, dimension, cx, cz)`, `generate_chunk` output must be byte-identical
  across processes, thread counts, and generation orders. Canonical hash for tests:
  hash of the packed section palette indices + biome cells (per §6 helper), *not* of
  packet encoding (packet cache/light are downstream).
- Existing RadByte tests assert single-block equality only
  (`survival_e2e.rs:1329,1474` compare one block at (8,64,8)/(4,64,4)). Wave-20 tests
  must upgrade to full-chunk hashes (§6.1) — single-block asserts cannot catch
  feature/structure regressions.

### 4.2 Placement from seed + coordinates only (no global RNG)

- Every placement/feature/carver decision must be a pure function of
  `(world_seed, salt/step-index, chunk-or-region coords)` via positional forks —
  the pattern already used by `region_seed` (`structures.rs:249-254`),
  `set_decoration_seed`/`set_feature_seed` (`features.rs:359-369`), and
  `fork_positional` cell RNGs. **Forbidden:** process-global/thread-local RNG state,
  `HashMap` iteration order affecting output, wall-clock, or generation-order-dependent
  scratch contents.
- Known risk points to audit in Wave 20 (not findings of nondeterminism, but must be
  covered by the order-independence test §4.3):
  - `stronghold_chunks` single-entry `Mutex` cache (`structures.rs:440-447`) — keyed by
    seed; test must interleave two seeds and re-check both rings.
  - Per-thread density caches reset per chunk (`mod.rs:944`) and recycled column-density
    scratch (l.995,1267) — stale-buffer bugs would be order-dependent.
  - Template selection "ordered by template key" (`structures.rs:495`) — BTreeMap order
    is deterministic; any move to HashMap must preserve a sorted-order rule.

### 4.3 Cross-chunk-boundary structures

- A structure whose bounding box spans chunks must produce **identical blocks in the
  overlap regardless of which chunk is generated first**, and regardless of whether
  intermediate chunks were generated at all (chunk dropped and regenerated ⇒ same hash).
- RadByte's rebuild-and-clip scheme (±1 chunk window, ±2 for monuments,
  `structures.rs:1378,1461`) satisfies this for its current small kinds — unit tests
  exist for monument reach (l.2259,2298). Wave-20 large structures (mansion, trial
  chambers, bastion, end city) exceed any fixed ±1/±2 window: the starts+references
  phase (§3.2) must compute, per chunk, the full reference list (vanilla radius: starts
  within 8 chunks) so the window is data-driven, not a constant.
- Acceptance probe (§6.2): for each structure kind, pick a seeded origin near a chunk
  corner (and near a region border); generate the 3×3 (large: 5×5) neighbourhood in
  forward, reverse, and checkerboard order; assert per-chunk hash equality across orders
  and assert the union of blocks equals the single-structure stamp.

### 4.4 What "seed-identical" does not require yet

Bit-parity with Mojang 26.3 output (same blocks for same seed as vanilla) is the
long-term goal (companion §7.5) but is **not** a Wave-20 gate: the 26.3-vs-26.4 reference
divergence (§0.2) and the unproven legacy noise derivation noted in `end.rs:177-179`
mean Wave-20 gates on *self*-determinism + presence/biome correctness (§6). Golden
comparisons against a locally generated 26.3 `--reports`/datapack fixture remain the
companion spec's §6 open questions.

---

## 5. Performance budget (hard invariant)

- **Invariant:** `generate_chunk/seeded_vanilla_overworld` ≤ **2.5 ms** median per chunk
  (Criterion, `RadVersions/v26_3/benches/chunk_bench.rs:154-174`; companion §5.2).
  Recorded RadByte baseline is ≈2.23 ms (`docs/PERFORMANCE_BASELINE.md`, seeded path
  improved from ~98.6 ms). That leaves <0.3 ms headroom on the recorded baseline —
  structure/feature work must therefore be *budgeted*, not merely measured after the fact.
- **Hot-path rules for all Wave-20 placement code:**
  1. Candidate-start computation per chunk must be O(regions touched) with small constants:
     current ±1-region scan (9 region lookups × placement sets) is acceptable; the
     per-chunk scan of all 128 stronghold ring chunks (`structures.rs:1360-1369`) must be
     replaced by a chunk→ring-start index or an 3×3-region derivation before new kinds add
     scans. Assert with a deterministic counter (candidates examined per chunk ≤ cap),
     not elapsed time (companion §5.2: no wall-clock asserts in CI).
  2. Template resolution/decoding stays startup-only (datapack load,
     `structures.rs:resolve_structure_templates`); generation may only *stamp* resolved
     templates. No file I/O, NBT parsing, or pool-graph walks per chunk beyond bounded
     element placement.
  3. Jigsaw expansion (when Agent 1/2 add it) must be bounded per start (piece-count cap
     with a counter assert in tests; vanilla-scale mansions are ~500-600 pieces — the cap
     must accommodate them without unbounded assembly on the chunk hot path: assemble
     once per start, stamp clipped per chunk from the assembled piece list).
  4. Feature placement counts stay bounded by biome profiles (§2.1); no per-block
     HashMap lookups in the column loop (precedent: surface-rule pre-resolution,
     `mod.rs:655-664`).
  5. No global lock held during generation (existing `GenerationHandles` pattern,
     companion §5.2); the stronghold cache mutex must never be held across stamping.
- **Regression gate:** after each Wave-20 agent lands, the ignored/release Criterion
  bench `generate_chunk/seeded_vanilla_overworld` median must remain ≤2.5 ms on the
  recorded baseline hardware class, and a new deterministic counter test
  (`structure_candidates_examined_per_chunk_bounded`) must pass in normal CI.
  Nether/End benches: add `seeded_vanilla_nether`/`seeded_vanilla_end` groups to the same
  bench file under the same 2.5 ms invariant (currently only Overworld is benched).

---

## 6. Testing methodology for the generator (RadByte requirements)

All new tests are additions to `RadVersions/v26_3/tests/survival_e2e.rs` (public-fn
surface only, following the existing `VanillaOverworldGenerator::generate_chunk` tests
at l.1014 ff) or unit tests in the owning `vanilla/*.rs` module (precedent:
`features.rs` monster-room tests l.3791, `structures.rs` monument-reach tests l.2259).
Deterministic tick/count asserts only — no elapsed-time asserts (companion §5.2).

### 6.1 Seed-sweep chunk hashing

- Helper: `chunk_hash(chunk) -> u64` over palette indices + biome cells (all sections,
  all Y). Sweep requirements:
  - *Self-determinism:* for seeds {0, 1, 42, 424242, −731…} × chunks {(0,0), (3,−2),
    (−17, 29)}: two fresh generator instances ⇒ equal hashes; different seed ⇒ different
    hash (full-column scan, upgrading `survival_e2e.rs:1329-1341`).
  - *Order independence:* generate a 5×5 neighbourhood forward vs reverse vs shuffled
    (fixed shuffle) ⇒ per-chunk hashes equal. Include a dropped-and-regenerated chunk.
  - *Cross-seed cache poisoning:* interleave stronghold-ring lookups for seeds A/B/A
    and assert ring equality per seed (audit point §4.2).
  - Record hashes for a small pinned set (seed 42, 3×3 chunks/dimension) as a checked-in
    fixture table in the test; any intentional worldgen change updates the table *with*
    the change (loud diff, like companion §7 goldens discipline). No silent blessing.

### 6.2 Structure presence probes

- *Start sweep:* for each structure kind in §1, scan a bounded spiral of regions at a
  fixed seed (pattern: existing seed-scan test `survival_e2e.rs:1401-1451` for forested
  seeds) until the kind's origin chunk is found; assert (a) found within the vanilla
  spacing bound for its set, (b) origin biome in the kind's allowed set (§1 tables),
  (c) wrong-biome origins exist in the sweep but produce **no** start (negative probe —
  e.g. desert pyramid only in desert, monument only in deep ocean).
- *Block/entity/loot probe:* at the found origin, generate the 3×3 neighbourhood and
  assert the §1 minimal-acceptance counts (signature blocks ≥1, spawner/chest block
  entities present where listed, spawn-entry types where the proto-chunk entity list is
  exposed). Loot *contents* are datapack tables and out of scope for generation tests —
  assert loot-table *reference* presence, not rolls.
- *Boundary probe:* §4.3 order-independence on the same origin (choose origins with
  `origin mod 16 ∈ {0,15}` in x or z when the sweep finds one; otherwise synthesise by
  scanning seeds).
- *Absence accounting:* for nice-to-have kinds not yet implemented (mansion, trail
  ruins, trial chambers, ancient city, mesa mineshaft, nether fossil, bastions until
  Agent 2 lands), the sweep test must enumerate them in a `KNOWN_MISSING` table with the
  §1 gap reason — the test passes *only* while the table matches reality (a kind
  appearing without table update fails the test, forcing probe promotion).

### 6.3 Biome-feature sampling

- For each biome in `biome.rs`'s table, at a fixed seed, sample generated chunks whose
  centre biome equals it and assert feature *ranges* (not exact counts):
  trees/chunk within [profile_min, profile_max] scaled from `BiomeDecoration` (§2.1),
  grass/flower presence >0 in grassy biomes and ==0 in barren ones (ocean, deep dark
  surface, mushroom fields exceptions enumerated), kelp/seagrass >0 in ocean samples
  (fails today ⇒ promotes §2.1 gap to a failing-then-fixed test when Agent 3 lands),
  coral ==0 outside warm/lukewarm oceans and >0 in at least one warm-ocean sample seed.
- Ore sampling: over a fixed underground volume (e.g. 9×9 chunks, y −64…64), assert
  per-ore Y-band presence per §2.2 table (diamond only below y16 on heuristic path —
  record current bands as the fixture; datapack path asserted against datapack bands
  when enabled) and deepslate-variant fraction increasing with depth (monotonicity, not
  exact ratio).
- Carver sampling: in cave-biome samples, connected air pockets below surface exist with
  carver mode on and (documented divergence) density-cave air with mode off; assert the
  *mode* used is the one the test configured (`with_statistical_carvers`).

### 6.4 Performance methodology (no wall-clock in CI)

- Criterion groups (§5) run ignored/release-only, mirroring existing precedent
  (`chunk_bench.rs:154`). Normal-CI gates are deterministic counters: candidates
  examined/chunk, template stamp block writes/chunk on structure chunks, feature
  attempts/chunk vs profile caps.

---

## 7. Wave breakdown for implementers

Sequencing constraint (from §3.2): the starts+references phase is shared infrastructure.
Agent 1 lands it for Overworld kinds; Agent 2 reuses it for Nether/End; Agent 3's feature
work must not depend on structure internals beyond the bounding-box mask interface.
Agents must not edit each other's files (`structures.rs` / `nether.rs`+`end.rs` /
`features.rs`+`carver.rs`+`biome.rs`); shared `mod.rs` wiring is coordinator-merged.

### Agent 1 — Overworld structures (`vanilla/structures.rs`, touching `vanilla/mod.rs` call site only)

Scope:
1. Introduce explicit start/reference computation (chunk-independent, §4.2) replacing
   the ±1-region recomputation as the *decision* layer; keep clipped stamping.
   Reference radius from the start's bounding box (no fixed ±1/±2 windows for new kinds).
2. Stamp structures **before** flora decoration, or expose structure bounding boxes to
   `decorate_chunk_named` so features mask out structure interiors (§3.2).
3. Complete variant splits: ocean ruin cold/warm, beached shipwreck, mesa mineshaft
   palette; ruined-portal biome variants.
4. Replace the 128-scan stronghold loop with a bounded index (§5 rule 1); keep
   `stronghold_chunks` public behaviour (ring contents unchanged — existing test in
   `vanilla/mod.rs` asserts 128).
5. Jigsaw *scaffold* only if needed for villages-as-assemblies is **out of scope** unless
   the coordinator approves: Agent 1's deliverable is correct starts/variants/probes for
   the existing 14 kinds + splits (1)–(4). Mansion/trial/ancient-city/trail-ruins stay
   in `KNOWN_MISSING` (§6.2) with probes written against signature blocks, ready to flip.

Acceptance: §6.1 hashing (incl. order independence) green; §6.2 probes green for all
14 kinds + splits (origin biome, signature blocks, spawner/chest probes where §1 lists
them); boundary probe (§4.3) green for village, monument, stronghold; candidate-counter
test (§5) green; `generate_chunk/seeded_vanilla_overworld` median ≤2.5 ms (release bench).

### Agent 2 — Nether & End structures (`vanilla/nether.rs`, `vanilla/end.rs`)

Scope:
1. Nether: replace the 8×8 placeholder slab with fortress generation (corridor/bridge
   pieces, spawner + chest probes) and bastion remnant skeleton (blackstone shell +
   4-variant discrimination by start-pool variant probe); nether ruined portal.
   Datapack path must run the same structure pass as the heuristic path (today: neither
   does — parity between paths is part of the deliverable).
2. Nether fossil (nice-to-have, after fortress/bastion): bone-block probe in soul-sand
   valley samples.
3. End: end city + ship placement on outer islands (requires the outer-island density
   fix — replace the documented stub `end_outer_islands` derivation on the datapack path
   and the `dist>=1000` heuristic band on the default path, `end.rs:325-335`), gateway
   ring block placement, chorus tree shape upgrade (coordinate with Agent 3's feature
   kinds if a shared tree builder emerges — shapes stay in `end.rs`).
4. Settle the Nether height-window question (§1.2 note) as part of fortress Y placement:
   probed fortress blocks must land inside the dimension window the packet layer slices.

Acceptance: §6.2 probes green for fortress (≥2-chunk span, spawner probe), bastion
(4 variants discriminated), nether ruined portal, end city (outer-island origin,
shulker probe), end ship (elytra frame probe), gateway (ring coordinates at fixed seed);
§6.1 hash/order tests green for both dimensions (new pinned fixtures); new
`seeded_vanilla_nether`/`seeded_vanilla_end` Criterion groups ≤2.5 ms median.

### Agent 3 — Features, carvers, biomes (`vanilla/features.rs`, `vanilla/carver.rs`, `vanilla/biome.rs`)

Scope:
1. Underwater: kelp/seagrass placement on ocean/river floors; coral features
   (fans/blocks) gated to warm/lukewarm oceans. Verify-or-implement the §2.1
   "unverified" rows (cactus, sugar cane, vines, lily pads, bamboo, patches) and record
   each as exists/partial/missing in the §6.3 sampling table.
2. Per-species flowers replacing the single poppy fallback; leaf-litter state wiring
   without the manual override.
3. Carvers: make the configured-carver pass default-once-proven — flip the
   `with_statistical_carvers` gate only when §6.3 carver sampling + §6.1 hashes are
   pinned for both modes; keep the documented statistical approximation explicit in the
   test fixture names until start-position parity is proven.
4. Ores: datapack `place_ore_features` becomes the measured default path when a datapack
   is loaded (heuristic stays as no-datapack fallback); §2.2 band fixture updated per path.
5. Nether fungi/roots decoration; End chorus shape support if Agent 2's placement needs
   a shared builder.

Acceptance: §6.3 biome-feature sampling green per biome (ranges, coral gating,
kelp/seagrass presence); ore-band fixtures green for both paths; carver sampling green
in the chosen default mode; §6.1 hashes re-pinned *in the same change* as any intended
distribution change; no §5 counter regressions (feature attempts/chunk within profile caps).

---

## 8. Analyst caveats — what could NOT be verified

- **No reference source was read** (by design): reference structure *correctness*,
  placement algorithms, RNG call order, template processing, and loot/entity fidelity
  are all unverified. "Publicly known to exist" is a statement about file names and one
  public Markdown doc's id list only.
- **26.4 vs 26.3 divergence:** the reference `main` and its golden doc target 26.4;
  earlier `+mc26.3` release tags exist but their trees were not separately inventoried.
  Any 26.3↔26.4 worldgen difference (new structures, changed sets) is invisible to this
  spec; §1 bindings are from general vanilla knowledge + RadByte's own code, and must be
  re-checked against a 26.3 datapack extraction before implementation freezes numbers.
- **Golden contents** (`structure_starts.json` etc.) were not inspected — only their
  file names and the Markdown format doc. Seed-level expected outputs for RadByte tests
  (§6) must be generated from RadByte itself (self-consistency) or from a local 26.3
  vanilla fixture world, never copied from the reference repo.
- **RadByte unverified rows:** several §2.1 features (cactus, sugar cane, vines, lily
  pads, bamboo, patches, iceberg/spike shapes) were classified by grep absence/presence
  in `features.rs` only; absence of a symbol is strong but not conclusive evidence of
  absence of behaviour (datapack-driven paths may cover some). Agent 3 must re-grep
  with placement-call sites before ruling.
- **Perf numbers:** the ≈2.23 ms baseline is taken from RadByte's own
  `docs/PERFORMANCE_BASELINE.md` as recorded; it was not re-measured in this read-only
  pass, and the 2.5 ms invariant's hardware class remains as recorded there.
- **Entity/loot probes** depend on proto-chunk entity/block-entity exposure that the
  current `generate_chunk -> ChunkColumn` surface may not fully expose (spawner
  SpawnData, structure-spawned entities). If exposure is missing, that is a found gap
  for the implementing agent to surface — probes must not be weakened silently to match.

*End of spec. Re-grep RadByte `world_core/worldgen/vanilla/` before implementing; line
numbers are this working tree at Wave-20 analysis time.*
