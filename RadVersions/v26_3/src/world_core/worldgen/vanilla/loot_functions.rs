//! Deterministic structure loot generation and spawner binding (Wave 21).
//!
//! Loot is generated per chest from `(world seed, loot kind, chest world
//! position)` only, using the same Xoroshiro positional-fork primitives as
//! the structure placement streams: the same chest position always yields
//! the same contents regardless of generation order, and no shared builder
//! RNG stream is consumed (so geometry streams are untouched).
//!
//! Item pools are written by **name** (`minecraft:bread`, …) — never by
//! numeric item id. That matches the chest block-entity format this server
//! already persists and reloads: `apply_block_entities_to_stores` in
//! `net/mod.rs` reads each `Items` entry's `id` string and resolves it via
//! `RegistryProvider::item_by_name` at load time, skipping unknown names.
//! [`loot_for_structure_with_provider`] additionally pre-filters a pool to
//! the names a given provider actually knows, for callers that have one at
//! generation time.
//!
//! Spawner binding uses the vanilla spawner block-entity shape
//! (`id = "minecraft:mob_spawner"`, `SpawnData.entity.id = "<entity>"`).
//! There is currently **no** spawner-BE reader in the server (`net/mod.rs`
//! only applies `minecraft:chest` / `minecraft:furnace` entities, and no
//! `SpawnData` handling exists in gameplay/net), so these block entities
//! persist to Anvil and are vanilla-readable, but the live server does not
//! yet tick mob spawners from them — wiring that reader is coordinator
//! scope (see the Wave 21 Agent 2 report).

use std::collections::BTreeMap;

use rad_core::nbt::NbtTag;
use rad_core::registry_provider::RegistryProvider;

use super::random::Xoroshiro128PlusPlus;
use super::structures::StructureKind;
use crate::world_core::anvil::ChunkColumn;

/// Which loot pool a chest draws from.
///
/// Overworld kinds mirror [`StructureKind`]; `Dungeon`, `Fortress`,
/// `Bastion`, `BastionTreasure`, `EndCityTower`, and `EndCityShip` exist for
/// the monster-room pass in `features.rs` and the Nether/End generators
/// (Agent 3 files), which call [`loot_for_structure`] directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LootKind {
    /// Generic village house chest. Profession-specific clusters are not
    /// distinguishable in the code-built houses (only a crafting table /
    /// furnace furniture probe exists), so villages use one generic pool.
    Village,
    /// Monster-room (dungeon) chest.
    Dungeon,
    /// Nether fortress chest (blaze-room and corridor chests share a pool).
    Fortress,
    /// Bastion remnant chest, non-treasure variants.
    Bastion,
    /// Bastion remnant treasure-variant chest (gold-heavy emphasis).
    BastionTreasure,
    /// End-city tower loot chest.
    EndCityTower,
    /// End-city ship loot chest. The ship's elytra lives in an item frame
    /// placed by `end.rs`, not in this chest, so it is deliberately absent.
    EndCityShip,
    /// Woodland mansion chest.
    WoodlandMansion,
    /// Trial-chamber chest.
    TrialChambers,
    /// Ancient-city chest.
    AncientCity,
    /// Desert pyramid treasure-room chest.
    DesertPyramid,
    /// Jungle pyramid chest.
    JunglePyramid,
    /// Ruined-portal chest.
    RuinedPortal,
    /// Pillager outpost chest.
    PillagerOutpost,
    /// Shipwreck (and beached variant) chest.
    Shipwreck,
    /// Ocean-ruin (cold and warm) chest.
    OceanRuin,
    /// Buried-treasure chest.
    BuriedTreasure,
    /// Abandoned-mineshaft (and mesa variant) chest.
    Mineshaft,
    /// Trail-ruins chest.
    TrailRuins,
    /// Igloo (basement) chest.
    Igloo,
    /// Abandoned campsite chest (template-only kind).
    AbandonedCamp,
}

impl LootKind {
    /// Stable stream name mixed into the per-chest RNG seed.
    #[must_use]
    pub const fn stream_name(self) -> &'static str {
        match self {
            Self::Village => "loot:village",
            Self::Dungeon => "loot:dungeon",
            Self::Fortress => "loot:nether_fortress",
            Self::Bastion => "loot:bastion",
            Self::BastionTreasure => "loot:bastion_treasure",
            Self::EndCityTower => "loot:end_city_tower",
            Self::EndCityShip => "loot:end_city_ship",
            Self::WoodlandMansion => "loot:woodland_mansion",
            Self::TrialChambers => "loot:trial_chambers",
            Self::AncientCity => "loot:ancient_city",
            Self::DesertPyramid => "loot:desert_pyramid",
            Self::JunglePyramid => "loot:jungle_pyramid",
            Self::RuinedPortal => "loot:ruined_portal",
            Self::PillagerOutpost => "loot:pillager_outpost",
            Self::Shipwreck => "loot:shipwreck",
            Self::OceanRuin => "loot:ocean_ruin",
            Self::BuriedTreasure => "loot:buried_treasure",
            Self::Mineshaft => "loot:mineshaft",
            Self::TrailRuins => "loot:trail_ruins",
            Self::Igloo => "loot:igloo",
            Self::AbandonedCamp => "loot:abandoned_camp",
        }
    }

    /// Maps an overworld [`StructureKind`] to its loot pool, if that kind
    /// places loot chests. Kinds whose builders place no chest (swamp hut,
    /// ocean monument, stronghold portal room) return `None`.
    #[must_use]
    pub const fn from_structure_kind(kind: StructureKind) -> Option<Self> {
        Some(match kind {
            StructureKind::Village => Self::Village,
            StructureKind::WoodlandMansion => Self::WoodlandMansion,
            StructureKind::TrialChambers => Self::TrialChambers,
            StructureKind::AncientCity => Self::AncientCity,
            StructureKind::DesertPyramid => Self::DesertPyramid,
            StructureKind::JunglePyramid => Self::JunglePyramid,
            StructureKind::RuinedPortal => Self::RuinedPortal,
            StructureKind::PillagerOutpost => Self::PillagerOutpost,
            StructureKind::Shipwreck | StructureKind::ShipwreckBeached => Self::Shipwreck,
            StructureKind::OceanRuin
            | StructureKind::OceanRuinCold
            | StructureKind::OceanRuinWarm => Self::OceanRuin,
            StructureKind::BuriedTreasure => Self::BuriedTreasure,
            StructureKind::Mineshaft | StructureKind::MineshaftMesa => Self::Mineshaft,
            StructureKind::TrailRuins => Self::TrailRuins,
            StructureKind::Igloo => Self::Igloo,
            StructureKind::AbandonedCamp => Self::AbandonedCamp,
            StructureKind::SwampHut | StructureKind::OceanMonument | StructureKind::Stronghold => {
                return None;
            }
        })
    }

    /// `(min, max)` number of item stacks rolled for one chest.
    #[must_use]
    pub const fn roll_range(self) -> (usize, usize) {
        match self {
            Self::Village => (2, 5),
            Self::Dungeon => (2, 4),
            Self::Fortress => (2, 5),
            Self::Bastion => (2, 4),
            Self::BastionTreasure => (3, 6),
            Self::EndCityTower => (2, 5),
            Self::EndCityShip => (3, 6),
            Self::WoodlandMansion => (2, 5),
            Self::TrialChambers => (3, 6),
            Self::AncientCity => (3, 6),
            Self::DesertPyramid => (2, 4),
            Self::JunglePyramid => (2, 4),
            Self::RuinedPortal => (2, 4),
            Self::PillagerOutpost => (2, 4),
            Self::Shipwreck => (2, 4),
            Self::OceanRuin => (2, 4),
            Self::BuriedTreasure => (2, 4),
            Self::Mineshaft => (1, 3),
            Self::TrailRuins => (1, 3),
            Self::Igloo => (2, 3),
            Self::AbandonedCamp => (2, 4),
        }
    }
}

