# RadServer (`v26_3`) Gameplay Coverage & Limitations (`v0.6.0`)

This document states which gameplay systems are verified for the basic survival loop and which remain partial or unsupported.

## 1. Basic Survival Loop (Verified via Headless E2E & Unit Tests)
- **Wood & basic crafting:** 2×2 and 3×3 crafting for `oak_planks`, `crafting_table`, `stick`, `torch`, `chest`, `furnace`, plus wooden/stone/iron/diamond `pickaxe`, `sword`, `shovel`, `axe`, `hoe`, and custom JSON recipes in `datapacks/recipes/*.json`.
- **Mining & drops:** Tool-tier & block-hardness mining (`blocks.json`), block drops, and item pickup/merging.
- **Furnace:** Fuel consumption (`coal`, `charcoal`, planks/logs, etc.), smelting (`cobblestone`, `cobbled_deepslate`, `sand`/`red_sand`, logs → `charcoal`, `raw_iron`/`raw_copper`/`raw_gold` & ores, `porkchop`/`beef`/`chicken`/`mutton`/`potato`, `clay_ball`, `netherrack`), and persistence across restarts.
- **Vitals, combat & respawn:** Health, hunger, food consumption, fall/combat damage, death, item drop, and respawn.
- **Multi-dimension isolation:** Overworld, Nether (`DIM-1`), and End (`DIM1`) block/entity/player isolation.

## 2. Partial Systems
- **Crafting:** Built-in matcher covers core survival tools/workstations plus custom datapack JSON recipes; full vanilla recipe book (armor, dyes, slabs/stairs, brewing, smithing, banner/firework recipes) is not implemented.
- **World generation:** `Flat` and custom `Seeded` generators exist; `Seeded` uses RadByte's own noise implementation and does **not** produce seed-for-seed vanilla terrain, biomes, or structures.
- **Mobs:** 11 core mob archetypes with spatial buckets, basic AI, and combat; full vanilla mob roster, spawning rules, breeding, and villager trading are not implemented.
- **Redstone & physics:** Core redstone wire, levers, lamps, repeaters, pistons, TNT, and scheduled fluid/gravity ticks exist; full vanilla redstone comparator/observer/quasi-connectivity parity is not implemented.

## 3. Unsupported Systems
- Full vanilla structure generation, loot-table/predicate/function datapacks, and live entity/UI packet loops for advanced workstations (core engines for Anvil, Smithing Table, Stonecutter, Brewing Stand, Enchanting Table, Villager trading/restocking, Vehicles/Bosses/dimension mobs, Advancements + `/advancement`, Scoreboards + `/scoreboard`, and vanilla XP levels/`/xp` persistence are implemented and unit-tested; live screen/entity/scoreboard wire sync and world XP orb entities remain partial).
- Vanilla structure generation (villages, strongholds, monuments, trial chambers).
- Vanilla advancements, recipe book unlocks, scoreboards, and full vanilla command/selector syntax.
- Vanilla datapack loot tables, predicates, and worldgen JSON packs.