/// One weighted pool entry: item name, draw weight, and stack-count range.
#[derive(Debug, Clone, Copy)]
pub struct PoolEntry {
    /// Namespaced item name (e.g. `minecraft:bread`); resolved by name at
    /// chest-load time, never a numeric id.
    pub name: &'static str,
    /// Relative draw weight (`0` entries are never drawn; none are).
    pub weight: u32,
    /// Minimum stack count.
    pub min_count: u32,
    /// Maximum stack count.
    pub max_count: u32,
}

/// Shorthand for one [`PoolEntry`].
const fn e(name: &'static str, weight: u32, min_count: u32, max_count: u32) -> PoolEntry {
    PoolEntry {
        name,
        weight,
        min_count,
        max_count,
    }
}

/// Item pools per [`LootKind`], by item name (see module docs).
const VILLAGE_POOL: &[PoolEntry] = &[
    e("minecraft:bread", 10, 2, 5),
    e("minecraft:wheat", 6, 2, 6),
    e("minecraft:carrot", 5, 2, 5),
    e("minecraft:potato", 5, 2, 5),
    e("minecraft:apple", 4, 1, 3),
    e("minecraft:emerald", 2, 1, 2),
    e("minecraft:iron_ingot", 2, 1, 2),
    e("minecraft:coal", 3, 2, 5),
    e("minecraft:oak_planks", 3, 3, 8),
    e("minecraft:stick", 3, 2, 6),
    e("minecraft:torch", 3, 2, 4),
];

const DUNGEON_POOL: &[PoolEntry] = &[
    e("minecraft:gunpowder", 8, 1, 4),
    e("minecraft:string", 8, 1, 4),
    e("minecraft:bone", 8, 1, 4),
    e("minecraft:rotten_flesh", 8, 1, 4),
    e("minecraft:spider_eye", 4, 1, 2),
    e("minecraft:bread", 4, 1, 2),
    e("minecraft:wheat", 4, 1, 3),
    e("minecraft:redstone", 3, 1, 4),
    e("minecraft:iron_ingot", 2, 1, 2),
    e("minecraft:saddle", 1, 1, 1),
    e("minecraft:name_tag", 1, 1, 1),
    e("minecraft:bucket", 1, 1, 1),
    e("minecraft:golden_apple", 1, 1, 1),
];

const FORTRESS_POOL: &[PoolEntry] = &[
    e("minecraft:blaze_rod", 8, 1, 3),
    e("minecraft:nether_wart", 8, 2, 5),
    e("minecraft:nether_brick", 6, 1, 4),
    e("minecraft:iron_ingot", 4, 1, 3),
    e("minecraft:gold_ingot", 4, 1, 3),
    e("minecraft:bone", 3, 1, 3),
    e("minecraft:saddle", 1, 1, 1),
    e("minecraft:diamond", 1, 1, 1),
];

const BASTION_POOL: &[PoolEntry] = &[
    e("minecraft:iron_ingot", 6, 1, 3),
    e("minecraft:gold_ingot", 6, 1, 3),
    e("minecraft:arrow", 6, 4, 8),
    e("minecraft:crossbow", 2, 1, 1),
    e("minecraft:bone", 4, 1, 3),
    e("minecraft:string", 4, 1, 3),
    e("minecraft:leather", 3, 1, 3),
    e("minecraft:saddle", 1, 1, 1),
];

const BASTION_TREASURE_POOL: &[PoolEntry] = &[
    e("minecraft:gold_ingot", 10, 2, 6),
    e("minecraft:gold_block", 4, 1, 2),
    e("minecraft:golden_carrot", 5, 2, 4),
    e("minecraft:ancient_debris", 2, 1, 1),
    e("minecraft:netherite_scrap", 1, 1, 1),
    e("minecraft:diamond", 2, 1, 1),
    e("minecraft:iron_ingot", 4, 1, 3),
    e("minecraft:soul_sand", 3, 1, 3),
    e("minecraft:lodestone", 1, 1, 1),
];

const END_CITY_TOWER_POOL: &[PoolEntry] = &[
    e("minecraft:shulker_shell", 6, 1, 2),
    e("minecraft:diamond", 4, 1, 2),
    e("minecraft:emerald", 4, 1, 3),
    e("minecraft:iron_ingot", 5, 1, 3),
    e("minecraft:gold_ingot", 5, 1, 3),
    e("minecraft:end_stone", 5, 2, 5),
    e("minecraft:purpur_block", 4, 1, 3),
    e("minecraft:enchanted_book", 2, 1, 1),
    e("minecraft:diamond_sword", 1, 1, 1),
    e("minecraft:diamond_chestplate", 1, 1, 1),
];

const END_CITY_SHIP_POOL: &[PoolEntry] = &[
    e("minecraft:shulker_shell", 8, 1, 3),
    e("minecraft:diamond", 5, 1, 3),
    e("minecraft:emerald", 5, 1, 4),
    e("minecraft:gold_ingot", 5, 1, 4),
    e("minecraft:enchanted_book", 3, 1, 1),
    e("minecraft:dragon_head", 1, 1, 1),
    e("minecraft:iron_ingot", 4, 1, 3),
    e("minecraft:purpur_block", 4, 1, 3),
];

const WOODLAND_MANSION_POOL: &[PoolEntry] = &[
    e("minecraft:book", 6, 1, 3),
    e("minecraft:paper", 6, 2, 5),
    e("minecraft:emerald", 3, 1, 3),
    e("minecraft:bread", 4, 1, 3),
    e("minecraft:wheat", 4, 2, 5),
    e("minecraft:iron_ingot", 3, 1, 2),
    e("minecraft:name_tag", 1, 1, 1),
    e("minecraft:saddle", 1, 1, 1),
    e("minecraft:golden_apple", 1, 1, 1),
    e("minecraft:diamond", 1, 1, 1),
];

const TRIAL_CHAMBERS_POOL: &[PoolEntry] = &[
    e("minecraft:trial_key", 6, 1, 2),
    e("minecraft:arrow", 8, 4, 8),
    e("minecraft:bow", 3, 1, 1),
    e("minecraft:iron_ingot", 5, 1, 3),
    e("minecraft:emerald", 4, 1, 3),
    e("minecraft:bread", 4, 2, 4),
    e("minecraft:wind_charge", 3, 1, 3),
    e("minecraft:golden_apple", 1, 1, 1),
    e("minecraft:iron_chestplate", 1, 1, 1),
    e("minecraft:tipped_arrow", 2, 2, 4),
];

const ANCIENT_CITY_POOL: &[PoolEntry] = &[
    e("minecraft:echo_shard", 5, 1, 2),
    e("minecraft:sculk", 5, 1, 4),
    e("minecraft:diamond", 3, 1, 2),
    e("minecraft:emerald", 4, 1, 3),
    e("minecraft:amethyst_shard", 4, 1, 3),
    e("minecraft:iron_ingot", 4, 1, 3),
    e("minecraft:golden_apple", 2, 1, 1),
    e("minecraft:enchanted_book", 2, 1, 1),
    e("minecraft:candle", 3, 1, 3),
    e("minecraft:coal", 3, 2, 5),
];

const DESERT_PYRAMID_POOL: &[PoolEntry] = &[
    e("minecraft:diamond", 4, 1, 3),
    e("minecraft:emerald", 5, 1, 4),
    e("minecraft:iron_ingot", 6, 1, 4),
    e("minecraft:gold_ingot", 6, 1, 4),
    e("minecraft:bone", 5, 1, 4),
    e("minecraft:rotten_flesh", 5, 1, 4),
    e("minecraft:spider_eye", 4, 1, 3),
    e("minecraft:gunpowder", 3, 1, 3),
    e("minecraft:sand", 4, 2, 5),
    e("minecraft:saddle", 1, 1, 1),
    e("minecraft:name_tag", 1, 1, 1),
];

const JUNGLE_PYRAMID_POOL: &[PoolEntry] = &[
    e("minecraft:arrow", 6, 2, 5),
    e("minecraft:bone", 6, 1, 4),
    e("minecraft:iron_ingot", 5, 1, 3),
    e("minecraft:emerald", 3, 1, 2),
    e("minecraft:vine", 4, 1, 3),
    e("minecraft:stick", 4, 2, 5),
    e("minecraft:string", 4, 1, 3),
    e("minecraft:gold_ingot", 1, 1, 1),
    e("minecraft:diamond", 1, 1, 1),
];

const RUINED_PORTAL_POOL: &[PoolEntry] = &[
    e("minecraft:obsidian", 6, 1, 3),
    e("minecraft:flint_and_steel", 3, 1, 1),
    e("minecraft:fire_charge", 4, 1, 2),
    e("minecraft:gold_ingot", 4, 1, 2),
    e("minecraft:iron_nugget", 5, 2, 4),
    e("minecraft:flint", 4, 1, 2),
    e("minecraft:golden_carrot", 3, 1, 2),
    e("minecraft:enchanted_golden_apple", 1, 1, 1),
];

const PILLAGER_OUTPOST_POOL: &[PoolEntry] = &[
    e("minecraft:arrow", 8, 3, 6),
    e("minecraft:crossbow", 3, 1, 1),
    e("minecraft:bread", 5, 1, 2),
    e("minecraft:potato", 5, 1, 3),
    e("minecraft:wheat", 4, 1, 3),
    e("minecraft:iron_ingot", 3, 1, 2),
    e("minecraft:experience_bottle", 3, 1, 2),
    e("minecraft:emerald", 1, 1, 1),
    e("minecraft:goat_horn", 1, 1, 1),
];

const SHIPWRECK_POOL: &[PoolEntry] = &[
    e("minecraft:paper", 8, 2, 4),
    e("minecraft:iron_ingot", 5, 1, 2),
    e("minecraft:gold_ingot", 2, 1, 2),
    e("minecraft:emerald", 2, 1, 2),
    e("minecraft:book", 4, 1, 1),
    e("minecraft:feather", 4, 1, 3),
    e("minecraft:leather", 4, 1, 3),
    e("minecraft:coal", 4, 1, 3),
    e("minecraft:bamboo", 4, 1, 3),
    e("minecraft:spyglass", 1, 1, 1),
];

const OCEAN_RUIN_POOL: &[PoolEntry] = &[
    e("minecraft:iron_ingot", 5, 1, 3),
    e("minecraft:gold_ingot", 3, 1, 2),
    e("minecraft:emerald", 2, 1, 2),
    e("minecraft:prismarine_shard", 6, 1, 3),
    e("minecraft:prismarine_crystals", 5, 1, 2),
    e("minecraft:bone", 4, 1, 3),
    e("minecraft:string", 4, 1, 3),
    e("minecraft:rotten_flesh", 4, 1, 3),
    e("minecraft:nautilus_shell", 1, 1, 1),
    e("minecraft:heart_of_the_sea", 1, 1, 1),
];

const BURIED_TREASURE_POOL: &[PoolEntry] = &[
    e("minecraft:iron_ingot", 7, 1, 4),
    e("minecraft:gold_ingot", 5, 1, 2),
    e("minecraft:emerald", 4, 1, 2),
    e("minecraft:diamond", 2, 1, 1),
    e("minecraft:prismarine_crystals", 3, 1, 2),
    e("minecraft:heart_of_the_sea", 1, 1, 1),
];

const MINESHAFT_POOL: &[PoolEntry] = &[
    e("minecraft:rail", 6, 2, 4),
    e("minecraft:powered_rail", 3, 1, 2),
    e("minecraft:detector_rail", 2, 1, 2),
    e("minecraft:torch", 6, 2, 4),
    e("minecraft:bread", 4, 1, 2),
    e("minecraft:coal", 4, 1, 3),
    e("minecraft:iron_ingot", 3, 1, 2),
    e("minecraft:redstone", 3, 1, 3),
    e("minecraft:melon_slice", 3, 1, 2),
    e("minecraft:saddle", 1, 1, 1),
    e("minecraft:name_tag", 1, 1, 1),
    e("minecraft:golden_apple", 1, 1, 1),
];

const TRAIL_RUINS_POOL: &[PoolEntry] = &[
    e("minecraft:iron_nugget", 6, 2, 4),
    e("minecraft:gold_nugget", 5, 2, 4),
    e("minecraft:coal", 5, 1, 3),
    e("minecraft:clay_ball", 4, 1, 3),
    e("minecraft:terracotta", 4, 1, 3),
    e("minecraft:wheat_seeds", 4, 1, 3),
    e("minecraft:stick", 4, 2, 5),
    e("minecraft:bread", 3, 1, 2),
    e("minecraft:emerald", 1, 1, 1),
    e("minecraft:iron_ingot", 1, 1, 1),
];

const IGLOO_POOL: &[PoolEntry] = &[
    e("minecraft:golden_apple", 5, 1, 1),
    e("minecraft:bread", 6, 2, 3),
    e("minecraft:apple", 4, 1, 2),
    e("minecraft:coal", 4, 1, 3),
    e("minecraft:emerald", 1, 1, 1),
];

const ABANDONED_CAMP_POOL: &[PoolEntry] = &[
    e("minecraft:bread", 6, 1, 3),
    e("minecraft:baked_potato", 5, 1, 3),
    e("minecraft:cooked_porkchop", 4, 1, 2),
    e("minecraft:pumpkin_pie", 3, 1, 2),
    e("minecraft:coal", 4, 1, 3),
    e("minecraft:torch", 4, 2, 4),
    e("minecraft:iron_ingot", 2, 1, 2),
    e("minecraft:wheat", 3, 1, 3),
];

/// The item pool for `kind` (name-resolved at load; see module docs).
#[must_use]
pub fn pool_for(kind: LootKind) -> &'static [PoolEntry] {
    match kind {
        LootKind::Village => VILLAGE_POOL,
        LootKind::Dungeon => DUNGEON_POOL,
        LootKind::Fortress => FORTRESS_POOL,
        LootKind::Bastion => BASTION_POOL,
        LootKind::BastionTreasure => BASTION_TREASURE_POOL,
        LootKind::EndCityTower => END_CITY_TOWER_POOL,
        LootKind::EndCityShip => END_CITY_SHIP_POOL,
        LootKind::WoodlandMansion => WOODLAND_MANSION_POOL,
        LootKind::TrialChambers => TRIAL_CHAMBERS_POOL,
        LootKind::AncientCity => ANCIENT_CITY_POOL,
        LootKind::DesertPyramid => DESERT_PYRAMID_POOL,
        LootKind::JunglePyramid => JUNGLE_PYRAMID_POOL,
        LootKind::RuinedPortal => RUINED_PORTAL_POOL,
        LootKind::PillagerOutpost => PILLAGER_OUTPOST_POOL,
        LootKind::Shipwreck => SHIPWRECK_POOL,
        LootKind::OceanRuin => OCEAN_RUIN_POOL,
        LootKind::BuriedTreasure => BURIED_TREASURE_POOL,
        LootKind::Mineshaft => MINESHAFT_POOL,
        LootKind::TrailRuins => TRAIL_RUINS_POOL,
        LootKind::Igloo => IGLOO_POOL,
        LootKind::AbandonedCamp => ABANDONED_CAMP_POOL,
    }
}

/// One generated chest stack, in the slot/name/count shape the chest
/// block-entity `Items` list persists (`net/mod.rs` reads exactly these
/// keys: `Slot` byte, `id` name string, `count` int).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LootItem {
    /// Namespaced item name.
    pub name: &'static str,
    /// Stack count (`1..=64`).
    pub count: u8,
    /// Chest slot (`0..27`), unique within one chest.
    pub slot: u8,
}

/// Per-position loot RNG: `(world seed, kind stream, chest position)`.
/// Pure function of those inputs — generation order cannot affect it.
#[must_use]
pub fn loot_rng(seed: i64, kind: LootKind, x: i32, y: i32, z: i32) -> Xoroshiro128PlusPlus {
    let mut base = Xoroshiro128PlusPlus::from_seed(seed).fork_with_name(kind.stream_name());
    base.fork_positional(x, y, z)
}

/// The vanilla loot-table id a generated chest carries in its `LootTable`
/// tag (W5/W9). Names are the canonical 26.3 tables for the structure the
/// pool approximates; two RadByte pools that share one vanilla table
/// (end-city tower and ship) map to the same id, which is why decoding
/// takes the expected [`LootKind`] back from the caller.
#[must_use]
pub fn loot_table_id(kind: LootKind) -> &'static str {
    match kind {
        LootKind::Village => "minecraft:chests/village/village_plains_house",
        LootKind::Dungeon => "minecraft:chests/simple_dungeon",
        LootKind::Fortress => "minecraft:chests/nether_bridge",
        LootKind::Bastion => "minecraft:chests/bastion_other",
        LootKind::BastionTreasure => "minecraft:chests/bastion_treasure",
        LootKind::EndCityTower | LootKind::EndCityShip => "minecraft:chests/end_city_treasure",
        LootKind::WoodlandMansion => "minecraft:chests/woodland_mansion",
        LootKind::TrialChambers => "minecraft:chests/trial_chambers/reward",
        LootKind::AncientCity => "minecraft:chests/ancient_city",
        LootKind::DesertPyramid => "minecraft:chests/desert_pyramid",
        LootKind::JunglePyramid => "minecraft:chests/jungle_temple",
        LootKind::RuinedPortal => "minecraft:chests/ruined_portal",
        LootKind::PillagerOutpost => "minecraft:chests/pillager_outpost",
        LootKind::Shipwreck => "minecraft:chests/shipwreck_treasure",
        LootKind::OceanRuin => "minecraft:chests/underwater_ruin_big",
        LootKind::BuriedTreasure => "minecraft:chests/buried_treasure",
        LootKind::Mineshaft => "minecraft:chests/abandoned_mineshaft",
        LootKind::TrailRuins => "minecraft:chests/trail_ruins_rare",
        LootKind::Igloo => "minecraft:chests/igloo_chest",
        LootKind::AbandonedCamp => "minecraft:chests/abandoned_camp",
    }
}

/// Deterministic per-chest seed stored as `LootTableSeed` (W5/W9): derived
/// from the world seed, the loot stream and the chest position only, and
/// normalised to a non-zero value (`0` means "roll a random seed" in
/// vanilla). The chest's `Items` are [`loot_for_chest_seed`] of this seed,
/// so the stored metadata reproduces the contents exactly.
#[must_use]
pub fn chest_seed(world_seed: i64, kind: LootKind, x: i32, y: i32, z: i32) -> i64 {
    let mut base = Xoroshiro128PlusPlus::from_seed(world_seed)
        .fork_with_name("loot:chest_seed")
        .fork_with_name(kind.stream_name());
    let seed = base.fork_positional(x, y, z).next_long() as i64;
    if seed == 0 { 1 } else { seed }
}

/// Rolls one chest's contents from its stored `LootTableSeed`.
#[must_use]
pub fn loot_for_chest_seed(kind: LootKind, chest_seed: i64) -> Vec<LootItem> {
    loot_for_structure_with_rng(kind, &mut Xoroshiro128PlusPlus::from_seed(chest_seed))
}

/// Generates the contents of one chest of `kind` at world `(x, y, z)` in
/// the world seeded by `seed`. Same inputs always produce the same items.
/// Bounded: at most [`LootKind::roll_range`].1 stacks (≤6), so generation
/// cost is trivial and confined to structure chests.
#[must_use]
pub fn loot_for_structure(kind: LootKind, seed: i64, x: i32, y: i32, z: i32) -> Vec<LootItem> {
    loot_for_chest_seed(kind, chest_seed(seed, kind, x, y, z))
}

/// [`loot_for_structure`] with an explicit RNG (for callers that already
/// forked a per-chest stream; the stream must still be per-chest seeded).
#[must_use]
pub fn loot_for_structure_with_rng(
    kind: LootKind,
    rng: &mut Xoroshiro128PlusPlus,
) -> Vec<LootItem> {
    let pool = pool_for(kind);
    let total_weight: u32 = pool.iter().map(|entry| entry.weight).sum();
    let (min_rolls, max_rolls) = kind.roll_range();
    let rolls = min_rolls + rng.next_int_bounded((max_rolls - min_rolls + 1) as u32) as usize;
    // Distinct slots: deterministic shuffle of 0..27 on the same stream.
    let mut slots: Vec<u8> = (0..27).collect();
    for i in (1..slots.len()).rev() {
        let j = rng.next_int_bounded((i + 1) as u32) as usize;
        slots.swap(i, j);
    }
    let mut items = Vec::with_capacity(rolls);
    for &slot in slots.iter().take(rolls) {
        let mut pick = rng.next_int_bounded(total_weight);
        let entry = pool
            .iter()
            .find(|candidate| {
                if pick < candidate.weight {
                    true
                } else {
                    pick -= candidate.weight;
                    false
                }
            })
            .unwrap_or(&pool[pool.len() - 1]);
        let span = entry.max_count - entry.min_count + 1;
        let count = entry.min_count + rng.next_int_bounded(span);
        items.push(LootItem {
            name: entry.name,
            count: count.min(64) as u8,
            slot,
        });
    }
    items.sort_by_key(|item| item.slot);
    items
}

/// [`loot_for_structure`] filtered to names `provider` resolves, for
/// generation paths that have a registry provider available. Filtering
/// only drops stacks; it never re-rolls, so the surviving stacks are a
/// subset of the unfiltered roll for the same inputs.
#[must_use]
pub fn loot_for_structure_with_provider(
    kind: LootKind,
    seed: i64,
    x: i32,
    y: i32,
    z: i32,
    provider: &dyn RegistryProvider,
) -> Vec<LootItem> {
    loot_for_structure(kind, seed, x, y, z)
        .into_iter()
        .filter(|item| provider.item_by_name(item.name).is_some())
        .collect()
}

/// Builds the chest block-entity NBT compound for `items` at `(x, y, z)`,
/// in the exact shape `net/mod.rs` persists/reloads: `id`, `x`, `y`, `z`,
/// and `Items` = list of `{Slot: byte, id: string, count: int}`. Generated
/// chests additionally carry vanilla loot metadata (W5/W9): `LootTable` =
/// [`loot_table_id`] and `LootTableSeed` = [`chest_seed`], so the contents
/// can be re-derived from the stored table+seed alone.
#[must_use]
pub fn chest_block_entity(
    x: i32,
    y: i32,
    z: i32,
    kind: LootKind,
    world_seed: i64,
    items: &[LootItem],
) -> BTreeMap<String, NbtTag> {
    let item_tags: Vec<NbtTag> = items
        .iter()
        .map(|item| {
            let mut entry = BTreeMap::new();
            entry.insert("Slot".to_string(), NbtTag::Byte(item.slot as i8));
            entry.insert("id".to_string(), NbtTag::String(item.name.to_string()));
            entry.insert("count".to_string(), NbtTag::Int(i32::from(item.count)));
            NbtTag::Compound(entry)
        })
        .collect();
    let mut be = BTreeMap::new();
    be.insert(
        "id".to_string(),
        NbtTag::String("minecraft:chest".to_string()),
    );
    be.insert("x".to_string(), NbtTag::Int(x));
    be.insert("y".to_string(), NbtTag::Int(y));
    be.insert("z".to_string(), NbtTag::Int(z));
    be.insert(
        "LootTable".to_string(),
        NbtTag::String(loot_table_id(kind).to_string()),
    );
    be.insert(
        "LootTableSeed".to_string(),
        NbtTag::Long(chest_seed(world_seed, kind, x, y, z)),
    );
    be.insert("Items".to_string(), NbtTag::List(item_tags));
    be
}

/// Re-rolls a generated chest's contents from its stored `LootTable` /
/// `LootTableSeed` (W9 roundtrip). `expected_kind` supplies the pool for
/// table ids shared by two RadByte kinds (end-city tower/ship); the seed
/// alone reproduces the exact stacks. Returns `None` when the block entity
/// is not a generated chest or its metadata is missing.
#[must_use]
pub fn chest_loot_from_block_entity(
    be: &BTreeMap<String, NbtTag>,
    expected_kind: LootKind,
) -> Option<Vec<LootItem>> {
    let Some(NbtTag::String(table)) = be.get("LootTable") else {
        return None;
    };
    if table != loot_table_id(expected_kind) {
        return None;
    }
    let Some(NbtTag::Long(seed)) = be.get("LootTableSeed") else {
        return None;
    };
    Some(loot_for_chest_seed(expected_kind, *seed))
}

/// Inserts `be` into `col.block_entities`, replacing any existing entity
/// with the same `(id, x, y, z)` (idempotent rebuilds stay single-entry).
/// Returns `true` when the entity's position lies inside chunk
/// `(chunk_x, chunk_z)`; otherwise the column is left untouched, so callers
/// in other dimensions/chunks clip exactly like block writes do.
pub fn upsert_block_entity(
    col: &mut ChunkColumn,
    chunk_x: i32,
    chunk_z: i32,
    be: BTreeMap<String, NbtTag>,
) -> bool {
    let (Some(NbtTag::Int(x)), Some(NbtTag::Int(z)), Some(NbtTag::String(id))) = (
        be.get("x").cloned(),
        be.get("z").cloned(),
        be.get("id").cloned(),
    ) else {
        return false;
    };
    if x < chunk_x * 16 || x >= chunk_x * 16 + 16 || z < chunk_z * 16 || z >= chunk_z * 16 + 16 {
        return false;
    }
    let y = match be.get("y") {
        Some(NbtTag::Int(y)) => *y,
        _ => return false,
    };
    col.block_entities.retain(|existing| {
        !(existing.get("id") == Some(&NbtTag::String(id.clone()))
            && existing.get("x") == Some(&NbtTag::Int(x))
            && existing.get("y") == Some(&NbtTag::Int(y))
            && existing.get("z") == Some(&NbtTag::Int(z)))
    });
    col.block_entities.push(be);
    true
}

/// Convenience: generates loot for `kind` at `(x, y, z)` and upserts the
/// resulting chest block entity into `col` (clipped to `(chunk_x, chunk_z)`).
#[allow(clippy::too_many_arguments)] // raw block-entity coordinates + context; no natural grouping
pub fn place_loot_chest_entity(
    col: &mut ChunkColumn,
    chunk_x: i32,
    chunk_z: i32,
    kind: LootKind,
    seed: i64,
    x: i32,
    y: i32,
    z: i32,
) -> bool {
    let items = loot_for_structure(kind, seed, x, y, z);
    upsert_block_entity(
        col,
        chunk_x,
        chunk_z,
        chest_block_entity(x, y, z, kind, seed, &items),
    )
}

/// Where a spawner block's mob comes from; determines its entity binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnerContext {
    /// Dungeon monster room: zombie / skeleton / spider by per-position roll.
    Dungeon,
    /// Nether fortress blaze spawner: always a blaze.
    FortressBlaze,
    /// Trial-chamber melee spawner stand-in.
    TrialMelee,
    /// Trial-chamber ranged spawner stand-in. The procedural trial shell
    /// has no melee/ranged room distinction, so callers assign this by
    /// position (west spawner) as a documented approximation.
    TrialRanged,
    /// Ancient-city spawner stand-in (vanilla has no spawner here; the
    /// shell's spawner block stands in for the shrieker/warden source).
    AncientCity,
    /// End-city shulker spawner annex.
    EndCityShulker,
    /// Bastion spawner stand-in (`BastionVariant::Units` centre block).
    Bastion,
    /// Stronghold silverfish spawner (for a future library/portal-room pass).
    Silverfish,
}

/// Resolves the entity a spawner at world `(x, y, z)` in `seed` binds to.
/// Deterministic per position; fixed contexts ignore the roll.
#[must_use]
pub fn spawner_entity_for(
    context: SpawnerContext,
    seed: i64,
    x: i32,
    y: i32,
    z: i32,
) -> &'static str {
    match context {
        SpawnerContext::FortressBlaze => "minecraft:blaze",
        SpawnerContext::TrialMelee => "minecraft:zombie",
        SpawnerContext::TrialRanged => "minecraft:skeleton",
        SpawnerContext::AncientCity => "minecraft:warden",
        SpawnerContext::EndCityShulker => "minecraft:shulker",
        SpawnerContext::Bastion => "minecraft:piglin_brute",
        SpawnerContext::Silverfish => "minecraft:silverfish",
        SpawnerContext::Dungeon => {
            let mut base = Xoroshiro128PlusPlus::from_seed(seed).fork_with_name("spawner:dungeon");
            let mut rng = base.fork_positional(x, y, z);
            match rng.next_int_bounded(3) {
                0 => "minecraft:zombie",
                1 => "minecraft:skeleton",
                _ => "minecraft:spider",
            }
        }
    }
}

/// Builds the mob-spawner block-entity NBT compound binding `entity_name`
/// at `(x, y, z)`: vanilla `minecraft:mob_spawner` with
/// `SpawnData: {entity: {id: "<entity>"}}`. (No `SpawnData` reader exists
/// in the server yet — see module docs.)
#[must_use]
pub fn spawner_block_entity(x: i32, y: i32, z: i32, entity_name: &str) -> BTreeMap<String, NbtTag> {
    let mut entity = BTreeMap::new();
    entity.insert("id".to_string(), NbtTag::String(entity_name.to_string()));
    let mut spawn_data = BTreeMap::new();
    spawn_data.insert("entity".to_string(), NbtTag::Compound(entity));
    let mut be = BTreeMap::new();
    be.insert(
        "id".to_string(),
        NbtTag::String("minecraft:mob_spawner".to_string()),
    );
    be.insert("x".to_string(), NbtTag::Int(x));
    be.insert("y".to_string(), NbtTag::Int(y));
    be.insert("z".to_string(), NbtTag::Int(z));
    be.insert("SpawnData".to_string(), NbtTag::Compound(spawn_data));
    be
}

/// Convenience: binds a spawner of `context` at `(x, y, z)` and upserts its
/// block entity into `col` (clipped to `(chunk_x, chunk_z)`). Returns the
/// bound entity name.
#[allow(clippy::too_many_arguments)] // raw block-entity coordinates + context; no natural grouping
pub fn place_spawner_entity(
    col: &mut ChunkColumn,
    chunk_x: i32,
    chunk_z: i32,
    context: SpawnerContext,
    seed: i64,
    x: i32,
    y: i32,
    z: i32,
) -> &'static str {
    let entity = spawner_entity_for(context, seed, x, y, z);
    let _ = upsert_block_entity(col, chunk_x, chunk_z, spawner_block_entity(x, y, z, entity));
    entity
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world_core::test_support::synthetic_26_3_test_provider;

    const ALL_KINDS: &[LootKind] = &[
        LootKind::Village,
        LootKind::Dungeon,
        LootKind::Fortress,
        LootKind::Bastion,
        LootKind::BastionTreasure,
        LootKind::EndCityTower,
        LootKind::EndCityShip,
        LootKind::WoodlandMansion,
        LootKind::TrialChambers,
        LootKind::AncientCity,
        LootKind::DesertPyramid,
        LootKind::JunglePyramid,
        LootKind::RuinedPortal,
        LootKind::PillagerOutpost,
        LootKind::Shipwreck,
        LootKind::OceanRuin,
        LootKind::BuriedTreasure,
        LootKind::Mineshaft,
        LootKind::TrailRuins,
        LootKind::Igloo,
        LootKind::AbandonedCamp,
    ];

    #[test]
    fn loot_is_deterministic_per_seed_and_position() {
        for &kind in ALL_KINDS {
            let first = loot_for_structure(kind, 42, 128, 64, -256);
            let second = loot_for_structure(kind, 42, 128, 64, -256);
            assert_eq!(first, second, "{kind:?} must be deterministic");
            assert!(!first.is_empty(), "{kind:?} rolled no items");
        }
        // Different positions (same seed/kind) diverge for at least one probe.
        let rolls: Vec<_> = (0..8)
            .map(|i| loot_for_structure(LootKind::Dungeon, 7, i * 16, 40, 3))
            .collect();
        assert!(
            rolls.windows(2).any(|pair| pair[0] != pair[1]),
            "different chest positions must not all roll identical loot"
        );
    }

    #[test]
    fn loot_conservation_counts_within_pool_bounds() {
        for &kind in ALL_KINDS {
            let pool = pool_for(kind);
            let (min_rolls, max_rolls) = kind.roll_range();
            for seed in 0..20i64 {
                let items = loot_for_structure(kind, seed, 11, 32, -7);
                assert!(
                    (min_rolls..=max_rolls).contains(&items.len()),
                    "{kind:?} seed {seed}: {} stacks outside [{min_rolls},{max_rolls}]",
                    items.len()
                );
                let mut slots: Vec<u8> = items.iter().map(|item| item.slot).collect();
                slots.dedup();
                assert_eq!(slots.len(), items.len(), "{kind:?}: duplicate chest slots");
                for item in &items {
                    assert!(item.slot < 27, "{kind:?}: slot {} out of range", item.slot);
                    assert!((1..=64).contains(&item.count), "{kind:?}: bad count");
                    let entry = pool
                        .iter()
                        .find(|candidate| candidate.name == item.name)
                        .unwrap_or_else(|| panic!("{kind:?}: {} not in pool", item.name));
                    assert!(
                        (entry.min_count..=entry.max_count).contains(&u32::from(item.count)),
                        "{kind:?}: {} count {} outside [{},{}]",
                        item.name,
                        item.count,
                        entry.min_count,
                        entry.max_count
                    );
                }
            }
        }
    }

    #[test]
    fn dungeon_pool_has_food_and_gunpowder_by_name() {
        let mut names = std::collections::BTreeSet::new();
        for seed in 0..60i64 {
            for item in loot_for_structure(LootKind::Dungeon, seed, seed as i32, 40, 0) {
                names.insert(item.name);
            }
        }
        assert!(
            names.contains("minecraft:gunpowder"),
            "dungeon pool needs gunpowder"
        );
        assert!(
            names.contains("minecraft:bread"),
            "dungeon pool needs food (bread)"
        );
        assert!(names.contains("minecraft:string"));
        assert!(
            !names.contains("minecraft:shulker_shell"),
            "dungeon must not roll end-city items"
        );
    }

    #[test]
    fn end_city_pools_are_high_tier_and_distinct() {
        let collect = |kind: LootKind| {
            let mut names = std::collections::BTreeSet::new();
            for seed in 0..60i64 {
                for item in loot_for_structure(kind, seed, 0, 70, seed as i32) {
                    names.insert(item.name);
                }
            }
            names
        };
        let tower = collect(LootKind::EndCityTower);
        let ship = collect(LootKind::EndCityShip);
        for names in [&tower, &ship] {
            assert!(names.contains("minecraft:shulker_shell"));
            assert!(names.contains("minecraft:diamond"));
            assert!(
                !names.contains("minecraft:elytra"),
                "elytra is ship item-frame loot, never chest loot"
            );
        }
        assert_ne!(tower, ship, "tower and ship pools must differ");
        assert!(
            !collect(LootKind::Dungeon).contains("minecraft:shulker_shell"),
            "dungeon/end-city pools must not overlap on signature items"
        );
    }

    #[test]
    fn bastion_treasure_emphasises_gold() {
        let gold_stacks = |kind: LootKind| {
            (0..40i64)
                .flat_map(|seed| loot_for_structure(kind, seed, 5, 68, 5))
                .filter(|item| item.name.starts_with("minecraft:gold"))
                .count()
        };
        assert!(
            gold_stacks(LootKind::BastionTreasure) > gold_stacks(LootKind::Bastion),
            "treasure variant must roll gold more often than generic bastion"
        );
    }

    #[test]
    fn fortress_spawner_always_binds_blaze() {
        for seed in [0i64, 1, 42, -99, 123_456] {
            for (x, y, z) in [(0, 68, 0), (100, 70, -40), (-512, 66, 512)] {
                assert_eq!(
                    spawner_entity_for(SpawnerContext::FortressBlaze, seed, x, y, z),
                    "minecraft:blaze"
                );
            }
        }
    }

    #[test]
    fn dungeon_spawner_rolls_zombie_skeleton_spider() {
        let mut seen = std::collections::BTreeSet::new();
        for seed in 0..90i64 {
            seen.insert(spawner_entity_for(
                SpawnerContext::Dungeon,
                seed,
                seed as i32,
                30,
                0,
            ));
        }
        assert_eq!(
            seen,
            ["minecraft:zombie", "minecraft:skeleton", "minecraft:spider"]
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
        );
        // Fixed contexts are position-independent.
        assert_eq!(
            spawner_entity_for(SpawnerContext::EndCityShulker, 5, 1, 2, 3),
            "minecraft:shulker"
        );
        assert_eq!(
            spawner_entity_for(SpawnerContext::TrialRanged, 5, 1, 2, 3),
            "minecraft:skeleton"
        );
    }

    #[test]
    fn chest_and_spawner_block_entity_formats_match_server_readers() {
        let items = loot_for_structure(LootKind::Dungeon, 9, 16, 40, 32);
        let be = chest_block_entity(16, 40, 32, LootKind::Dungeon, 9, &items);
        assert_eq!(
            be.get("id"),
            Some(&NbtTag::String("minecraft:chest".to_string()))
        );
        assert_eq!(be.get("x"), Some(&NbtTag::Int(16)));
        assert_eq!(be.get("y"), Some(&NbtTag::Int(40)));
        assert_eq!(be.get("z"), Some(&NbtTag::Int(32)));
        assert_eq!(
            be.get("LootTable"),
            Some(&NbtTag::String(
                "minecraft:chests/simple_dungeon".to_string()
            ))
        );
        assert!(
            matches!(be.get("LootTableSeed"), Some(NbtTag::Long(seed)) if *seed != 0),
            "generated chest must carry a non-zero LootTableSeed"
        );
        let Some(NbtTag::List(entries)) = be.get("Items") else {
            panic!("chest BE must carry an Items list");
        };
        assert_eq!(entries.len(), items.len());
        for (entry, item) in entries.iter().zip(&items) {
            let NbtTag::Compound(map) = entry else {
                panic!("item entry must be a compound");
            };
            assert_eq!(map.get("Slot"), Some(&NbtTag::Byte(item.slot as i8)));
            assert_eq!(map.get("id"), Some(&NbtTag::String(item.name.to_string())));
            assert_eq!(map.get("count"), Some(&NbtTag::Int(i32::from(item.count))));
        }

        let spawner = spawner_block_entity(16, 40, 32, "minecraft:blaze");
        assert_eq!(
            spawner.get("id"),
            Some(&NbtTag::String("minecraft:mob_spawner".to_string()))
        );
        let Some(NbtTag::Compound(spawn_data)) = spawner.get("SpawnData") else {
            panic!("spawner BE must carry SpawnData");
        };
        let Some(NbtTag::Compound(entity)) = spawn_data.get("entity") else {
            panic!("SpawnData must carry an entity compound");
        };
        assert_eq!(
            entity.get("id"),
            Some(&NbtTag::String("minecraft:blaze".to_string()))
        );
    }

    #[test]
    fn stored_loot_table_and_seed_reproduce_chest_items() {
        // W9: generate -> (save/reload is identity for the BE map) -> the
        // stored table+seed reproduce exactly the Items written at
        // generation time, for every pool and several positions.
        for &kind in ALL_KINDS {
            for (x, y, z) in [(0, 40, 0), (128, 64, -256), (-33, 12, 77)] {
                let items = loot_for_structure(kind, 42, x, y, z);
                let be = chest_block_entity(x, y, z, kind, 42, &items);
                let replayed = chest_loot_from_block_entity(&be, kind)
                    .unwrap_or_else(|| panic!("{kind:?}: stored metadata must decode"));
                assert_eq!(replayed, items, "{kind:?} at ({x}, {y}, {z})");
            }
        }
        // The seed is per chest, not a constant: two positions differ.
        assert_ne!(
            chest_seed(42, LootKind::Dungeon, 0, 40, 0),
            chest_seed(42, LootKind::Dungeon, 16, 40, 0)
        );
        // A different world seed changes the stored seed (and the items).
        assert_ne!(
            chest_seed(42, LootKind::Dungeon, 0, 40, 0),
            chest_seed(43, LootKind::Dungeon, 0, 40, 0)
        );
        // Missing metadata decodes to None instead of panicking.
        let mut bare = chest_block_entity(0, 40, 0, LootKind::Dungeon, 42, &[]);
        bare.remove("LootTable");
        assert_eq!(chest_loot_from_block_entity(&bare, LootKind::Dungeon), None);
    }

    #[test]
    fn provider_filtered_loot_is_subset_of_provider_names() {
        let provider = synthetic_26_3_test_provider();
        let filtered = loot_for_structure_with_provider(LootKind::Dungeon, 42, 8, 40, 8, &provider);
        for item in &filtered {
            assert!(
                provider.item_by_name(item.name).is_some(),
                "{} must resolve in the provider",
                item.name
            );
        }
        let unfiltered = loot_for_structure(LootKind::Dungeon, 42, 8, 40, 8);
        assert!(
            filtered.len() <= unfiltered.len(),
            "filtering drops stacks, never adds them"
        );
        // Filtered output is still deterministic.
        assert_eq!(
            filtered,
            loot_for_structure_with_provider(LootKind::Dungeon, 42, 8, 40, 8, &provider)
        );
    }

    #[test]
    fn structure_kind_mapping_covers_chest_kinds() {
        assert_eq!(
            LootKind::from_structure_kind(StructureKind::Village),
            Some(LootKind::Village)
        );
        assert_eq!(
            LootKind::from_structure_kind(StructureKind::MineshaftMesa),
            Some(LootKind::Mineshaft)
        );
        assert_eq!(
            LootKind::from_structure_kind(StructureKind::ShipwreckBeached),
            Some(LootKind::Shipwreck)
        );
        assert_eq!(
            LootKind::from_structure_kind(StructureKind::OceanMonument),
            None,
            "monument builder places no chest"
        );
    }
}
