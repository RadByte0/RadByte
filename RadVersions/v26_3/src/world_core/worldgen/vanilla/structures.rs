//! Deterministic multi-chunk vanilla structures (`StructureStart` / `StructurePieces`).

use std::collections::BTreeMap;

use rad_core::nbt::NbtTag;
use rad_core::registry_provider::RegistryProvider;

use super::datapack::VanillaDatapack;
use super::loot_functions::{LootKind, SpawnerContext};
use super::random::Xoroshiro128PlusPlus;
use crate::world_core::anvil::{ChunkColumn, MAX_WORLD_Y_MINUS_1, MIN_WORLD_Y};

#[derive(Debug, Clone, Copy)]
pub struct StructurePalette {
    pub air: u16,
    pub cobblestone: u16,
    pub stone_bricks: u16,
    pub obsidian: u16,
    pub oak_planks: u16,
    pub sandstone: u16,
    pub end_portal_frame: u16,
    pub sand: u16,
    pub chiseled_sandstone: u16,
    pub dark_oak_planks: u16,
    pub dark_oak_log: u16,
    pub oak_log: u16,
    pub snow_block: u16,
    pub packed_ice: u16,
    pub chest: u16,
    pub tnt: u16,
    pub mossy_cobblestone: u16,
    pub bedrock: u16,
    pub lava: u16,
    pub prismarine: u16,
    pub prismarine_bricks: u16,
    pub dark_prismarine: u16,
    pub sea_lantern: u16,
    /// Plain stone (trial-chamber / foundation filler).
    pub stone: u16,
    /// Deepslate (ancient-city shell).
    pub deepslate: u16,
    /// Dirt (foundation blend under surface structures).
    pub dirt: u16,
    /// Monster spawner (dungeons are placed by `features.rs`; trial
    /// chambers / ancient cities reuse the spawner state as a stand-in
    /// until a `trial_spawner` state exists in the worldgen palette).
    pub spawner: u16,
    /// Crying obsidian (ruined-portal fragments).
    pub crying_obsidian: u16,
    /// Orange terracotta (mesa mineshaft accents).
    pub orange_terracotta: u16,
    /// Spruce log (mesa mineshaft supports, snowy/taiga houses).
    pub spruce_log: u16,
    /// Sculk (ancient-city ground cover / sensor stand-in).
    pub sculk: u16,
    /// Crafting table (village house probe block).
    pub crafting_table: u16,
    /// Furnace (village house furniture).
    pub furnace: u16,
    /// Glass (windows).
    pub glass: u16,
    /// Gold block (trial-chamber vault accents).
    pub gold_block: u16,
}

impl StructurePalette {
    /// Builds the structure palette from the resolved worldgen palette.
    #[must_use]
    pub fn from_worldgen(pal: &crate::world_core::worldgen::WorldgenPalette) -> Self {
        Self {
            air: pal.air,
            cobblestone: pal.cobblestone,
            stone_bricks: pal.stone_bricks,
            obsidian: pal.obsidian,
            oak_planks: pal.oak_planks,
            sandstone: pal.sandstone,
            end_portal_frame: pal.end_portal_frame,
            sand: pal.sand,
            chiseled_sandstone: pal.chiseled_sandstone,
            dark_oak_planks: pal.dark_oak_planks,
            dark_oak_log: pal.dark_oak_log,
            oak_log: pal.oak_log,
            snow_block: pal.snow_block,
            packed_ice: pal.packed_ice,
            chest: pal.chest,
            tnt: pal.tnt,
            mossy_cobblestone: pal.mossy_cobblestone,
            bedrock: pal.bedrock,
            lava: pal.lava,
            prismarine: pal.prismarine,
            prismarine_bricks: pal.prismarine_bricks,
            dark_prismarine: pal.dark_prismarine,
            sea_lantern: pal.sea_lantern,
            stone: pal.stone,
            deepslate: pal.deepslate,
            dirt: pal.dirt,
            spawner: pal.spawner,
            crying_obsidian: pal.crying_obsidian,
            orange_terracotta: pal.orange_terracotta,
            spruce_log: pal.spruce_log,
            sculk: pal.sculk,
            crafting_table: pal.crafting_table,
            furnace: pal.furnace,
            glass: pal.glass,
            gold_block: pal.gold_block,
        }
    }
}

impl Default for StructurePalette {
    fn default() -> Self {
        Self {
            air: 0,
            cobblestone: 33,
            stone_bricks: 34,
            obsidian: 35,
            oak_planks: 36,
            sandstone: 37,
            end_portal_frame: 38,
            sand: 39,
            chiseled_sandstone: 40,
            dark_oak_planks: 41,
            dark_oak_log: 42,
            oak_log: 43,
            snow_block: 44,
            packed_ice: 45,
            chest: 46,
            tnt: 47,
            mossy_cobblestone: 48,
            bedrock: 49,
            lava: 50,
            prismarine: 51,
            prismarine_bricks: 52,
            dark_prismarine: 53,
            sea_lantern: 54,
            // Fallback IDs distinct from every field above and from air;
            // only used when no provider resolved the palette.
            stone: 57,
            deepslate: 58,
            dirt: 59,
            spawner: 60,
            crying_obsidian: 61,
            orange_terracotta: 62,
            spruce_log: 63,
            sculk: 64,
            crafting_table: 65,
            furnace: 66,
            glass: 67,
            gold_block: 68,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StructureKind {
    RuinedPortal,
    Village,
    Mineshaft,
    DesertPyramid,
    JunglePyramid,
    PillagerOutpost,
    Stronghold,
    Shipwreck,
    OceanRuin,
    AbandonedCamp,
    Igloo,
    SwampHut,
    BuriedTreasure,
    OceanMonument,
    /// Woodland mansion (dark forest; large procedural shell).
    WoodlandMansion,
    /// Trail ruins (buried tower ruins, temperate biomes).
    TrailRuins,
    /// Trial chambers (underground; spawner stands in for trial spawner).
    TrialChambers,
    /// Ancient city (deep dark, deep underground).
    AncientCity,
    /// Beached shipwreck variant (beaches / stony shores / rivers).
    ShipwreckBeached,
    /// Cold ocean ruin (cold / frozen oceans).
    OceanRuinCold,
    /// Warm ocean ruin (warm / lukewarm / temperate oceans).
    OceanRuinWarm,
    /// Mesa (badlands) mineshaft variant of [`Self::Mineshaft`].
    MineshaftMesa,
}

/// Structures that have a whole-structure (or single-building) template in
/// the datapack and can be stamped today, each with its vanilla
/// `structure_set` grid (`spacing`/`separation` in chunks, `salt`).
///
/// Procedural kinds (pyramids, mineshafts, strongholds) have no templates
/// and are built block by block instead; jigsaw kinds beyond these need a
/// pool engine.
struct PlacementSet {
    kind: StructureKind,
    spacing: i32,
    separation: i32,
    salt: u64,
}

const PLACEMENT_SETS: &[PlacementSet] = &[
    PlacementSet {
        kind: StructureKind::RuinedPortal,
        spacing: 40,
        separation: 15,
        salt: 34222645,
    },
    PlacementSet {
        kind: StructureKind::Village,
        spacing: 34,
        separation: 8,
        salt: 10387312,
    },
    PlacementSet {
        kind: StructureKind::PillagerOutpost,
        spacing: 32,
        separation: 8,
        salt: 165745296,
    },
    PlacementSet {
        kind: StructureKind::Shipwreck,
        spacing: 24,
        separation: 4,
        salt: 165745295,
    },
    // Ocean ruins are two sets (cold / warm), split by origin ocean type.
    // Salts are documented approximations (spec §1 gives no numbers);
    // the warm set keeps the pre-split ocean-ruin salt.
    PlacementSet {
        kind: StructureKind::OceanRuinWarm,
        spacing: 20,
        separation: 8,
        salt: 14357621,
    },
    PlacementSet {
        kind: StructureKind::OceanRuinCold,
        spacing: 20,
        separation: 8,
        salt: 14357622,
    },
    PlacementSet {
        kind: StructureKind::ShipwreckBeached,
        spacing: 24,
        separation: 4,
        salt: 165745294,
    },
    PlacementSet {
        kind: StructureKind::AbandonedCamp,
        spacing: 37,
        separation: 8,
        salt: 91231127,
    },
    PlacementSet {
        kind: StructureKind::Igloo,
        spacing: 32,
        separation: 8,
        salt: 14357618,
    },
];

/// Procedural (non-template) structure sets with their vanilla grids.
/// Desert/jungle pyramids and swamp huts are built block by block;
/// buried treasures use spacing 1 with a frequency roll instead.
const PROCEDURAL_SETS: &[PlacementSet] = &[
    PlacementSet {
        kind: StructureKind::DesertPyramid,
        spacing: 32,
        separation: 8,
        salt: 14357617,
    },
    PlacementSet {
        kind: StructureKind::JunglePyramid,
        spacing: 32,
        separation: 8,
        salt: 14357619,
    },
    PlacementSet {
        kind: StructureKind::SwampHut,
        spacing: 32,
        separation: 8,
        salt: 14357620,
    },
    PlacementSet {
        kind: StructureKind::OceanMonument,
        spacing: 32,
        separation: 5,
        salt: 10387313,
    },
    // Documented approximations (spec §1 lists no spacing/salt for these):
    // mansion 80/20, trail ruins 32/8, trial chambers 81/41, ancient city
    // 80/20. All four are procedural code-built shells (see builders).
    PlacementSet {
        kind: StructureKind::WoodlandMansion,
        spacing: 80,
        separation: 20,
        salt: 10387319,
    },
    PlacementSet {
        kind: StructureKind::TrailRuins,
        spacing: 32,
        separation: 8,
        salt: 9429011,
    },
    PlacementSet {
        kind: StructureKind::TrialChambers,
        spacing: 81,
        separation: 41,
        salt: 94292212,
    },
    PlacementSet {
        kind: StructureKind::AncientCity,
        spacing: 80,
        separation: 20,
        salt: 94292213,
    },
];

impl StructureKind {
    /// Canonical `minecraft:` structure id used when a start is persisted in
    /// the chunk's `structures.starts` compound.
    ///
    /// One [`StructureKind`] can back several vanilla ids (e.g. village
    /// variants, ocean-ruin colours); persistence stores the canonical id and
    /// the exact variant is rebuilt from the start's chunk/biome, so this is
    /// a stable label, not a variant selector. Extension kinds use their
    /// RadByte id where vanilla has none.
    #[must_use]
    pub fn persisted_id(self) -> &'static str {
        match self {
            Self::RuinedPortal => "minecraft:ruined_portal",
            Self::Village => "minecraft:village_plains",
            Self::Mineshaft => "minecraft:mineshaft",
            Self::DesertPyramid => "minecraft:desert_pyramid",
            Self::JunglePyramid => "minecraft:jungle_pyramid",
            Self::PillagerOutpost => "minecraft:pillager_outpost",
            Self::Stronghold => "minecraft:stronghold",
            Self::Shipwreck => "minecraft:shipwreck",
            Self::OceanRuin => "minecraft:ocean_ruin_warm",
            Self::AbandonedCamp => "minecraft:campsite",
            Self::Igloo => "minecraft:igloo",
            Self::SwampHut => "minecraft:swamp_hut",
            Self::BuriedTreasure => "minecraft:buried_treasure",
            Self::OceanMonument => "minecraft:monument",
            Self::WoodlandMansion => "minecraft:mansion",
            Self::TrailRuins => "minecraft:trail_ruins",
            Self::TrialChambers => "minecraft:trial_chambers",
            Self::AncientCity => "minecraft:ancient_city",
            Self::ShipwreckBeached => "minecraft:shipwreck_beached",
            Self::OceanRuinCold => "minecraft:ocean_ruin_cold",
            Self::OceanRuinWarm => "minecraft:ocean_ruin_warm",
            Self::MineshaftMesa => "minecraft:mineshaft_mesa",
        }
    }

    /// Substring matched against `structure/*.nbt` template keys for this kind.
    #[must_use]
    pub fn template_keyword(self) -> &'static str {
        match self {
            Self::RuinedPortal => "ruined_portal",
            Self::Village => "village",
            Self::Mineshaft => "mineshaft",
            Self::DesertPyramid => "desert_pyramid",
            Self::JunglePyramid => "jungle_pyramid",
            Self::PillagerOutpost => "pillager_outpost",
            Self::Stronghold => "stronghold",
            Self::Shipwreck => "shipwreck",
            Self::OceanRuin => "underwater_ruin",
            Self::AbandonedCamp => "campsite",
            Self::Igloo => "igloo",
            Self::SwampHut => "swamp_hut",
            Self::BuriedTreasure => "buried_treasure",
            Self::OceanMonument => "ocean_monument",
            Self::WoodlandMansion => "woodland_mansion",
            Self::TrailRuins => "trail_ruins",
            Self::TrialChambers => "trial_chambers",
            Self::AncientCity => "ancient_city",
            Self::ShipwreckBeached => "shipwreck",
            Self::OceanRuinCold | Self::OceanRuinWarm => "underwater_ruin",
            Self::MineshaftMesa => "mineshaft_mesa",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoundingBox {
    pub min_x: i32,
    pub min_y: i32,
    pub min_z: i32,
    pub max_x: i32,
    pub max_y: i32,
    pub max_z: i32,
}

impl BoundingBox {
    /// Smallest box containing both inputs.
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        Self {
            min_x: self.min_x.min(other.min_x),
            min_y: self.min_y.min(other.min_y),
            min_z: self.min_z.min(other.min_z),
            max_x: self.max_x.max(other.max_x),
            max_y: self.max_y.max(other.max_y),
            max_z: self.max_z.max(other.max_z),
        }
    }

    /// Whether the two boxes share at least one block position.
    #[must_use]
    pub fn intersects(self, other: Self) -> bool {
        self.min_x <= other.max_x
            && self.max_x >= other.min_x
            && self.min_y <= other.max_y
            && self.max_y >= other.min_y
            && self.min_z <= other.max_z
            && self.max_z >= other.min_z
    }

    /// Whether `other` lies entirely inside this box.
    #[must_use]
    pub fn contains(self, other: Self) -> bool {
        self.min_x <= other.min_x
            && self.min_y <= other.min_y
            && self.min_z <= other.min_z
            && self.max_x >= other.max_x
            && self.max_y >= other.max_y
            && self.max_z >= other.max_z
    }

    /// Shifts the box by a world offset.
    #[must_use]
    pub fn translated(self, dx: i32, dy: i32, dz: i32) -> Self {
        Self {
            min_x: self.min_x.saturating_add(dx),
            min_y: self.min_y.saturating_add(dy),
            min_z: self.min_z.saturating_add(dz),
            max_x: self.max_x.saturating_add(dx),
            max_y: self.max_y.saturating_add(dy),
            max_z: self.max_z.saturating_add(dz),
        }
    }

    /// Whether the box overlaps chunk `(cx, cz)` in the horizontal plane
    /// (Y is ignored: start-layer piece boxes span the world vertically).
    #[must_use]
    pub fn intersects_chunk_xz(self, cx: i32, cz: i32) -> bool {
        let min_cx = cx * 16;
        let min_cz = cz * 16;
        self.min_x <= min_cx + 15
            && self.max_x >= min_cx
            && self.min_z <= min_cz + 15
            && self.max_z >= min_cz
    }
}

/// One structure start (WG-17: a start carries its assembled piece boxes).
#[derive(Debug, Clone)]
pub struct StructureStart {
    pub kind: StructureKind,
    pub chunk_x: i32,
    pub chunk_z: i32,
    /// Union of [`Self::pieces`], kept for callers that only need the
    /// overall envelope.
    pub bounds: BoundingBox,
    /// Bounding boxes of the assembled pieces. Reference resolution
    /// intersects these instead of a per-kind half-extent estimate.
    pub pieces: Vec<BoundingBox>,
}

impl StructureStart {
    /// Whether any assembled piece overlaps chunk `(cx, cz)`.
    #[must_use]
    pub fn intersects_chunk(&self, cx: i32, cz: i32) -> bool {
        self.pieces
            .iter()
            .any(|piece| piece.intersects_chunk_xz(cx, cz))
    }
}

/// Mixes the world seed with region coordinates and a per-purpose salt.
fn region_seed(seed: i64, rx: i32, rz: i32, salt: u64) -> u64 {
    (seed as u64)
        .wrapping_add((rx as i64 as u64).wrapping_mul(34_187_312_871))
        .wrapping_add((rz as i64 as u64).wrapping_mul(132_897_987_541))
        .wrapping_add(salt)
}

#[must_use]
pub fn region_structure_chunk(
    seed: i64,
    rx: i32,
    rz: i32,
    spacing: i32,
    separation: i32,
    salt: u64,
) -> (i32, i32) {
    let mut rng = Xoroshiro128PlusPlus::from_seed(region_seed(seed, rx, rz, salt) as i64);
    let range = (spacing - separation).max(1) as u32;
    let cx = rx * spacing + rng.next_int_bounded(range) as i32;
    let cz = rz * spacing + rng.next_int_bounded(range) as i32;
    (cx, cz)
}

/// Salt used to pick one template when several match the same kind.
const STRUCTURE_TEMPLATE_SALT: u64 = 0x5354_5255_4354_0002;
/// Salt used to draw the per-region template rotation and mirror.
const STRUCTURE_TRANSFORM_SALT: u64 = 0x5354_5255_4354_0003;
/// Salt used for the pillager-outpost frequency roll (legacy_type_1 ≈ 0.2).
const STRUCTURE_OUTPOST_FREQ_SALT: u64 = 0x5354_5255_4354_0004;

/// Village template folder for a bare biome name, if that biome can host a
/// village at all. Temperate biomes use the plains variant.
fn village_folder(bare: &str) -> Option<&'static str> {
    Some(match bare {
        "desert" => "desert",
        "savanna" => "savanna",
        "snowy_plains" | "snowy_taiga" => "snowy",
        "taiga" | "old_growth_pine_taiga" | "old_growth_spruce_taiga" => "taiga",
        "plains"
        | "sunflower_plains"
        | "meadow"
        | "forest"
        | "flower_forest"
        | "birch_forest"
        | "dark_forest"
        | "dappled_forest"
        | "old_growth_birch_forest"
        | "cherry_grove"
        | "grove"
        | "windswept_forest"
        | "pale_garden" => "plains",
        _ => return None,
    })
}

/// Whether `kind` may generate in the bare biome `bare` (statistical gates
/// approximating the vanilla `has_structure/*` biome tags).
fn structure_biome_allowed(kind: StructureKind, bare: &str) -> bool {
    match kind {
        StructureKind::RuinedPortal => true,
        StructureKind::Village => village_folder(bare).is_some(),
        StructureKind::PillagerOutpost => {
            !(bare.contains("ocean")
                || bare == "river"
                || bare == "beach"
                || bare == "stony_shore"
                || bare.contains("deep_dark")
                || bare.contains("dripstone")
                || bare == "lush_caves"
                || bare == "mushroom_fields")
        }
        // Submerged shipwrecks: open ocean and rivers. Beaches belong to
        // the beached variant set below.
        StructureKind::Shipwreck => bare.contains("ocean") || bare == "river",
        StructureKind::ShipwreckBeached => {
            matches!(bare, "beach" | "stony_shore" | "river")
        }
        // Legacy pre-split kind: allowed wherever the split kinds are, but
        // has no placement set of its own any more.
        StructureKind::OceanRuin => bare.contains("ocean"),
        StructureKind::OceanRuinCold => matches!(
            bare,
            "cold_ocean" | "frozen_ocean" | "deep_cold_ocean" | "deep_frozen_ocean"
        ),
        StructureKind::OceanRuinWarm => matches!(
            bare,
            "warm_ocean" | "lukewarm_ocean" | "deep_lukewarm_ocean" | "ocean" | "deep_ocean"
        ),
        StructureKind::Igloo => matches!(
            bare,
            "snowy_plains"
                | "icy_spikes"
                | "snowy_taiga"
                | "grove"
                | "snowy_slopes"
                | "jagged_peaks"
                | "frozen_peaks"
        ),
        StructureKind::DesertPyramid => bare == "desert",
        StructureKind::JunglePyramid => {
            matches!(bare, "jungle" | "sparse_jungle" | "bamboo_jungle")
        }
        StructureKind::SwampHut => matches!(bare, "swamp" | "mangrove_swamp"),
        StructureKind::WoodlandMansion => matches!(bare, "dark_forest"),
        StructureKind::TrailRuins => matches!(
            bare,
            "plains"
                | "sunflower_plains"
                | "meadow"
                | "forest"
                | "flower_forest"
                | "birch_forest"
                | "dark_forest"
                | "taiga"
                | "old_growth_pine_taiga"
                | "old_growth_spruce_taiga"
                | "snowy_taiga"
                | "swamp"
                | "mangrove_swamp"
                | "jungle"
                | "sparse_jungle"
        ),
        // Trial chambers spawn underground across most overworld biomes;
        // ocean/river/deep-dark origins are excluded (documented approx).
        StructureKind::TrialChambers => {
            !(bare.contains("ocean")
                || bare == "river"
                || bare == "deep_dark"
                || bare == "lush_caves"
                || bare == "dripstone_caves")
        }
        StructureKind::AncientCity => bare == "deep_dark",
        StructureKind::MineshaftMesa => {
            matches!(bare, "badlands" | "eroded_badlands" | "wooded_badlands")
        }
        StructureKind::BuriedTreasure => matches!(bare, "beach" | "stony_shore"),
        // Vanilla gate: the `has_structure/ocean_monument` biome tag
        // (`#is_deep_ocean`); the surrounding-biome tag is not modelled.
        StructureKind::OceanMonument => matches!(
            bare,
            "deep_ocean" | "deep_cold_ocean" | "deep_frozen_ocean" | "deep_lukewarm_ocean"
        ),
        StructureKind::AbandonedCamp => matches!(
            bare,
            "bamboo_jungle"
                | "birch_forest"
                | "cherry_grove"
                | "dappled_forest"
                | "flower_forest"
                | "forest"
                | "meadow"
                | "old_growth_birch_forest"
                | "old_growth_pine_taiga"
                | "old_growth_spruce_taiga"
                | "pale_garden"
                | "savanna"
                | "snowy_taiga"
                | "sparse_jungle"
                | "swamp"
                | "taiga"
                | "windswept_forest"
                | "wooded_badlands"
        ),
        _ => false,
    }
}

/// Bare-biome check shared by the mesa mineshaft placement roll.
fn is_badlands_bare(bare: &str) -> bool {
    matches!(bare, "badlands" | "eroded_badlands" | "wooded_badlands")
}

/// Ruined-portal variant for a bare biome name, matching the vanilla
/// variant pools (standard / desert / jungle / mountain / ocean / swamp).
fn ruined_portal_variant(bare: &str) -> &'static str {
    match bare {
        "desert" => "desert",
        "jungle" | "sparse_jungle" | "bamboo_jungle" => "jungle",
        "swamp" | "mangrove_swamp" => "swamp",
        b if b.contains("ocean") || b == "river" || b == "beach" || b == "stony_shore" => "ocean",
        b if b.contains("peak")
            || b.contains("slope")
            || b.contains("windswept")
            || b == "stony_shore"
            || b.contains("badland") =>
        {
            "mountain"
        }
        _ => "standard",
    }
}

/// Grid placement parameters for `kind`, if it belongs to a random-spread
/// structure set (template or procedural). Spacing-1 kinds (buried
/// treasure, mineshafts), the stronghold ring, and legacy alias kinds
/// return `None`.
#[must_use]
pub fn placement_for(kind: StructureKind) -> Option<(i32, i32, u64, bool)> {
    let find = |set: &PlacementSet| (set.spacing, set.separation, set.salt, false);
    if let Some(set) = PLACEMENT_SETS.iter().find(|s| s.kind == kind) {
        return Some(find(set));
    }
    PROCEDURAL_SETS
        .iter()
        .find(|s| s.kind == kind)
        .map(|set| (set.spacing, set.separation, set.salt, true))
}

/// Half-extent (blocks) of the structure's bounding box around its origin
/// centre, for the kinds built procedurally or stamped from templates of
/// known size. Drives both [`StructureStart::bounds`] and the
/// reference/rebuild radius, so large structures use a data-driven window
/// instead of the old fixed ±1/±2 chunk scan. Template kinds whose real
/// template is larger than this estimate still stamp correctly inside the
/// start chunk; neighbour chunks beyond the window simply will not
/// rebuild the spill (documented approximation, bounded by construction).
#[must_use]
pub fn structure_half_extent_blocks(kind: StructureKind) -> i32 {
    match kind {
        StructureKind::OceanMonument => 28,
        StructureKind::WoodlandMansion => 20,
        StructureKind::AncientCity => 24,
        StructureKind::TrialChambers => 20,
        StructureKind::Village => 34,
        StructureKind::TrailRuins => 12,
        StructureKind::DesertPyramid => 11,
        StructureKind::OceanRuinCold | StructureKind::OceanRuinWarm => 16,
        StructureKind::Shipwreck | StructureKind::ShipwreckBeached => 14,
        StructureKind::RuinedPortal => 10,
        StructureKind::Stronghold => 12,
        _ => 8,
    }
}

/// Maximum horizontal extent (half-x, half-z) of the assembled pieces for
/// `kind`, used only to bound the reference scan. The decisive reference
/// test is [`StructureStart::intersects_chunk`] against the piece boxes.
#[must_use]
fn structure_piece_extent_blocks(kind: StructureKind) -> (i32, i32) {
    match kind {
        StructureKind::Village => (VILLAGE_HOUSE_HALF_X + 18, VILLAGE_HOUSE_HALF_Z + 22),
        StructureKind::OceanMonument => (28, 28),
        StructureKind::WoodlandMansion => (17, 13),
        StructureKind::AncientCity => (20, 16),
        StructureKind::TrialChambers => (16, 18),
        StructureKind::Stronghold => (6, 11),
        StructureKind::TrailRuins => (9, 7),
        StructureKind::DesertPyramid => (10, 10),
        StructureKind::JunglePyramid => (6, 6),
        StructureKind::SwampHut => (3, 3),
        StructureKind::Mineshaft | StructureKind::MineshaftMesa => (16, 16),
        StructureKind::BuriedTreasure => (2, 2),
        StructureKind::OceanRuin | StructureKind::OceanRuinCold | StructureKind::OceanRuinWarm => {
            (6, 5)
        }
        StructureKind::Shipwreck | StructureKind::ShipwreckBeached => (6, 2),
        StructureKind::RuinedPortal => (3, 2),
        StructureKind::PillagerOutpost => (3, 3),
        _ => {
            let half = structure_half_extent_blocks(kind);
            (half, half)
        }
    }
}

/// Chunk distance from a start chunk within which a chunk may intersect
/// the start's assembled piece boxes (origin sits at the start chunk's
/// centre). A conservative bound: actual references are filtered with
/// [`StructureStart::intersects_chunk`].
#[must_use]
pub fn structure_reach_chunks(kind: StructureKind) -> i32 {
    // The near edge of chunk `r` away sits `r*16 - 8` blocks from the
    // origin centre (the origin is the start chunk's centre block), so
    // chunk `r` can intersect the footprint iff `r*16 - 8 <= extent`.
    let (ex, ez) = structure_piece_extent_blocks(kind);
    ((ex.max(ez) + 8) / 16).max(1)
}

/// How one vanilla structure id is covered (W2 ledger: no silent skip).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StructureCoverage {
    /// Generated by a [`StructureKind`] in this module.
    Generated(StructureKind),
    /// Generated by another RadByte worldgen module.
    GeneratedElsewhere(&'static str),
    /// Checked-in deferred entry with the reason it is not generated.
    Deferred(&'static str),
    /// RadByte-specific structure set (template packs), not a vanilla id.
    Extension(StructureKind, &'static str),
}

/// Coverage ledger for the 26.3 structure ids this module is responsible
/// for. Every id is listed exactly once and every kind that can start in
/// the Overworld appears here (asserted by tests).
pub const STRUCTURE_COVERAGE: &[(&str, StructureCoverage)] = &[
    (
        "minecraft:ancient_city",
        StructureCoverage::Generated(StructureKind::AncientCity),
    ),
    (
        "minecraft:buried_treasure",
        StructureCoverage::Generated(StructureKind::BuriedTreasure),
    ),
    (
        "minecraft:desert_pyramid",
        StructureCoverage::Generated(StructureKind::DesertPyramid),
    ),
    (
        "minecraft:igloo",
        StructureCoverage::Generated(StructureKind::Igloo),
    ),
    (
        "minecraft:jungle_pyramid",
        StructureCoverage::Generated(StructureKind::JunglePyramid),
    ),
    (
        "minecraft:mansion",
        StructureCoverage::Generated(StructureKind::WoodlandMansion),
    ),
    (
        "minecraft:mineshaft",
        StructureCoverage::Generated(StructureKind::Mineshaft),
    ),
    (
        "minecraft:mineshaft_mesa",
        StructureCoverage::Generated(StructureKind::MineshaftMesa),
    ),
    (
        "minecraft:monument",
        StructureCoverage::Generated(StructureKind::OceanMonument),
    ),
    (
        "minecraft:ocean_ruin_cold",
        StructureCoverage::Generated(StructureKind::OceanRuinCold),
    ),
    (
        "minecraft:ocean_ruin_warm",
        StructureCoverage::Generated(StructureKind::OceanRuinWarm),
    ),
    (
        "minecraft:pillager_outpost",
        StructureCoverage::Generated(StructureKind::PillagerOutpost),
    ),
    (
        "minecraft:ruined_portal",
        StructureCoverage::Generated(StructureKind::RuinedPortal),
    ),
    (
        "minecraft:ruined_portal_desert",
        StructureCoverage::Generated(StructureKind::RuinedPortal),
    ),
    (
        "minecraft:ruined_portal_jungle",
        StructureCoverage::Generated(StructureKind::RuinedPortal),
    ),
    (
        "minecraft:ruined_portal_mountain",
        StructureCoverage::Generated(StructureKind::RuinedPortal),
    ),
    (
        "minecraft:ruined_portal_ocean",
        StructureCoverage::Generated(StructureKind::RuinedPortal),
    ),
    (
        "minecraft:ruined_portal_swamp",
        StructureCoverage::Generated(StructureKind::RuinedPortal),
    ),
    (
        "minecraft:shipwreck",
        StructureCoverage::Generated(StructureKind::Shipwreck),
    ),
    (
        "minecraft:shipwreck_beached",
        StructureCoverage::Generated(StructureKind::ShipwreckBeached),
    ),
    (
        "minecraft:stronghold",
        StructureCoverage::Generated(StructureKind::Stronghold),
    ),
    (
        "minecraft:swamp_hut",
        StructureCoverage::Generated(StructureKind::SwampHut),
    ),
    (
        "minecraft:trail_ruins",
        StructureCoverage::Generated(StructureKind::TrailRuins),
    ),
    (
        "minecraft:trial_chambers",
        StructureCoverage::Generated(StructureKind::TrialChambers),
    ),
    (
        "minecraft:village_desert",
        StructureCoverage::Generated(StructureKind::Village),
    ),
    (
        "minecraft:village_plains",
        StructureCoverage::Generated(StructureKind::Village),
    ),
    (
        "minecraft:village_savanna",
        StructureCoverage::Generated(StructureKind::Village),
    ),
    (
        "minecraft:village_snowy",
        StructureCoverage::Generated(StructureKind::Village),
    ),
    (
        "minecraft:village_taiga",
        StructureCoverage::Generated(StructureKind::Village),
    ),
    (
        "minecraft:nether_fossil",
        StructureCoverage::GeneratedElsewhere("vanilla/nether.rs"),
    ),
    (
        "minecraft:fortress",
        StructureCoverage::GeneratedElsewhere("vanilla/nether.rs"),
    ),
    (
        "minecraft:bastion_remnant",
        StructureCoverage::GeneratedElsewhere("vanilla/nether.rs"),
    ),
    (
        "minecraft:ruined_portal_nether",
        StructureCoverage::GeneratedElsewhere("vanilla/nether.rs"),
    ),
    (
        "minecraft:end_city",
        StructureCoverage::GeneratedElsewhere("vanilla/end.rs"),
    ),
    (
        "minecraft:campsite",
        StructureCoverage::Extension(
            StructureKind::AbandonedCamp,
            "RadByte template structure set",
        ),
    ),
];

/// Every [`StructureKind`] that can start in the Overworld: the grid sets,
/// the stronghold ring, and the spacing-1 frequency sets.
#[must_use]
pub fn overworld_structure_kinds() -> Vec<StructureKind> {
    let mut kinds: Vec<StructureKind> = GRID_KINDS.to_vec();
    kinds.extend([
        StructureKind::Stronghold,
        StructureKind::BuriedTreasure,
        StructureKind::Mineshaft,
        StructureKind::MineshaftMesa,
    ]);
    kinds
}

/// A piece box centred on the start origin, spanning the world vertically
/// (Y is resolved at placement from the height sampler, so start-layer
/// piece boxes are horizontal envelopes).
fn xz_piece_box(centre_x: i32, centre_z: i32, half_x: i32, half_z: i32) -> BoundingBox {
    BoundingBox {
        min_x: centre_x - half_x,
        min_y: MIN_WORLD_Y,
        min_z: centre_z - half_z,
        max_x: centre_x + half_x,
        max_y: MAX_WORLD_Y_MINUS_1,
        max_z: centre_z + half_z,
    }
}

/// Assembled piece boxes (relative to the start origin) for `kind`. Temple
/// kinds are one box matching the procedural builder; villages are the well
/// plus the jigsaw-lite building slots (and their union, so a jigsaw
/// assembly constrained to the union is always referenced).
fn relative_piece_boxes(kind: StructureKind, seed: i64, rx: i32, rz: i32) -> Vec<BoundingBox> {
    let single = |hx: i32, hz: i32| vec![xz_piece_box(0, 0, hx, hz)];
    match kind {
        StructureKind::Village => {
            let mut boxes = vec![xz_piece_box(0, 0, 2, 2)];
            for building in village_layout(seed, rx, rz) {
                boxes.push(xz_piece_box(
                    building.offset_x,
                    building.offset_z,
                    VILLAGE_HOUSE_HALF_X,
                    VILLAGE_HOUSE_HALF_Z,
                ));
            }
            let union = boxes
                .iter()
                .copied()
                .reduce(BoundingBox::union)
                .expect("village always has a well piece");
            boxes.push(union);
            boxes
        }
        StructureKind::OceanMonument => single(28, 28),
        StructureKind::WoodlandMansion => single(17, 13),
        StructureKind::AncientCity => single(20, 16),
        // The hall plus the south corridor stub (z 13..=18).
        StructureKind::TrialChambers => vec![BoundingBox {
            min_x: -16,
            min_y: MIN_WORLD_Y,
            min_z: -12,
            max_x: 16,
            max_y: MAX_WORLD_Y_MINUS_1,
            max_z: 18,
        }],
        StructureKind::Stronghold => vec![BoundingBox {
            min_x: -6,
            min_y: MIN_WORLD_Y,
            min_z: -5,
            max_x: 6,
            max_y: MAX_WORLD_Y_MINUS_1,
            max_z: 11,
        }],
        StructureKind::TrailRuins => single(9, 7),
        StructureKind::DesertPyramid => single(10, 10),
        StructureKind::JunglePyramid => single(6, 6),
        StructureKind::SwampHut => single(3, 3),
        StructureKind::Mineshaft | StructureKind::MineshaftMesa => single(16, 16),
        StructureKind::BuriedTreasure => single(2, 2),
        StructureKind::OceanRuin | StructureKind::OceanRuinCold | StructureKind::OceanRuinWarm => {
            single(6, 5)
        }
        StructureKind::Shipwreck | StructureKind::ShipwreckBeached => single(6, 2),
        StructureKind::RuinedPortal => single(3, 2),
        StructureKind::PillagerOutpost => single(3, 3),
        _ => {
            let (hx, hz) = structure_piece_extent_blocks(kind);
            single(hx, hz)
        }
    }
}

/// Absolute piece boxes for a start at chunk `(scx, scz)`.
fn start_pieces(
    kind: StructureKind,
    seed: i64,
    rx: i32,
    rz: i32,
    scx: i32,
    scz: i32,
) -> Vec<BoundingBox> {
    let (ox, oz) = (scx * 16 + 8, scz * 16 + 8);
    relative_piece_boxes(kind, seed, rx, rz)
        .into_iter()
        .map(|piece| piece.translated(ox, 0, oz))
        .collect()
}

/// Salt for the village multi-building assembly draw.
const STRUCTURE_VILLAGE_ASSEMBLY_SALT: u64 = 0x5354_5255_4354_0010;
/// Frequency of the spacing-1 buried-treasure set.
const BURIED_TREASURE_FREQUENCY: f64 = 0.01;
/// Frequency of the spacing-1 mineshaft set (per chunk, both variants).
const MINESHAFT_FREQUENCY: f64 = 0.004;

/// Whether the mineshaft frequency roll passes for chunk `(cx, cz)`.
/// Factored out so start determination and placement share one draw.
fn mineshaft_roll_passes(seed: i64, cx: i32, cz: i32) -> bool {
    let mut rng =
        Xoroshiro128PlusPlus::from_seed(region_seed(seed, cx, cz, STRUCTURE_MINESHAFT_SALT) as i64);
    rng.next_double() < MINESHAFT_FREQUENCY
}

/// Whether the buried-treasure frequency roll passes for chunk `(cx, cz)`.
fn treasure_roll_passes(seed: i64, cx: i32, cz: i32) -> bool {
    let mut rng =
        Xoroshiro128PlusPlus::from_seed(region_seed(seed, cx, cz, STRUCTURE_TREASURE_SALT) as i64);
    rng.next_double() < BURIED_TREASURE_FREQUENCY
}

/// Sorted keys of the village house templates for `bare`'s variant
/// folder (BTreeMap order, deterministic).
fn village_house_template_keys<'a>(
    templates: &'a BTreeMap<String, ResolvedStructureTemplate>,
    bare: &str,
) -> Vec<&'a String> {
    let Some(folder) = village_folder(bare) else {
        return Vec::new();
    };
    let prefix = format!("village/{folder}/houses/");
    templates
        .keys()
        .filter(|key| key.contains(&prefix))
        .collect()
}

/// Picks a template for `kind` in `biome_name`, deterministically varying
/// between matches by region.
///
/// Village pools are restricted to the biome variant's house templates and
/// pillager outposts to whole watchtowers; shipwrecks to complete hulls and
/// ocean ruins to the big ruin templates. Unfiltered kinds match on their
/// [`StructureKind::template_keyword`].
fn template_for_kind<'a>(
    templates: &'a BTreeMap<String, ResolvedStructureTemplate>,
    kind: StructureKind,
    biome_name: &str,
    seed: i64,
    rx: i32,
    rz: i32,
) -> Option<&'a ResolvedStructureTemplate> {
    let bare = biome_name.strip_prefix("minecraft:").unwrap_or(biome_name);
    let village_prefix;
    let matches: Vec<&String> = match kind {
        StructureKind::Village => {
            village_prefix = format!("village/{}/houses/", village_folder(bare)?);
            templates
                .keys()
                .filter(|key| key.contains(&village_prefix))
                .collect()
        }
        StructureKind::PillagerOutpost => templates
            .keys()
            .filter(|key| key.contains("watchtower"))
            .collect(),
        StructureKind::Igloo => templates
            .keys()
            .filter(|key| key.as_str() == "igloo/bottom")
            .collect(),
        StructureKind::Shipwreck => templates
            .keys()
            .filter(|key| key.contains("shipwreck") && key.contains("full"))
            .collect(),
        StructureKind::ShipwreckBeached => {
            // Prefer beached-specific templates when the datapack has
            // them; fall back to full hulls (buried by the placer).
            let beached: Vec<&String> = templates
                .keys()
                .filter(|key| key.contains("shipwreck") && key.contains("beached"))
                .collect();
            if beached.is_empty() {
                templates
                    .keys()
                    .filter(|key| key.contains("shipwreck") && key.contains("full"))
                    .collect()
            } else {
                beached
            }
        }
        StructureKind::OceanRuin | StructureKind::OceanRuinWarm => templates
            .keys()
            .filter(|key| key.contains("underwater_ruin/big_"))
            .collect(),
        StructureKind::OceanRuinCold => {
            let cold: Vec<&String> = templates
                .keys()
                .filter(|key| key.contains("underwater_ruin") && key.contains("cold"))
                .collect();
            if cold.is_empty() {
                templates
                    .keys()
                    .filter(|key| key.contains("underwater_ruin/big_"))
                    .collect()
            } else {
                cold
            }
        }
        StructureKind::RuinedPortal => {
            // Prefer the origin biome's variant pool when present.
            let variant = ruined_portal_variant(bare);
            let preferred: Vec<&String> = templates
                .keys()
                .filter(|key| {
                    key.contains("ruined_portal")
                        && (key.contains(&format!("_{variant}"))
                            || key.contains(&format!("/{variant}")))
                })
                .collect();
            if preferred.is_empty() {
                templates
                    .keys()
                    .filter(|key| key.contains("ruined_portal"))
                    .collect()
            } else {
                preferred
            }
        }
        _ => {
            let keyword = kind.template_keyword();
            templates
                .keys()
                .filter(|key| key.contains(keyword))
                .collect()
        }
    };
    if matches.is_empty() {
        return None;
    }
    let index =
        (region_seed(seed, rx, rz, STRUCTURE_TEMPLATE_SALT) % matches.len() as u64) as usize;
    templates.get(matches[index])
}

/// Deterministically chooses the template rotation and mirror for region `(rx, rz)`.
///
/// Uses its own salt so adding transforms never disturbs structure positions,
/// kinds, or template choices.
fn structure_transform_at(seed: i64, rx: i32, rz: i32) -> (Rotation, Mirror) {
    let mut rng =
        Xoroshiro128PlusPlus::from_seed(region_seed(seed, rx, rz, STRUCTURE_TRANSFORM_SALT) as i64);
    let rotation = Rotation::ALL[rng.next_int_bounded(Rotation::ALL.len() as u32) as usize];
    let mirror = Mirror::ALL[rng.next_int_bounded(Mirror::ALL.len() as u32) as usize];
    (rotation, mirror)
}

type StrongholdRingCache =
    std::sync::Mutex<Option<(i64, Vec<(i32, i32)>, std::collections::BTreeSet<(i32, i32)>)>>;

fn stronghold_ring_cache() -> &'static StrongholdRingCache {
    static CACHE: std::sync::OnceLock<StrongholdRingCache> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(None))
}

/// Stronghold ring chunks for `seed`, memoized in a single-entry cache
/// (placement asks for the ring on every generated chunk; the trig+RNG
/// derivation is seed-fixed for a world's lifetime).
#[must_use]
pub fn stronghold_chunks(seed: i64) -> Vec<(i32, i32)> {
    let cache = stronghold_ring_cache();
    if let Ok(guard) = cache.lock()
        && let Some((cached_seed, chunks, _)) = &*guard
        && *cached_seed == seed
    {
        return chunks.clone();
    }
    let computed = stronghold_chunks_uncached(seed);
    let index: std::collections::BTreeSet<(i32, i32)> = computed.iter().copied().collect();
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((seed, computed.clone(), index));
    }
    computed
}

/// Whether `(cx, cz)` is a stronghold ring-start chunk for `seed`.
///
/// O(log 128) set lookup against the cached ring index — replaces the old
/// per-chunk linear scan of all 128 ring chunks on the generation hot
/// path (spec §5 rule 1). Neighbour queries check the 3×3 neighbourhood.
#[must_use]
pub fn stronghold_start_at(seed: i64, cx: i32, cz: i32) -> bool {
    let cache = stronghold_ring_cache();
    if let Ok(guard) = cache.lock()
        && let Some((cached_seed, _, index)) = &*guard
        && *cached_seed == seed
    {
        return index.contains(&(cx, cz));
    }
    // Cold path: derive via the public ring (which also warms the cache).
    stronghold_chunks(seed).contains(&(cx, cz))
}

fn stronghold_chunks_uncached(seed: i64) -> Vec<(i32, i32)> {
    let mut rng = Xoroshiro128PlusPlus::from_seed(seed);
    let mut out = Vec::with_capacity(128);
    let ring_counts = [3, 6, 10, 15, 21, 28, 36, 9];
    for (ring_idx, &count) in ring_counts.iter().enumerate() {
        let base_dist = 1408.0 + (ring_idx as f64) * 1536.0;
        let mut angle = rng.next_double() * std::f64::consts::TAU;
        for _ in 0..count {
            let dist = base_dist + (rng.next_double() - 0.5) * 256.0;
            let cx = ((dist * angle.cos()) / 16.0).round() as i32;
            let cz = ((dist * angle.sin()) / 16.0).round() as i32;
            out.push((cx, cz));
            angle += std::f64::consts::TAU / f64::from(count);
        }
    }
    out
}

/// Internal start record carrying the grid region, so placement can
/// reproduce per-region draws (template choice, transforms) exactly.
#[derive(Debug, Clone)]
struct CandidateStart {
    start: StructureStart,
    region_x: i32,
    region_z: i32,
}

/// Pure start determination: does `kind` start at chunk `(chunk_x,
/// chunk_z)` for `seed`, given the biome at the structure origin
/// (chunk-independent, sampled by the caller)?
///
/// This is the *starts* layer (spec §3.1 step 1): a pure function of
/// `(seed, kind, chunk coords, origin biome)` consuming only
/// [`region_structure_chunk`] / frequency rolls / the stronghold ring.
/// Reference resolution ([`structure_references_for_chunk`]) and block
/// stamping ([`place_structures_in_chunk_with_templates`]) consume it;
/// no placement decision is made anywhere else.
#[must_use]
pub fn structure_start_for_chunk(
    kind: StructureKind,
    seed: i64,
    chunk_x: i32,
    chunk_z: i32,
    origin_biome: &str,
) -> Option<StructureStart> {
    candidate_for(kind, seed, chunk_x, chunk_z, origin_biome).map(|c| c.start)
}

fn candidate_for(
    kind: StructureKind,
    seed: i64,
    chunk_x: i32,
    chunk_z: i32,
    origin_biome: &str,
) -> Option<CandidateStart> {
    let bare = origin_biome
        .strip_prefix("minecraft:")
        .unwrap_or(origin_biome);
    let make = |kind: StructureKind, region_x: i32, region_z: i32| {
        let pieces = start_pieces(kind, seed, region_x, region_z, chunk_x, chunk_z);
        let bounds = pieces
            .iter()
            .copied()
            .reduce(BoundingBox::union)
            .expect("every start has at least one piece");
        CandidateStart {
            start: StructureStart {
                kind,
                chunk_x,
                chunk_z,
                bounds,
                pieces,
            },
            region_x,
            region_z,
        }
    };
    match kind {
        StructureKind::Stronghold => {
            if stronghold_start_at(seed, chunk_x, chunk_z) {
                Some(make(kind, chunk_x, chunk_z))
            } else {
                None
            }
        }
        StructureKind::BuriedTreasure => {
            if structure_biome_allowed(kind, bare) && treasure_roll_passes(seed, chunk_x, chunk_z) {
                Some(make(kind, chunk_x, chunk_z))
            } else {
                None
            }
        }
        StructureKind::Mineshaft | StructureKind::MineshaftMesa => {
            // One spacing-1 roll; the mesa variant is the same shaft
            // restyled when the origin biome is badlands family.
            if !mineshaft_roll_passes(seed, chunk_x, chunk_z) {
                return None;
            }
            let resolved = if is_badlands_bare(bare) {
                StructureKind::MineshaftMesa
            } else {
                StructureKind::Mineshaft
            };
            if kind == StructureKind::MineshaftMesa && resolved != kind {
                return None;
            }
            if kind == StructureKind::Mineshaft && resolved != kind {
                return None;
            }
            Some(make(resolved, chunk_x, chunk_z))
        }
        _ => {
            let (spacing, separation, salt, _) = placement_for(kind)?;
            if !structure_biome_allowed(kind, bare) {
                return None;
            }
            let (rx, rz) = (chunk_x.div_euclid(spacing), chunk_z.div_euclid(spacing));
            if region_structure_chunk(seed, rx, rz, spacing, separation, salt) != (chunk_x, chunk_z)
            {
                return None;
            }
            if kind == StructureKind::PillagerOutpost {
                let mut rng = Xoroshiro128PlusPlus::from_seed(region_seed(
                    seed,
                    rx,
                    rz,
                    STRUCTURE_OUTPOST_FREQ_SALT,
                ) as i64);
                if rng.next_double() >= 0.2 {
                    return None;
                }
            }
            Some(make(kind, rx, rz))
        }
    }
}

/// All grid kinds whose starts are resolved by the references scan.
const GRID_KINDS: &[StructureKind] = &[
    StructureKind::RuinedPortal,
    StructureKind::Village,
    StructureKind::PillagerOutpost,
    StructureKind::Shipwreck,
    StructureKind::ShipwreckBeached,
    StructureKind::OceanRuinWarm,
    StructureKind::OceanRuinCold,
    StructureKind::AbandonedCamp,
    StructureKind::Igloo,
    StructureKind::DesertPyramid,
    StructureKind::JunglePyramid,
    StructureKind::SwampHut,
    StructureKind::OceanMonument,
    StructureKind::WoodlandMansion,
    StructureKind::TrailRuins,
    StructureKind::TrialChambers,
    StructureKind::AncientCity,
];

/// Reference resolution (spec §3.1 step 2) for chunk `(cx, cz)`: every
/// start whose bounding box may touch this chunk. Grid starts are found
/// by scanning the regions within each kind's reach (region radius 1 for
/// every current set, since all spacings exceed the reach), checking the
/// pure [`structure_start_for_chunk`] decision at each candidate chunk,
/// plus the stronghold 3×3 ring neighbourhood and the chunk's own
/// spacing-1 starts. `biome_at` is sampled only at candidate origins, so
/// the result is generation-order independent.
///
/// Returns the starts and the number of candidate chunks examined
/// (deterministic perf counter, spec §5: bounded by
/// `9 × GRID_KINDS.len() + O(1)` regardless of world position).
#[must_use]
pub fn structure_starts_with_count(
    seed: i64,
    cx: i32,
    cz: i32,
    biome_at: &dyn Fn(i32, i32) -> &'static str,
) -> (Vec<StructureStart>, usize) {
    let (candidates, examined) = structure_candidates_with_count(seed, cx, cz, biome_at);
    (candidates.into_iter().map(|c| c.start).collect(), examined)
}

/// Starts referencing chunk `(cx, cz)` (see
/// [`structure_starts_with_count`]).
#[must_use]
pub fn structure_references_for_chunk(
    seed: i64,
    cx: i32,
    cz: i32,
    biome_at: &dyn Fn(i32, i32) -> &'static str,
) -> Vec<StructureStart> {
    structure_starts_with_count(seed, cx, cz, biome_at).0
}

fn structure_candidates_with_count(
    seed: i64,
    cx: i32,
    cz: i32,
    biome_at: &dyn Fn(i32, i32) -> &'static str,
) -> (Vec<CandidateStart>, usize) {
    let mut examined = 0usize;
    let mut out: Vec<CandidateStart> = Vec::new();
    for &kind in GRID_KINDS {
        let Some((spacing, separation, salt, _)) = placement_for(kind) else {
            continue;
        };
        let reach = structure_reach_chunks(kind);
        let rx0 = cx.div_euclid(spacing);
        let rz0 = cz.div_euclid(spacing);
        // Region radius 1 suffices while reach < spacing; keep the scan
        // bounded by the reach/spacing ratio for future large kinds.
        let region_radius = reach.div_euclid(spacing) + 1;
        for drx in -region_radius..=region_radius {
            for drz in -region_radius..=region_radius {
                let (rx, rz) = (rx0 + drx, rz0 + drz);
                examined += 1;
                let (scx, scz) = region_structure_chunk(seed, rx, rz, spacing, separation, salt);
                if (scx - cx).abs() > reach || (scz - cz).abs() > reach {
                    continue;
                }
                let biome = biome_at(scx * 16 + 8, scz * 16 + 8);
                if let Some(candidate) = candidate_for(kind, seed, scx, scz, biome)
                    && candidate.start.intersects_chunk(cx, cz)
                    && !out.iter().any(|c: &CandidateStart| {
                        c.start.kind == candidate.start.kind
                            && c.start.chunk_x == candidate.start.chunk_x
                            && c.start.chunk_z == candidate.start.chunk_z
                    })
                {
                    out.push(candidate);
                }
            }
        }
    }
    // Stronghold: 3×3 ring-index neighbourhood (portal room reach 1).
    for dx in -1..=1i32 {
        for dz in -1..=1i32 {
            examined += 1;
            if let Some(candidate) =
                candidate_for(StructureKind::Stronghold, seed, cx + dx, cz + dz, "")
                && candidate.start.intersects_chunk(cx, cz)
            {
                out.push(candidate);
            }
        }
    }
    // Spacing-1 kinds start only in their own chunk.
    for kind in [
        StructureKind::BuriedTreasure,
        StructureKind::Mineshaft,
        StructureKind::MineshaftMesa,
    ] {
        examined += 1;
        let biome = biome_at(cx * 16 + 8, cz * 16 + 8);
        if let Some(candidate) = candidate_for(kind, seed, cx, cz, biome)
            && candidate.start.intersects_chunk(cx, cz)
            && !out.iter().any(|c| c.start.kind == candidate.start.kind)
        {
            out.push(candidate);
        }
    }
    (out, examined)
}

/// A structure-template entity (`entities` list of a vanilla template):
/// entity type, template-local position and rotation.
#[derive(Debug, Clone, PartialEq)]
pub struct TemplateEntity {
    /// Entity type id, e.g. `minecraft:villager`.
    pub entity_type: String,
    /// Template-local position in blocks (fractional, like vanilla).
    pub position: [f64; 3],
    /// `[yaw, pitch]` in degrees.
    pub rotation: [f32; 2],
    /// Extra entity NBT (profession, variant, …), if any.
    pub nbt: Option<NbtTag>,
}

/// An entity produced by stamping a template, handed to the world entity
/// layer (see [`place_structures_in_chunk_with_templates_reporting`]).
#[derive(Debug, Clone, PartialEq)]
pub struct TemplateEntitySpawn {
    /// Entity type id, e.g. `minecraft:villager`.
    pub entity_type: String,
    /// World position in blocks (fractional, like vanilla).
    pub position: [f64; 3],
    /// `[yaw, pitch]` in degrees, rotated with the piece.
    pub rotation: [f32; 2],
    /// Extra entity NBT, if any.
    pub nbt: Option<NbtTag>,
}

/// Upper bound on persisted starts decoded from one chunk's
/// `structures.starts` compound.
pub const MAX_PERSISTED_STARTS_PER_CHUNK: usize = 64;
/// Upper bound on `Children` pieces decoded per persisted start.
pub const MAX_PIECES_PER_START: usize = 1024;
/// Upper bound on chunk positions decoded per start `references` array or
/// per structure id in the chunk-level `References` compound.
pub const MAX_STRUCTURE_REFERENCES: usize = 4096;
/// Upper bound on entities decoded from a chunk's root `Entities` list.
pub const MAX_TEMPLATE_ENTITIES_PER_CHUNK: usize = 4096;
/// Upper bound on a persisted structure/entity id string length.
pub const MAX_PERSISTED_ID_LEN: usize = 256;

/// One structure start persisted in a chunk's `structures.starts` compound.
///
/// NBT shape (vanilla-compatible fields only; unknown per-start fields are
/// preserved by the chunk exporter's merge, see
/// [`crate::world_core::anvil::ChunkColumn::structure_starts`]):
///
/// ```text
/// <kind_id>: {
///     id: String,                 // redundant copy of the compound key
///     ChunkX: Int,                // start chunk
///     ChunkZ: Int,
///     Children: [ { BB: IntArray [minX, minY, minZ, maxX, maxY, maxZ] }, ... ],
///     references: LongArray,      // packed ChunkPos set (optional)
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedStructureStart {
    /// Compound key, e.g. `minecraft:village_plains`.
    pub kind_id: String,
    /// Chunk the start is anchored in.
    pub chunk_x: i32,
    /// Chunk the start is anchored in.
    pub chunk_z: i32,
    /// Assembled piece bounding boxes (`Children[].BB`).
    pub pieces: Vec<BoundingBox>,
    /// Chunk positions referencing this start (`references` long set).
    pub references: Vec<(i32, i32)>,
}

/// Packs a chunk position into a vanilla `ChunkPos` long (X in the low 32
/// bits, Z in the high 32 bits, both two's complement).
#[must_use]
pub fn pack_chunk_pos(x: i32, z: i32) -> i64 {
    (u64::from(x as u32) | (u64::from(z as u32) << 32)) as i64
}

/// Unpacks a vanilla `ChunkPos` long (see [`pack_chunk_pos`]).
#[must_use]
pub fn unpack_chunk_pos(packed: i64) -> (i32, i32) {
    let bits = packed as u64;
    (
        (bits & 0xFFFF_FFFF) as u32 as i32,
        (bits >> 32) as u32 as i32,
    )
}

/// Reads a `BB` tag as a bounding box: `IntArray` of at least six values
/// (vanilla) or a list of ints (tolerant). Degenerate/negative-size boxes are
/// rejected so a malformed file cannot produce an inverted envelope.
#[must_use]
fn bounding_box_from_nbt(tag: &NbtTag) -> Option<BoundingBox> {
    let values: Vec<i32> = match tag {
        NbtTag::IntArray(values) => values.clone(),
        NbtTag::List(items) => items
            .iter()
            .filter_map(|item| match item {
                NbtTag::Int(v) => Some(*v),
                _ => None,
            })
            .collect(),
        _ => return None,
    };
    let [min_x, min_y, min_z, max_x, max_y, max_z] = values.get(0..6)?.try_into().ok()?;
    if min_x > max_x || min_y > max_y || min_z > max_z {
        return None;
    }
    Some(BoundingBox {
        min_x,
        min_y,
        min_z,
        max_x,
        max_y,
        max_z,
    })
}

/// Decodes a packed `ChunkPos` long array, bounded and deduplicated.
fn chunk_positions_from_nbt(tag: Option<&NbtTag>) -> Vec<(i32, i32)> {
    let Some(NbtTag::LongArray(longs)) = tag else {
        return Vec::new();
    };
    let mut out: Vec<(i32, i32)> = longs
        .iter()
        .take(MAX_STRUCTURE_REFERENCES)
        .map(|&packed| unpack_chunk_pos(packed))
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

impl PersistedStructureStart {
    /// Encodes this start as its `structures.starts.<kind_id>` compound.
    #[must_use]
    pub fn to_nbt(&self) -> NbtTag {
        let mut map = BTreeMap::new();
        map.insert("id".to_owned(), NbtTag::String(self.kind_id.clone()));
        map.insert("ChunkX".to_owned(), NbtTag::Int(self.chunk_x));
        map.insert("ChunkZ".to_owned(), NbtTag::Int(self.chunk_z));
        map.insert(
            "Children".to_owned(),
            NbtTag::List(
                self.pieces
                    .iter()
                    .map(|piece| {
                        let mut child = BTreeMap::new();
                        child.insert(
                            "BB".to_owned(),
                            NbtTag::IntArray(vec![
                                piece.min_x,
                                piece.min_y,
                                piece.min_z,
                                piece.max_x,
                                piece.max_y,
                                piece.max_z,
                            ]),
                        );
                        NbtTag::Compound(child)
                    })
                    .collect(),
            ),
        );
        if !self.references.is_empty() {
            map.insert(
                "references".to_owned(),
                NbtTag::LongArray(
                    self.references
                        .iter()
                        .map(|&(x, z)| pack_chunk_pos(x, z))
                        .collect(),
                ),
            );
        }
        NbtTag::Compound(map)
    }

    /// Decodes a `structures.starts.<kind_id>` compound. Foreign or
    /// truncated shapes (missing chunk coords, non-array `BB`, oversized
    /// lists) are dropped field by field, never panicking.
    #[must_use]
    pub fn from_nbt(kind_id: &str, tag: &NbtTag) -> Option<Self> {
        if kind_id.is_empty() || kind_id.len() > MAX_PERSISTED_ID_LEN {
            return None;
        }
        let NbtTag::Compound(map) = tag else {
            return None;
        };
        let (chunk_x, chunk_z) = match (map.get("ChunkX"), map.get("ChunkZ")) {
            (Some(NbtTag::Int(x)), Some(NbtTag::Int(z))) => (*x, *z),
            _ => return None,
        };
        let pieces = match map.get("Children") {
            Some(NbtTag::List(children)) => children
                .iter()
                .take(MAX_PIECES_PER_START)
                .filter_map(|child| match child {
                    NbtTag::Compound(c) => c.get("BB").and_then(bounding_box_from_nbt),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        Some(Self {
            kind_id: kind_id.to_owned(),
            chunk_x,
            chunk_z,
            pieces,
            references: chunk_positions_from_nbt(map.get("references")),
        })
    }
}

/// Encodes a chunk's `structures.References` compound (structure id ->
/// packed start chunk positions).
#[must_use]
pub fn structure_references_to_nbt(references: &BTreeMap<String, Vec<(i32, i32)>>) -> NbtTag {
    let mut map = BTreeMap::new();
    for (kind_id, chunks) in references {
        if kind_id.is_empty() || kind_id.len() > MAX_PERSISTED_ID_LEN {
            continue;
        }
        map.insert(
            kind_id.clone(),
            NbtTag::LongArray(
                chunks
                    .iter()
                    .take(MAX_STRUCTURE_REFERENCES)
                    .map(|&(x, z)| pack_chunk_pos(x, z))
                    .collect(),
            ),
        );
    }
    NbtTag::Compound(map)
}

/// Decodes a chunk's `structures.References` compound, tolerating non-compound
/// and non-long-array entries.
#[must_use]
pub fn structure_references_from_nbt(tag: Option<&NbtTag>) -> BTreeMap<String, Vec<(i32, i32)>> {
    let mut out = BTreeMap::new();
    let Some(NbtTag::Compound(map)) = tag else {
        return out;
    };
    for (kind_id, value) in map {
        if kind_id.is_empty() || kind_id.len() > MAX_PERSISTED_ID_LEN {
            continue;
        }
        let chunks = chunk_positions_from_nbt(Some(value));
        if !chunks.is_empty() {
            out.insert(kind_id.clone(), chunks);
        }
    }
    out
}

/// Decodes the `starts` compound into persisted starts, keeping at most
/// [`MAX_PERSISTED_STARTS_PER_CHUNK`] entries and dropping malformed ones.
#[must_use]
pub fn structure_starts_from_nbt(tag: Option<&NbtTag>) -> Vec<PersistedStructureStart> {
    let Some(NbtTag::Compound(map)) = tag else {
        return Vec::new();
    };
    map.iter()
        .take(MAX_PERSISTED_STARTS_PER_CHUNK)
        .filter_map(|(kind_id, value)| PersistedStructureStart::from_nbt(kind_id, value))
        .collect()
}

fn nbt_number(tag: &NbtTag) -> Option<f64> {
    match tag {
        NbtTag::Byte(v) => Some(f64::from(*v)),
        NbtTag::Short(v) => Some(f64::from(*v)),
        NbtTag::Int(v) => Some(f64::from(*v)),
        NbtTag::Long(v) => Some(*v as f64),
        NbtTag::Float(v) => Some(f64::from(*v)),
        NbtTag::Double(v) => Some(*v),
        _ => None,
    }
}

fn nbt_number_list(tag: Option<&NbtTag>, len: usize) -> Option<Vec<f64>> {
    let Some(NbtTag::List(items)) = tag else {
        return None;
    };
    if items.len() < len {
        return None;
    }
    items.iter().take(len).map(nbt_number).collect()
}

/// Encodes template entity spawns as the chunk root's `Entities` list
/// (vanilla pre-entity-region shape: `id` + `Pos` + `Rotation`, extra
/// template NBT merged underneath).
#[must_use]
pub fn template_entities_to_nbt(entities: &[TemplateEntitySpawn]) -> NbtTag {
    NbtTag::List(
        entities
            .iter()
            .take(MAX_TEMPLATE_ENTITIES_PER_CHUNK)
            .map(|entity| {
                let mut map = match &entity.nbt {
                    Some(NbtTag::Compound(extra)) => extra.clone(),
                    _ => BTreeMap::new(),
                };
                // The positional identity always wins over template extras.
                map.insert("id".to_owned(), NbtTag::String(entity.entity_type.clone()));
                map.insert(
                    "Pos".to_owned(),
                    NbtTag::List(entity.position.iter().map(|&v| NbtTag::Double(v)).collect()),
                );
                map.insert(
                    "Rotation".to_owned(),
                    NbtTag::List(entity.rotation.iter().map(|&v| NbtTag::Float(v)).collect()),
                );
                NbtTag::Compound(map)
            })
            .collect(),
    )
}

/// Decodes the chunk root's `Entities` list into template entity spawns.
/// Entries without a bounded `id` or a three-value numeric `Pos` are skipped;
/// remaining keys are kept as extra NBT.
#[must_use]
pub fn template_entities_from_nbt(tag: Option<&NbtTag>) -> Vec<TemplateEntitySpawn> {
    let Some(NbtTag::List(items)) = tag else {
        return Vec::new();
    };
    items
        .iter()
        .take(MAX_TEMPLATE_ENTITIES_PER_CHUNK)
        .filter_map(|item| {
            let NbtTag::Compound(map) = item else {
                return None;
            };
            let entity_type = match map.get("id") {
                Some(NbtTag::String(id)) if !id.is_empty() && id.len() <= MAX_PERSISTED_ID_LEN => {
                    id.clone()
                }
                _ => return None,
            };
            let position = nbt_number_list(map.get("Pos"), 3)?;
            let rotation = nbt_number_list(map.get("Rotation"), 2)
                .map(|values| [values[0] as f32, values[1] as f32])
                .unwrap_or([0.0, 0.0]);
            let extra: BTreeMap<String, NbtTag> = map
                .iter()
                .filter(|(key, _)| {
                    key.as_str() != "id" && key.as_str() != "Pos" && key.as_str() != "Rotation"
                })
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            Some(TemplateEntitySpawn {
                entity_type,
                position: [position[0], position[1], position[2]],
                rotation,
                nbt: if extra.is_empty() {
                    None
                } else {
                    Some(NbtTag::Compound(extra))
                },
            })
        })
        .collect()
}

/// Starts anchored in one chunk plus that chunk's `References` map, ready to
/// be stored on an [`crate::world_core::anvil::ChunkColumn`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PersistedChunkStructures {
    /// Starts anchored in the chunk (`structures.starts`).
    pub starts: Vec<PersistedStructureStart>,
    /// Start chunk positions touching the chunk per structure id
    /// (`structures.References`).
    pub references: BTreeMap<String, Vec<(i32, i32)>>,
}

/// Starts anchored in chunk `(cx, cz)` plus the chunk's `References` map,
/// ready to be stored on an [`crate::world_core::anvil::ChunkColumn`].
///
/// This is the persistence view of the same pure decision layer as
/// [`structure_starts_with_count`]: anchored starts are the candidates whose
/// `(chunk_x, chunk_z)` is this chunk, and each start's `references` set is
/// every chunk within its reach whose pieces it intersects. The map is the
/// inverse view (structure id -> start chunks touching this chunk). Bounded:
/// the candidate scan is the existing `9 x GRID_KINDS + O(1)` and the
/// reference fill is `(2 * reach + 1)^2` per anchored start.
#[must_use]
pub fn persisted_structures_for_chunk(
    seed: i64,
    cx: i32,
    cz: i32,
    biome_at: &dyn Fn(i32, i32) -> &'static str,
) -> PersistedChunkStructures {
    let (candidates, _examined) = structure_candidates_with_count(seed, cx, cz, biome_at);
    let mut starts = Vec::new();
    let mut references: BTreeMap<String, Vec<(i32, i32)>> = BTreeMap::new();
    for candidate in &candidates {
        let start = &candidate.start;
        let kind_id = start.kind.persisted_id().to_owned();
        references
            .entry(kind_id.clone())
            .or_default()
            .push((start.chunk_x, start.chunk_z));
        if start.chunk_x != cx || start.chunk_z != cz {
            continue;
        }
        let reach = structure_reach_chunks(start.kind);
        let mut start_references = Vec::new();
        for dx in -reach..=reach {
            for dz in -reach..=reach {
                if start.intersects_chunk(cx + dx, cz + dz) {
                    start_references.push((cx + dx, cz + dz));
                }
            }
        }
        starts.push(PersistedStructureStart {
            kind_id,
            chunk_x: start.chunk_x,
            chunk_z: start.chunk_z,
            pieces: start.pieces.clone(),
            references: start_references,
        });
    }
    for chunks in references.values_mut() {
        chunks.sort_unstable();
        chunks.dedup();
    }
    starts.sort_by(|a, b| {
        a.kind_id
            .cmp(&b.kind_id)
            .then(a.chunk_x.cmp(&b.chunk_x))
            .then(a.chunk_z.cmp(&b.chunk_z))
    });
    PersistedChunkStructures { starts, references }
}

/// How a template treats liquid blocks it overlaps.
///
/// Vanilla templates store this as `liquid_settings`
/// (`apply_waterlogging` / `ignore_waterlogging`). The datapack loader does
/// not currently read it (audit: [`super::datapack::StructureTemplate`] has
/// no such field), so resolved templates always carry the default
/// [`Self::Apply`]. Because resolved templates hold final block-state IDs,
/// waterlogging is already baked into the palette state; the setting is
/// carried so a future loader + property-aware stamper can honour
/// [`Self::Ignore`] without changing this API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LiquidSettings {
    /// Apply the template's waterlogged states (vanilla default).
    #[default]
    Apply,
    /// Keep the world's existing liquid instead of the template's.
    Ignore,
}

/// One template processor rule, applied to a template's blocks before it is
/// stamped.
///
/// Vanilla processor lists (`worldgen/processor_list/*.json`) are not loaded
/// by the datapack today (audit: [`super::datapack::StructureTemplate`] has no
/// processor field), so resolved templates carry an empty list. Rules are
/// expressed over resolved block-state IDs because that is all a resolved
/// template retains:
///
/// - [`Self::BlockIgnore`] drops matching blocks (vanilla `block_ignore`),
///   e.g. skipping jigsaw or air blocks.
/// - [`Self::BlockRotate`] / [`Self::BlockMirror`] remap a state to the
///   pre-resolved equivalent for the piece's rotation/mirror (vanilla
///   `block_rot` / `block_mirror` plus `jigsaw_replacement`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessorRule {
    /// Skip blocks whose resolved state is `state`.
    BlockIgnore { state: u16 },
    /// Replace `from` with `to` when the piece is rotated.
    BlockRotate { from: u16, to: u16 },
    /// Replace `from` with `to` when the piece is mirrored.
    BlockMirror { from: u16, to: u16 },
}

/// A structure template whose palette entries have been resolved to block state IDs.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResolvedStructureTemplate {
    /// Template size `[x, y, z]` in blocks.
    pub size: [i32; 3],
    /// Blocks as `([x, y, z], state)` relative to the template origin.
    pub blocks: Vec<([i32; 3], u16)>,
    /// Block entities as `([x, y, z], NBT compound)` relative to the
    /// template origin, for positions whose block resolved.
    pub block_entities: Vec<([i32; 3], NbtTag)>,
    /// Template entities (type, position, rotation), if the source carries them.
    pub entities: Vec<TemplateEntity>,
    /// Processor rules applied before stamping (empty without processor data).
    pub processors: Vec<ProcessorRule>,
    /// Liquid handling for overlapped liquid blocks.
    pub liquid_settings: LiquidSettings,
}

/// Resolves every `structure/*.nbt` template in `pack` to block state IDs using `provider`.
///
/// Palette entries are looked up by name through [`RegistryProvider::block_by_name`];
/// NBT `Properties` are applied with [`RegistryProvider::state_with_properties`],
/// falling back to the block's default state when a property is not recognised.
/// Palette entries that cannot be resolved are skipped together with the blocks
/// that reference them. The result is ordered by template key.
#[must_use]
pub fn resolve_structure_templates(
    pack: &VanillaDatapack,
    provider: &dyn RegistryProvider,
) -> BTreeMap<String, ResolvedStructureTemplate> {
    let mut resolved = BTreeMap::new();
    for (key, template) in &pack.structures {
        let palette: Vec<Option<u16>> = template
            .palette
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let entry = provider.block_by_name(name)?;
                let properties: Vec<(&str, &str)> = template
                    .palette_properties
                    .get(index)
                    .map(|props| {
                        props
                            .iter()
                            .map(|(name, value)| (name.as_str(), value.as_str()))
                            .collect()
                    })
                    .unwrap_or_default();
                if properties.is_empty() {
                    Some(entry.default_state)
                } else {
                    Some(
                        provider
                            .state_with_properties(entry.default_state, &properties)
                            .unwrap_or(entry.default_state),
                    )
                }
            })
            .collect();
        let blocks: Vec<([i32; 3], u16)> = template
            .blocks
            .iter()
            .filter_map(|&(pos, palette_index)| {
                Some((pos, palette.get(palette_index).copied().flatten()?))
            })
            .collect();
        // Block entities only survive for positions whose block resolved to a
        // real (non-air) state; otherwise the NBT would attach to air or
        // unrelated terrain. `minecraft:air` is resolved through the provider
        // instead of assuming state 0, since palette state IDs are registry
        // dependent.
        let air = provider
            .block_by_name("minecraft:air")
            .map_or(0, |entry| entry.default_state);
        let placed_positions: std::collections::BTreeSet<[i32; 3]> = blocks
            .iter()
            .filter(|&&(_, state)| state != air)
            .map(|&(pos, _)| pos)
            .collect();
        let block_entities = template
            .block_entities
            .iter()
            .filter(|(pos, _)| placed_positions.contains(pos))
            .cloned()
            .collect();
        resolved.insert(
            key.clone(),
            ResolvedStructureTemplate {
                size: template.size,
                blocks,
                block_entities,
                // Audit: the datapack template representation carries no
                // entities, processor list or liquid settings today, so the
                // resolved model starts empty/default. A loader can fill
                // these fields later without changing stamping.
                entities: Vec::new(),
                processors: Vec::new(),
                liquid_settings: LiquidSettings::Apply,
            },
        );
    }
    resolved
}

/// Rotation around the vertical axis applied to a structure template.
///
/// Rotations act on template-local offsets `(x, y, z)` where `x` grows east
/// and `z` grows south, and re-normalize the result into the rotated bounding
/// box so blocks stay inside `0..rotated_size`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rotation {
    /// No rotation.
    None,
    /// A quarter turn clockwise when seen from above.
    Clockwise90,
    /// A half turn.
    Clockwise180,
    /// A quarter turn counter-clockwise when seen from above.
    CounterClockwise90,
}

impl Rotation {
    /// Every rotation in quarter-turn order.
    pub const ALL: [Self; 4] = [
        Self::None,
        Self::Clockwise90,
        Self::Clockwise180,
        Self::CounterClockwise90,
    ];

    /// Bounding-box size after this rotation; quarter turns swap the X and Z extents.
    #[must_use]
    pub fn rotated_size(self, size: [i32; 3]) -> [i32; 3] {
        match self {
            Self::None | Self::Clockwise180 => size,
            Self::Clockwise90 | Self::CounterClockwise90 => [size[2], size[1], size[0]],
        }
    }

    /// Rotates `offset` around the template origin using the original `size`.
    ///
    /// The result lies in `0..self.rotated_size(size)`.
    #[must_use]
    pub fn apply(self, offset: [i32; 3], size: [i32; 3]) -> [i32; 3] {
        let [x, y, z] = offset;
        let [sx, _, sz] = size;
        match self {
            Self::None => [x, y, z],
            // (x, z) -> (-z, x), re-normalized into 0..sz by adding sz - 1 to x.
            Self::Clockwise90 => [sz - 1 - z, y, x],
            Self::Clockwise180 => [sx - 1 - x, y, sz - 1 - z],
            // (x, z) -> (z, -x), re-normalized into 0..sx by adding sx - 1 to z.
            Self::CounterClockwise90 => [z, y, sx - 1 - x],
        }
    }
}

/// Mirror axis applied to a structure template before rotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mirror {
    /// No mirroring.
    None,
    /// Flips the X axis (east/west).
    LeftRight,
    /// Flips the Z axis (north/south).
    FrontBack,
}

impl Mirror {
    /// Every mirror in draw order.
    pub const ALL: [Self; 3] = [Self::None, Self::LeftRight, Self::FrontBack];

    /// Mirrors `offset` inside the original template `size`.
    #[must_use]
    pub fn apply(self, offset: [i32; 3], size: [i32; 3]) -> [i32; 3] {
        let [x, y, z] = offset;
        match self {
            Self::None => [x, y, z],
            Self::LeftRight => [size[0] - 1 - x, y, z],
            Self::FrontBack => [x, y, size[2] - 1 - z],
        }
    }
}

/// Applies `mirror` first, then `rotation`, to a template block offset.
///
/// `size` is the original template size. The returned offset lies inside
/// [`Rotation::rotated_size`] of the rotated template.
#[must_use]
pub fn transform_template_offset(
    offset: [i32; 3],
    size: [i32; 3],
    rotation: Rotation,
    mirror: Mirror,
) -> [i32; 3] {
    rotation.apply(mirror.apply(offset, size), size)
}

/// Applies a template's processor rules to one block state.
///
/// [`ProcessorRule::BlockIgnore`] always applies; rotate/mirror remaps only
/// apply when the piece is actually rotated/mirrored (vanilla `block_rot` /
/// `block_mirror` semantics, expressed over pre-resolved state IDs).
fn processed_template_state(
    template: &ResolvedStructureTemplate,
    state: u16,
    rotation: Rotation,
    mirror: Mirror,
) -> Option<u16> {
    let mut state = state;
    for &rule in &template.processors {
        match rule {
            ProcessorRule::BlockIgnore { state: ignored } if ignored == state => return None,
            ProcessorRule::BlockRotate { from, to }
                if rotation != Rotation::None && from == state =>
            {
                state = to;
            }
            ProcessorRule::BlockMirror { from, to } if mirror != Mirror::None && from == state => {
                state = to;
            }
            _ => {}
        }
    }
    Some(state)
}

/// Fractional template-local position transform (entities sit between block
/// cells, so mirror/rotation reflect about `size` rather than `size - 1`).
#[must_use]
fn transform_template_position(
    position: [f64; 3],
    size: [i32; 3],
    rotation: Rotation,
    mirror: Mirror,
) -> [f64; 3] {
    let [x, y, z] = position;
    let (sx, sz) = (f64::from(size[0]), f64::from(size[2]));
    let [x, y, z] = match mirror {
        Mirror::None => [x, y, z],
        Mirror::LeftRight => [sx - x, y, z],
        Mirror::FrontBack => [x, y, sz - z],
    };
    match rotation {
        Rotation::None => [x, y, z],
        Rotation::Clockwise90 => [sz - z, y, x],
        Rotation::Clockwise180 => [sx - x, y, sz - z],
        Rotation::CounterClockwise90 => [z, y, sx - x],
    }
}

/// Transforms an entity `[yaw, pitch]` with the piece's mirror/rotation.
///
/// Convention: mirroring negates yaw, each clockwise quarter turn adds 90°,
/// normalized to `0..360`.
#[must_use]
fn transform_template_rotation(
    rotation_deg: [f32; 2],
    rotation: Rotation,
    mirror: Mirror,
) -> [f32; 2] {
    let mut yaw = if mirror == Mirror::None {
        rotation_deg[0]
    } else {
        -rotation_deg[0]
    };
    yaw += match rotation {
        Rotation::None => 0.0,
        Rotation::Clockwise90 => 90.0,
        Rotation::Clockwise180 => 180.0,
        Rotation::CounterClockwise90 => 270.0,
    };
    [yaw.rem_euclid(360.0), rotation_deg[1]]
}

/// Places `template` with its origin at world `(origin[0], origin[1], origin[2])`.
///
/// `rotation` and `mirror` transform every block offset first; blocks outside
/// chunk `(chunk_x, chunk_z)` or outside the valid world height range are
/// ignored afterwards. Block-entity NBT rides along with its block: the
/// compound is re-positioned to the placed world coordinate and, when it
/// carries a `LootTable` without a seed, gets a deterministic
/// `LootTableSeed` derived from `(seed, world position)` so every chunk that
/// rebuilds the structure binds the same chest contents.
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
fn place_template_clipped(
    col: &mut ChunkColumn,
    seed: i64,
    chunk_x: i32,
    chunk_z: i32,
    origin: [i32; 3],
    template: &ResolvedStructureTemplate,
    rotation: Rotation,
    mirror: Mirror,
) {
    let mut discarded = Vec::new();
    place_template_clipped_reporting(
        col,
        seed,
        chunk_x,
        chunk_z,
        origin,
        template,
        rotation,
        mirror,
        &mut discarded,
    );
}

/// [`place_template_clipped`] plus the template-entity hand-off: every
/// entity that lands inside the generating chunk is appended to `spawns`.
#[allow(clippy::too_many_arguments)]
fn place_template_clipped_reporting(
    col: &mut ChunkColumn,
    seed: i64,
    chunk_x: i32,
    chunk_z: i32,
    origin: [i32; 3],
    template: &ResolvedStructureTemplate,
    rotation: Rotation,
    mirror: Mirror,
    spawns: &mut Vec<TemplateEntitySpawn>,
) {
    let min_wx = chunk_x * 16;
    let max_wx = min_wx + 15;
    let min_wz = chunk_z * 16;
    let max_wz = min_wz + 15;
    // Processor rules are applied once per template stamp (empty without
    // processor data, in which case this is just a copy of the block list).
    let processed: Vec<([i32; 3], u16)> = template
        .blocks
        .iter()
        .filter_map(|&(pos, state)| {
            processed_template_state(template, state, rotation, mirror).map(|state| (pos, state))
        })
        .collect();
    let surviving_positions: std::collections::BTreeSet<[i32; 3]> =
        processed.iter().map(|&(pos, _)| pos).collect();
    for &([dx, dy, dz], state) in &processed {
        let [dx, dy, dz] = transform_template_offset([dx, dy, dz], template.size, rotation, mirror);
        let wx = origin[0].saturating_add(dx);
        let wy = origin[1].saturating_add(dy);
        let wz = origin[2].saturating_add(dz);
        if wx < min_wx || wx > max_wx || wz < min_wz || wz > max_wz {
            continue;
        }
        if !(MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1).contains(&wy) {
            continue;
        }
        col.set_block((wx - min_wx) as usize, wy, (wz - min_wz) as usize, state);
    }
    for ([dx, dy, dz], nbt) in &template.block_entities {
        if !template.processors.is_empty() && !surviving_positions.contains(&[*dx, *dy, *dz]) {
            continue;
        }
        let [dx, dy, dz] =
            transform_template_offset([*dx, *dy, *dz], template.size, rotation, mirror);
        let wx = origin[0].saturating_add(dx);
        let wy = origin[1].saturating_add(dy);
        let wz = origin[2].saturating_add(dz);
        if wx < min_wx || wx > max_wx || wz < min_wz || wz > max_wz {
            continue;
        }
        if !(MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1).contains(&wy) {
            continue;
        }
        let NbtTag::Compound(base) = nbt else {
            continue;
        };
        let mut entity = base.clone();
        entity.insert("x".to_owned(), NbtTag::Int(wx));
        entity.insert("y".to_owned(), NbtTag::Int(wy));
        entity.insert("z".to_owned(), NbtTag::Int(wz));
        if entity.contains_key("LootTable")
            && !matches!(entity.get("LootTableSeed"), Some(NbtTag::Long(seed)) if *seed != 0)
        {
            // Same salt-free positional hash the ring cache uses, with Y
            // folded in: two data markers in the same column at different
            // heights must not share a loot seed.
            let loot_seed = Xoroshiro128PlusPlus::from_seed(template_loot_position_seed(
                seed, wx, wy, wz,
            ) as i64)
            .next_long() as i64;
            entity.insert("LootTableSeed".to_owned(), NbtTag::Long(loot_seed));
        }
        let identity = (
            entity.get("id").cloned(),
            entity.get("x").cloned(),
            entity.get("y").cloned(),
            entity.get("z").cloned(),
        );
        col.block_entities.retain(|existing| {
            (
                existing.get("id").cloned(),
                existing.get("x").cloned(),
                existing.get("y").cloned(),
                existing.get("z").cloned(),
            ) != identity
        });
        col.block_entities.push(entity);
    }
    for entity in &template.entities {
        let position =
            transform_template_position(entity.position, template.size, rotation, mirror);
        let wx = f64::from(origin[0]) + position[0];
        let wy = f64::from(origin[1]) + position[1];
        let wz = f64::from(origin[2]) + position[2];
        if wx < f64::from(min_wx)
            || wx >= f64::from(max_wx + 1)
            || wz < f64::from(min_wz)
            || wz >= f64::from(max_wz + 1)
        {
            continue;
        }
        if !(f64::from(MIN_WORLD_Y)..f64::from(MAX_WORLD_Y_MINUS_1 + 1)).contains(&wy) {
            continue;
        }
        spawns.push(TemplateEntitySpawn {
            entity_type: entity.entity_type.clone(),
            position: [wx, wy, wz],
            rotation: transform_template_rotation(entity.rotation, rotation, mirror),
            nbt: entity.nbt.clone(),
        });
    }
}

/// Salt for the deterministic template loot seed.
const STRUCTURE_TEMPLATE_LOOT_SALT: u64 = 0x5354_5255_4354_0011;

/// Positional hash for a template data-marker loot seed.
///
/// The X/Z terms reuse [`region_seed`] (the same salt-free hash the structure
/// ring cache uses); Y is folded in with the odd 64-bit golden-ratio constant
/// so markers stacked in one column receive independent seeds.
fn template_loot_position_seed(seed: i64, x: i32, y: i32, z: i32) -> u64 {
    region_seed(seed, x, z, STRUCTURE_TEMPLATE_LOOT_SALT)
        ^ (y as i64 as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

/// Y coordinate used as the origin when no terrain height is available.
///
/// Vanilla structures follow terrain height maps; the generator passes a
/// chunk-independent height sampler to [`place_structures_in_chunk_with_templates`],
/// while the legacy [`place_structures_in_chunk`] wrapper (used without
/// templates) anchors at `y = 64`.
pub const STRUCTURE_TEMPLATE_ORIGIN_Y: i32 = 64;

/// Salt used for the buried-treasure frequency roll (spacing-1 set).
const STRUCTURE_TREASURE_SALT: u64 = 0x5354_5255_4354_0005;

/// Sets one world block when it falls inside chunk `(chunk_x, chunk_z)` and
/// the world height range (procedural builders clip like templates do).
fn set_world(
    col: &mut ChunkColumn,
    chunk_x: i32,
    chunk_z: i32,
    wx: i32,
    wy: i32,
    wz: i32,
    state: u16,
) {
    let (lx, lz) = (wx - chunk_x * 16, wz - chunk_z * 16);
    if (0..16).contains(&lx)
        && (0..16).contains(&lz)
        && (MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1).contains(&wy)
    {
        col.set_block(lx as usize, wy, lz as usize, state);
    }
}

/// Terrain adaptation ("beardifier-lite") kinds applied before a structure
/// stamps its blocks (spec §3.1 step 4, §8.2 W4).
///
/// All kinds are pure functions of the chunk-independent origin and the
/// chunk's current terrain, so neighbouring chunks rebuild the identical
/// shape and clipping stays generation-order independent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerrainAdaptation {
    /// No terrain shaping (ocean / underground-tunnel structures).
    None,
    /// Clear a small box above the origin and pad two layers below
    /// (surface structures). This is [`adapt_foundation`].
    BeardThin,
    /// Like [`Self::BeardThin`] but one block wider and with a taller clear
    /// box (large surface buildings such as mansions).
    BeardBox,
    /// Seal a box around an underground structure: solid at and below the
    /// origin, air above it, and air pockets inside the box filled.
    Encapsulate,
    /// Keep the terrain above the structure untouched and only fill open
    /// space below the origin (buried structures such as trail ruins).
    Bury,
}

/// Terrain adaptation for `kind`: the adaptation kind, footprint half
/// extents, and the foundation block. `None` means the structure does not
/// adapt terrain.
#[must_use]
pub fn structure_terrain_adaptation(
    kind: StructureKind,
    palette: &StructurePalette,
) -> (TerrainAdaptation, i32, i32, u16) {
    use StructureKind::{
        AbandonedCamp, AncientCity, DesertPyramid, Igloo, JunglePyramid, PillagerOutpost,
        RuinedPortal, ShipwreckBeached, Stronghold, SwampHut, TrailRuins, TrialChambers, Village,
        WoodlandMansion,
    };
    use TerrainAdaptation::{BeardBox, BeardThin, Bury, Encapsulate, None};
    match kind {
        Village => (BeardThin, 30, 30, palette.cobblestone),
        WoodlandMansion => (BeardBox, 17, 13, palette.cobblestone),
        ShipwreckBeached => (BeardThin, 10, 6, palette.sand),
        DesertPyramid => (BeardThin, 11, 11, palette.sandstone),
        JunglePyramid => (BeardThin, 11, 11, palette.cobblestone),
        SwampHut => (BeardThin, 8, 8, palette.dirt),
        PillagerOutpost => (BeardThin, 8, 8, palette.cobblestone),
        RuinedPortal => (BeardThin, 10, 10, palette.stone),
        Igloo => (BeardThin, 8, 8, palette.snow_block),
        AbandonedCamp => (BeardThin, 8, 8, palette.dirt),
        TrailRuins => (Bury, 12, 12, palette.dirt),
        TrialChambers => (Encapsulate, 20, 20, palette.stone),
        AncientCity => (Bury, 24, 24, palette.deepslate),
        Stronghold => (Bury, 12, 12, palette.stone_bricks),
        _ => (None, 0, 0, palette.stone),
    }
}

/// Vertical origin a structure's adaptation and procedural builder share.
///
/// Surface structures sit at the sampled surface height; buried kinds are
/// offset below it exactly once here so the adaptation pass and the builder
/// can never disagree about where the structure starts.
#[must_use]
pub fn structure_origin_y(kind: StructureKind, surface_y: i32) -> i32 {
    let surface_y = surface_y.clamp(MIN_WORLD_Y, MAX_WORLD_Y_MINUS_1);
    match kind {
        StructureKind::TrailRuins => surface_y - 4,
        StructureKind::TrialChambers => {
            (surface_y - 20).clamp(MIN_WORLD_Y + 4, MAX_WORLD_Y_MINUS_1 - 8)
        }
        StructureKind::AncientCity => {
            (surface_y - 48).clamp(MIN_WORLD_Y + 4, MAX_WORLD_Y_MINUS_1 - 10)
        }
        StructureKind::Stronghold => {
            (surface_y - 24).clamp(MIN_WORLD_Y + 4, MAX_WORLD_Y_MINUS_1 - 7)
        }
        _ => surface_y,
    }
}

/// Terrain adaptation ("beardifier-lite") for surface structures: flatten
/// a foundation pad under a structure's footprint. For every footprint
/// column inside chunk `(cx, cz)`:
///
/// - the two layers below `foundation_y` become `foundation` (never
///   bedrock), blending the structure into slopes;
/// - the three layers at/above `foundation_y` are cleared to air
///   (never bedrock), so hills do not poke through floors.
///
/// `foundation_y` is the chunk-independent origin height, so every
/// neighbouring chunk rebuilds the identical pad and clipping stays
/// generation-order independent. Runs before the structure's own blocks
/// are stamped. Bounded: O(footprint ∩ chunk × 5) writes.
#[allow(clippy::too_many_arguments)]
fn adapt_foundation(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    centre_wx: i32,
    centre_wz: i32,
    half_x: i32,
    half_z: i32,
    foundation_y: i32,
    foundation: u16,
    palette: &StructurePalette,
) {
    for wx in (centre_wx - half_x)..=(centre_wx + half_x) {
        for wz in (centre_wz - half_z)..=(centre_wz + half_z) {
            let (lx, lz) = (wx - cx * 16, wz - cz * 16);
            if !(0..16).contains(&lx) || !(0..16).contains(&lz) {
                continue;
            }
            for dy in -2i32..=2 {
                let wy = foundation_y + dy;
                if !(MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1).contains(&wy) {
                    continue;
                }
                let cur = col.get_block(lx as usize, wy, lz as usize);
                if cur == palette.bedrock {
                    continue;
                }
                let block = if dy < 0 { foundation } else { palette.air };
                col.set_block(lx as usize, wy, lz as usize, block);
            }
        }
    }
}

/// Applies the terrain adaptation of `adaptation` around origin
/// `(centre_wx, origin_y, centre_wz)`, clipped to chunk `(cx, cz)`.
///
/// Per footprint column (never touching bedrock):
///
/// - [`TerrainAdaptation::BeardThin`]: delegates to [`adapt_foundation`].
/// - [`TerrainAdaptation::BeardBox`]: one block wider, fills four layers
///   below the origin and clears five above.
/// - [`TerrainAdaptation::Encapsulate`]: fills at and below the origin,
///   seals air pockets up to four above it, clears five to eight above.
/// - [`TerrainAdaptation::Bury`]: fills only open space in the four layers
///   below the origin; nothing above changes.
#[allow(clippy::too_many_arguments)]
fn adapt_terrain(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    centre_wx: i32,
    centre_wz: i32,
    origin_y: i32,
    half_x: i32,
    half_z: i32,
    fill: u16,
    adaptation: TerrainAdaptation,
    palette: &StructurePalette,
) {
    match adaptation {
        TerrainAdaptation::None => return,
        TerrainAdaptation::BeardThin => {
            adapt_foundation(
                col, cx, cz, centre_wx, centre_wz, half_x, half_z, origin_y, fill, palette,
            );
            return;
        }
        TerrainAdaptation::BeardBox | TerrainAdaptation::Encapsulate | TerrainAdaptation::Bury => {}
    }
    let (half_x, half_z) = match adaptation {
        TerrainAdaptation::BeardBox => (half_x + 1, half_z + 1),
        _ => (half_x, half_z),
    };
    let (above, below) = match adaptation {
        TerrainAdaptation::BeardBox => (5, 4),
        TerrainAdaptation::Encapsulate => (8, 4),
        TerrainAdaptation::Bury => (0, 4),
        TerrainAdaptation::None | TerrainAdaptation::BeardThin => (0, 0),
    };
    for wx in (centre_wx - half_x)..=(centre_wx + half_x) {
        for wz in (centre_wz - half_z)..=(centre_wz + half_z) {
            let (lx, lz) = (wx - cx * 16, wz - cz * 16);
            if !(0..16).contains(&lx) || !(0..16).contains(&lz) {
                continue;
            }
            for dy in -below..=above {
                let wy = origin_y + dy;
                if !(MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1).contains(&wy) {
                    continue;
                }
                let (lx, lz) = (lx as usize, lz as usize);
                let cur = col.get_block(lx, wy, lz);
                if cur == palette.bedrock {
                    continue;
                }
                let next = match adaptation {
                    TerrainAdaptation::BeardBox => {
                        if dy < 0 {
                            fill
                        } else {
                            palette.air
                        }
                    }
                    TerrainAdaptation::Encapsulate => {
                        if dy < 0 {
                            fill
                        } else if dy <= 4 {
                            if cur == palette.air { fill } else { cur }
                        } else {
                            palette.air
                        }
                    }
                    TerrainAdaptation::Bury => {
                        if dy < 0 && cur == palette.air {
                            fill
                        } else {
                            cur
                        }
                    }
                    TerrainAdaptation::None | TerrainAdaptation::BeardThin => cur,
                };
                if next != cur {
                    col.set_block(lx, wy, lz, next);
                }
            }
        }
    }
}

/// Procedural desert pyramid: stepped sandstone mass (21 wide, 12 high)
/// with chiseled accents, a south entrance tunnel, and a buried treasure
/// chamber with four chests around a TNT block.
fn build_desert_pyramid(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    wx: i32,
    base_y: i32,
    wz: i32,
    palette: &StructurePalette,
) {
    for dy in 0..12 {
        let r: i32 = 10 - (dy / 2) * 2;
        for dx in -r..=r {
            for dz in -r..=r {
                let edge = dx.abs() == r || dz.abs() == r;
                let accent = edge && ((dx.abs() == r && dz.abs() == r) || dx == 0 || dz == 0);
                let block = if accent {
                    palette.chiseled_sandstone
                } else {
                    palette.sandstone
                };
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, block);
            }
        }
    }
    // Entrance: two-high corridor from the south face to the centre, then
    // a shaft down into the treasure chamber.
    for dy in 0..2 {
        for dx in -1..=0 {
            for dz in 0..=10 {
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, palette.air);
            }
        }
    }
    for dy in -2..=-1 {
        for dx in -1..=0 {
            for dz in 0..=1 {
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, palette.air);
            }
        }
    }
    for dx in -1..=1 {
        for dz in -1..=1 {
            for dy in -3..=-2 {
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, palette.air);
            }
        }
    }
    for (dx, dz) in [(1, 1), (1, -1), (-1, 1), (-1, -1)] {
        set_world(col, cx, cz, wx + dx, base_y - 3, wz + dz, palette.chest);
    }
    set_world(col, cx, cz, wx, base_y - 3, wz, palette.tnt);
}

/// Procedural jungle pyramid: hollow stepped mossy-cobble shell (13 wide)
/// with stone-brick corners, a south entrance and two interior chests.
#[allow(clippy::too_many_arguments)]
fn build_jungle_pyramid(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    wx: i32,
    base_y: i32,
    wz: i32,
    palette: &StructurePalette,
    rng: &mut Xoroshiro128PlusPlus,
) {
    for dy in 0..10 {
        let r: i32 = 6 - dy / 2;
        for dx in -r..=r {
            for dz in -r..=r {
                let edge = dx.abs() == r || dz.abs() == r;
                if !edge && dy < 9 {
                    continue;
                }
                let block = if dx.abs() == r && dz.abs() == r {
                    palette.stone_bricks
                } else if rng.next_float() < 0.4 {
                    palette.mossy_cobblestone
                } else {
                    palette.cobblestone
                };
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, block);
            }
        }
    }
    for dx in -1..=1 {
        for dz in -1..=1 {
            set_world(
                col,
                cx,
                cz,
                wx + dx,
                base_y + 10,
                wz + dz,
                palette.stone_bricks,
            );
        }
    }
    for dy in 0..3 {
        for dx in -1..=0 {
            for dz in 4..=6 {
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, palette.air);
            }
        }
    }
    set_world(col, cx, cz, wx + 2, base_y + 1, wz - 2, palette.chest);
    set_world(col, cx, cz, wx - 2, base_y + 1, wz - 2, palette.chest);
}

/// Procedural swamp hut: dark-oak legs and floor over shallow water,
/// plank walls with a south door and window gaps, stepped plank roof.
fn build_swamp_hut(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    wx: i32,
    base_y: i32,
    wz: i32,
    palette: &StructurePalette,
) {
    for (dx, dz) in [(-2, -2), (-2, 2), (2, -2), (2, 2)] {
        for dy in -2i32..=4 {
            set_world(
                col,
                cx,
                cz,
                wx + dx,
                base_y + dy,
                wz + dz,
                palette.dark_oak_log,
            );
        }
    }
    for dx in -2i32..=2 {
        for dz in -2i32..=2 {
            set_world(
                col,
                cx,
                cz,
                wx + dx,
                base_y + 2,
                wz + dz,
                palette.dark_oak_planks,
            );
        }
    }
    for dy in 3..=5 {
        for dx in -2i32..=2 {
            for dz in -2i32..=2 {
                let edge = dx.abs() == 2 || dz.abs() == 2;
                if !edge {
                    continue;
                }
                let corner = dx.abs() == 2 && dz.abs() == 2;
                let door = dz == 2 && (-1..=0).contains(&dx) && dy <= 4;
                let window =
                    dy == 4 && !corner && !door && (dx == 0 || dz == 0 || dx.abs() == 2 && dz == 0);
                if door || window {
                    continue;
                }
                let block = if corner {
                    palette.dark_oak_log
                } else {
                    palette.dark_oak_planks
                };
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, block);
            }
        }
    }
    for (dy, r) in [(6i32, 3i32), (7, 2), (8, 1)] {
        for dx in -r..=r {
            for dz in -r..=r {
                set_world(
                    col,
                    cx,
                    cz,
                    wx + dx,
                    base_y + dy,
                    wz + dz,
                    palette.dark_oak_planks,
                );
            }
        }
    }
    set_world(col, cx, cz, wx, base_y + 9, wz, palette.dark_oak_planks);
}

/// Procedural ruined portal fragment: a partial obsidian frame (5 wide,
/// up to 4 high) with a 2×2 opening, crying-obsidian flecks, a lava pool
/// beneath, rubble and one chest. Used when no ruined-portal template
/// resolves; variant flavour (desert/jungle/…) is chosen by the caller
/// through template preference and is not modelled in the fallback
/// geometry beyond rubble material.
#[allow(clippy::too_many_arguments)]
fn build_ruined_portal(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    wx: i32,
    base_y: i32,
    wz: i32,
    palette: &StructurePalette,
    rng: &mut Xoroshiro128PlusPlus,
) {
    // Lava pool under the fragment.
    for dx in -3..=3_i32 {
        for dz in -2..=2_i32 {
            set_world(col, cx, cz, wx + dx, base_y - 1, wz + dz, palette.lava);
        }
    }
    // Back wall with opening; heights erode toward the ends.
    for dx in -2..=2_i32 {
        let top = 4 - dx.abs();
        for dy in 0..top {
            let opening = (-1..=0).contains(&dx) && (1..=2).contains(&dy);
            if opening {
                continue;
            }
            let block = if rng.next_float() < 0.12 {
                palette.crying_obsidian
            } else {
                palette.obsidian
            };
            set_world(col, cx, cz, wx + dx, base_y + dy, wz - 2, block);
        }
    }
    // Broken side stubs.
    for dz in -1..=1_i32 {
        set_world(col, cx, cz, wx - 2, base_y, wz + dz, palette.obsidian);
        if dz <= 0 {
            set_world(col, cx, cz, wx + 2, base_y, wz + dz, palette.obsidian);
        }
    }
    set_world(col, cx, cz, wx + 3, base_y, wz + 1, palette.chest);
    for (dx, dz) in [(3, -2), (-3, 1), (2, 3), (-2, 3)] {
        set_world(col, cx, cz, wx + dx, base_y, wz + dz, palette.cobblestone);
    }
}

/// Procedural shipwreck: a 13×5 oak hull, raised bow/stern, broken mast
/// and one chest. The beached variant buries the hull two blocks deeper
/// (caller passes a lowered `base_y`), shortens the mast and piles sand
/// over the gunwales.
#[allow(clippy::too_many_arguments)]
fn build_shipwreck(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    wx: i32,
    base_y: i32,
    wz: i32,
    palette: &StructurePalette,
    rng: &mut Xoroshiro128PlusPlus,
    beached: bool,
) {
    let plank = |rng: &mut Xoroshiro128PlusPlus| {
        if rng.next_float() < 0.25 {
            palette.dark_oak_planks
        } else {
            palette.oak_planks
        }
    };
    for dx in -6..=6_i32 {
        let half_w = if dx.abs() >= 5 { 1 } else { 2 };
        for dz in -half_w..=half_w {
            set_world(col, cx, cz, wx + dx, base_y, wz + dz, plank(rng));
            if dz.abs() == half_w {
                let rise = if dx.abs() >= 5 { 2 } else { 1 };
                for dy in 1..=rise {
                    set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, plank(rng));
                }
                if beached {
                    set_world(col, cx, cz, wx + dx, base_y + 2, wz + dz, palette.sand);
                }
            }
        }
    }
    // Stern castle.
    for dx in -6..=-4_i32 {
        for dz in -1..=1_i32 {
            set_world(col, cx, cz, wx + dx, base_y + 2, wz + dz, plank(rng));
        }
    }
    // Broken mast (beached wrecks lose the top section).
    let mast_top = if beached { 2 } else { 5 };
    for dy in 0..=mast_top {
        set_world(col, cx, cz, wx + 1, base_y + dy, wz, palette.oak_log);
    }
    if !beached {
        for dz in -1..=1_i32 {
            set_world(col, cx, cz, wx + 1, base_y + 4, wz + dz, palette.oak_planks);
        }
    }
    set_world(col, cx, cz, wx + 4, base_y + 1, wz, palette.chest);
}

/// Procedural ocean ruin: broken stone-brick walls (cold: cobble/mossy;
/// warm: sand-dusted) around a chest. Heights/damage come from the
/// caller-seeded `rng`, so chunk rebuilds are identical.
#[allow(clippy::too_many_arguments)]
fn build_ocean_ruin(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    wx: i32,
    base_y: i32,
    wz: i32,
    palette: &StructurePalette,
    rng: &mut Xoroshiro128PlusPlus,
    cold: bool,
) {
    let (wall_main, wall_alt, accent) = if cold {
        (
            palette.cobblestone,
            palette.mossy_cobblestone,
            palette.stone_bricks,
        )
    } else {
        (palette.stone_bricks, palette.cobblestone, palette.sand)
    };
    for dx in -6..=6_i32 {
        for dz in -5..=5_i32 {
            set_world(col, cx, cz, wx + dx, base_y, wz + dz, palette.stone_bricks);
        }
    }
    for dx in -6..=6_i32 {
        for dz in -5..=5_i32 {
            let edge = dx.abs() == 6 || dz.abs() == 5;
            if !edge {
                continue;
            }
            let height = 1 + (rng.next_int_bounded(3) as i32);
            for dy in 1..=height {
                let block = if rng.next_float() < 0.3 {
                    wall_alt
                } else if rng.next_float() < 0.15 {
                    accent
                } else {
                    wall_main
                };
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, block);
            }
        }
    }
    // One taller broken corner tower.
    for dx in 5..=6_i32 {
        for dz in -5..=-4_i32 {
            for dy in 1..=4 {
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, wall_main);
            }
        }
    }
    set_world(col, cx, cz, wx, base_y + 1, wz, palette.chest);
}

/// Procedural pillager outpost watchtower fallback (used when no
/// watchtower template resolves): stone-brick tower, plank floors,
/// stepped dark-oak roof and a chest.
fn build_pillager_outpost(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    wx: i32,
    base_y: i32,
    wz: i32,
    palette: &StructurePalette,
) {
    for dy in 0..10 {
        for dx in -3..=3_i32 {
            for dz in -3..=3_i32 {
                let edge = dx.abs() == 3 || dz.abs() == 3;
                if edge {
                    set_world(
                        col,
                        cx,
                        cz,
                        wx + dx,
                        base_y + dy,
                        wz + dz,
                        palette.stone_bricks,
                    );
                } else if dy == 0 || dy == 5 || dy == 9 {
                    set_world(
                        col,
                        cx,
                        cz,
                        wx + dx,
                        base_y + dy,
                        wz + dz,
                        palette.oak_planks,
                    );
                }
            }
        }
    }
    for (dy, half) in [(10, 3), (11, 2), (12, 1)] {
        for dx in -half..=half {
            for dz in -half..=half {
                set_world(
                    col,
                    cx,
                    cz,
                    wx + dx,
                    base_y + dy,
                    wz + dz,
                    palette.dark_oak_planks,
                );
            }
        }
    }
    // Door gap in the south wall, cage nook and loot chests.
    for dy in 1..=2 {
        set_world(col, cx, cz, wx, base_y + dy, wz + 3, palette.air);
    }
    set_world(col, cx, cz, wx - 2, base_y + 6, wz - 2, palette.chest);
    set_world(col, cx, cz, wx + 2, base_y + 1, wz + 2, palette.chest);
}

/// One building slot of a jigsaw-lite village assembly: offset from the
/// village origin plus the deterministic template/transform draws.
#[derive(Debug, Clone, Copy)]
struct VillageBuilding {
    offset_x: i32,
    offset_z: i32,
    template_draw: u64,
    rotation: u32,
    mirror: u32,
}

/// Deterministic village layout (jigsaw-lite, spec §7 agent-1 scope
/// note): a well at the origin street crossing plus 3–5 buildings in
/// fixed slots flanking two streets. Slot subset and per-building draws
/// come from a dedicated salt stream, so adding slots never disturbs
/// placement/template-choice streams elsewhere.
fn village_layout(seed: i64, rx: i32, rz: i32) -> Vec<VillageBuilding> {
    const SLOTS: [(i32, i32); 6] = [
        (-18, -10),
        (-18, 10),
        (18, -10),
        (18, 10),
        (0, -22),
        (0, 22),
    ];
    let mut rng =
        Xoroshiro128PlusPlus::from_seed(
            region_seed(seed, rx, rz, STRUCTURE_VILLAGE_ASSEMBLY_SALT) as i64
        );
    let mut order: Vec<(i32, i32)> = SLOTS.to_vec();
    // Fisher–Yates with the layout stream.
    for i in (1..order.len()).rev() {
        let j = rng.next_int_bounded((i + 1) as u32) as usize;
        order.swap(i, j);
    }
    let extras = 2 + rng.next_int_bounded(3) as usize; // 2..=4 of 6 slots
    let mut buildings = vec![VillageBuilding {
        offset_x: 0,
        offset_z: 0,
        template_draw: rng.next_long(),
        rotation: rng.next_int_bounded(4),
        mirror: rng.next_int_bounded(3),
    }];
    for &(ox, oz) in order.iter().take(extras) {
        buildings.push(VillageBuilding {
            offset_x: ox,
            offset_z: oz,
            template_draw: rng.next_long(),
            rotation: rng.next_int_bounded(4),
            mirror: rng.next_int_bounded(3),
        });
    }
    buildings
}

/// Public layout probe: building offsets (blocks from the village
/// origin) for the village starting in region `(rx, rz)`. Always ≥3
/// buildings (origin house + at least two street houses).
#[must_use]
pub fn village_building_offsets(seed: i64, rx: i32, rz: i32) -> Vec<(i32, i32)> {
    village_layout(seed, rx, rz)
        .iter()
        .map(|b| (b.offset_x, b.offset_z))
        .collect()
}

/// Half extents of one village house piece: the 9×7 shell plus its roof
/// overhang (`hx + 1`, `hz + 1` in [`build_village_house`]).
const VILLAGE_HOUSE_HALF_X: i32 = 5;
const VILLAGE_HOUSE_HALF_Z: i32 = 4;

/// Salt for the deterministic jigsaw assembly stream.
const STRUCTURE_JIGSAW_SALT: u64 = 0x5354_5255_4354_0020;
/// Hard assembly limits: bounded depth and piece count per structure start.
const JIGSAW_MAX_DEPTH: u32 = 5;
const JIGSAW_MAX_PIECES: usize = 8;

/// Horizontal/vertical connector facing of a jigsaw block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JigsawDirection {
    North,
    East,
    South,
    West,
    Up,
    Down,
}

impl JigsawDirection {
    /// Facing named in a jigsaw block entity's `facing` field.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "north" => Self::North,
            "east" => Self::East,
            "south" => Self::South,
            "west" => Self::West,
            "up" => Self::Up,
            "down" => Self::Down,
            _ => return None,
        })
    }

    /// Unit vector of the facing.
    #[must_use]
    pub fn vector(self) -> [i32; 3] {
        match self {
            Self::North => [0, 0, -1],
            Self::East => [1, 0, 0],
            Self::South => [0, 0, 1],
            Self::West => [-1, 0, 0],
            Self::Up => [0, 1, 0],
            Self::Down => [0, -1, 0],
        }
    }

    /// Inverse of [`Self::vector`].
    #[must_use]
    pub fn from_vector(v: [i32; 3]) -> Option<Self> {
        Self::ALL.iter().copied().find(|d| d.vector() == v)
    }

    /// Every direction, in a fixed order.
    pub const ALL: [Self; 6] = [
        Self::North,
        Self::East,
        Self::South,
        Self::West,
        Self::Up,
        Self::Down,
    ];

    /// The facing pointing back at this one.
    #[must_use]
    pub fn opposite(self) -> Self {
        match self {
            Self::North => Self::South,
            Self::South => Self::North,
            Self::East => Self::West,
            Self::West => Self::East,
            Self::Up => Self::Down,
            Self::Down => Self::Up,
        }
    }

    /// Facing after the piece is rotated (mirror is applied first by
    /// [`Self::mirrored`]).
    #[must_use]
    pub fn rotated(self, rotation: Rotation) -> Self {
        let [x, y, z] = self.vector();
        let [x, z] = match rotation {
            Rotation::None => [x, z],
            Rotation::Clockwise90 => [-z, x],
            Rotation::Clockwise180 => [-x, -z],
            Rotation::CounterClockwise90 => [z, -x],
        };
        Self::from_vector([x, y, z]).unwrap_or(self)
    }

    /// Facing after the piece is mirrored.
    #[must_use]
    pub fn mirrored(self, mirror: Mirror) -> Self {
        let [x, y, z] = self.vector();
        let [x, z] = match mirror {
            Mirror::None => [x, z],
            Mirror::LeftRight => [-x, z],
            Mirror::FrontBack => [x, -z],
        };
        Self::from_vector([x, y, z]).unwrap_or(self)
    }
}

/// How strictly a jigsaw connector must line up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JigsawJoint {
    /// Target piece may roll around the connector axis to line up.
    Rollable,
    /// Target piece must already face the opposite way (no rolling).
    Aligned,
}

/// One jigsaw connector extracted from a template's `minecraft:jigsaw`
/// block entity (`name`/`target`/`pool`/`joint`/`facing`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JigsawConnector {
    /// Template-local position of the jigsaw block.
    pub pos: [i32; 3],
    /// Outward facing of the connector.
    pub facing: JigsawDirection,
    /// This connector's name (matched by another connector's `target`).
    pub name: String,
    /// Name of the connector this one wants to attach to.
    pub target: String,
    /// Template pool to draw the next piece from.
    pub pool: String,
    /// Joint strictness.
    pub joint: JigsawJoint,
}

/// One piece placed by jigsaw assembly.
#[derive(Debug, Clone, PartialEq)]
pub struct JigsawPiece {
    /// Template key in the resolved template map.
    pub template: String,
    /// Piece origin relative to the structure origin.
    pub origin: [i32; 3],
    /// Piece rotation.
    pub rotation: Rotation,
    /// Piece mirror (always [`Mirror::None`] for jigsaw pieces today).
    pub mirror: Mirror,
    /// Piece bounding box in assembly space (Y is template-relative).
    pub bounds: BoundingBox,
    /// Assembly depth (root is 0).
    pub depth: u32,
}

/// Deterministic jigsaw assembly result for one structure start.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct JigsawAssembly {
    /// Placed pieces in placement order (root first).
    pub pieces: Vec<JigsawPiece>,
    /// Connectors that attached a piece.
    pub attached: usize,
    /// Candidate pieces rejected because they overlapped a placed piece.
    pub rejected_collisions: usize,
    /// Connectors rejected by the depth limit.
    pub rejected_depth: usize,
}

/// Jigsaw connectors of one template, in deterministic order.
#[must_use]
pub fn template_jigsaw_connectors(template: &ResolvedStructureTemplate) -> Vec<JigsawConnector> {
    let mut connectors: Vec<JigsawConnector> = template
        .block_entities
        .iter()
        .filter_map(|(pos, nbt)| {
            let NbtTag::Compound(map) = nbt else {
                return None;
            };
            let string = |key: &str| match map.get(key) {
                Some(NbtTag::String(value)) => Some(value.clone()),
                _ => None,
            };
            if string("id").as_deref() != Some("minecraft:jigsaw") {
                return None;
            }
            Some(JigsawConnector {
                pos: *pos,
                facing: JigsawDirection::from_name(&string("facing")?)?,
                name: string("name").unwrap_or_default(),
                target: string("target").unwrap_or_default(),
                pool: string("pool").unwrap_or_default(),
                joint: match string("joint").as_deref() {
                    Some("aligned") => JigsawJoint::Aligned,
                    _ => JigsawJoint::Rollable,
                },
            })
        })
        .collect();
    connectors.sort_by(|a, b| {
        (
            a.pos,
            a.facing as u8,
            &a.name,
            &a.target,
            &a.pool,
            a.joint as u8,
        )
            .cmp(&(
                b.pos,
                b.facing as u8,
                &b.name,
                &b.target,
                &b.pool,
                b.joint as u8,
            ))
    });
    connectors
}

/// Templates that can fill `pool`, in deterministic order.
///
/// Pool membership JSON is not loaded by the datapack, so elements are
/// matched by template-key prefix (`village/plains/houses/...` for
/// `minecraft:village/plains/houses`); when no key matches, every template
/// is offered so assembly still terminates with something.
#[must_use]
fn jigsaw_pool_elements(
    templates: &BTreeMap<String, ResolvedStructureTemplate>,
    pool: &str,
) -> Vec<String> {
    let bare = pool.strip_prefix("minecraft:").unwrap_or(pool);
    let prefix = format!("{bare}/");
    let mut out: Vec<String> = templates
        .keys()
        .filter(|key| {
            let key = key.strip_prefix("minecraft:").unwrap_or(key);
            key.starts_with(&prefix)
        })
        .cloned()
        .collect();
    if out.is_empty() {
        out = templates.keys().cloned().collect();
    }
    out.sort();
    out.dedup();
    out
}

/// Bounding box of a template placed at `origin` with `rotation`.
#[must_use]
fn jigsaw_piece_bounds(
    template: &ResolvedStructureTemplate,
    origin: [i32; 3],
    rotation: Rotation,
) -> BoundingBox {
    let size = rotation.rotated_size(template.size);
    BoundingBox {
        min_x: origin[0],
        min_y: origin[1],
        min_z: origin[2],
        max_x: origin[0].saturating_add(size[0] - 1),
        max_y: origin[1].saturating_add(size[1] - 1),
        max_z: origin[2].saturating_add(size[2] - 1),
    }
}

/// Whether two assembled pieces overlap by more than their shared connector
/// block (boxes shrunk by one on every side must still intersect).
#[must_use]
fn jigsaw_pieces_conflict(a: BoundingBox, b: BoundingBox) -> bool {
    let shrink = |box_: BoundingBox| BoundingBox {
        min_x: box_.min_x + 1,
        min_y: box_.min_y + 1,
        min_z: box_.min_z + 1,
        max_x: box_.max_x - 1,
        max_y: box_.max_y - 1,
        max_z: box_.max_z - 1,
    };
    shrink(a).intersects(shrink(b))
}

/// Deterministic jigsaw assembly for one structure start.
///
/// Starts from an element of the first non-empty root pool, then repeatedly
/// attaches pieces: for each pending connector (fixed frontier order) it
/// draws an element from the connector's target pool with the region-seeded
/// stream, matches a connector by name, tries rotations in a drawn order,
/// and skips candidates that collide with already-placed pieces or leave
/// `envelope`. Depth and piece count are hard-capped, so cost is bounded by
/// `max_pieces × connectors × rotations` regardless of world position.
#[must_use]
#[allow(clippy::too_many_arguments)]
fn assemble_jigsaw(
    seed: i64,
    rx: i32,
    rz: i32,
    templates: &BTreeMap<String, ResolvedStructureTemplate>,
    root_pools: &[&str],
    envelope: Option<BoundingBox>,
    max_depth: u32,
    max_pieces: usize,
) -> JigsawAssembly {
    let mut assembly = JigsawAssembly::default();
    if templates.is_empty() || max_pieces == 0 {
        return assembly;
    }
    let mut rng =
        Xoroshiro128PlusPlus::from_seed(region_seed(seed, rx, rz, STRUCTURE_JIGSAW_SALT) as i64);
    let root_pool = root_pools
        .iter()
        .copied()
        .find(|pool| !jigsaw_pool_elements(templates, pool).is_empty())
        .unwrap_or("");
    let root_elements = jigsaw_pool_elements(templates, root_pool);
    if root_elements.is_empty() {
        return assembly;
    }
    let root_key = &root_elements[rng.next_int_bounded(root_elements.len() as u32) as usize];
    let root_template = &templates[root_key];
    let root_rotation = Rotation::ALL[rng.next_int_bounded(4) as usize];
    let root_bounds = jigsaw_piece_bounds(root_template, [0, 0, 0], root_rotation);
    if envelope.is_some_and(|envelope| !envelope.contains(root_bounds)) {
        return assembly;
    }
    assembly.pieces.push(JigsawPiece {
        template: root_key.clone(),
        origin: [0, 0, 0],
        rotation: root_rotation,
        mirror: Mirror::None,
        bounds: root_bounds,
        depth: 0,
    });
    // (piece index, connector index, depth of the connector's piece)
    let mut frontier: std::collections::VecDeque<(usize, usize, u32)> =
        std::collections::VecDeque::new();
    for connector_index in 0..template_jigsaw_connectors(root_template).len() {
        frontier.push_back((0, connector_index, 0));
    }
    while let Some((piece_index, connector_index, depth)) = frontier.pop_front() {
        if assembly.pieces.len() >= max_pieces {
            break;
        }
        if depth >= max_depth {
            assembly.rejected_depth += 1;
            continue;
        }
        let piece = &assembly.pieces[piece_index];
        let piece_template = &templates[&piece.template];
        let connectors = template_jigsaw_connectors(piece_template);
        let Some(source) = connectors.get(connector_index) else {
            continue;
        };
        let source_local = transform_template_offset(
            source.pos,
            piece_template.size,
            piece.rotation,
            piece.mirror,
        );
        let source_pos = [
            piece.origin[0] + source_local[0],
            piece.origin[1] + source_local[1],
            piece.origin[2] + source_local[2],
        ];
        let source_facing = source.facing.mirrored(piece.mirror).rotated(piece.rotation);
        if source.target.is_empty() && source.pool.is_empty() {
            continue;
        }
        let pool = if source.pool.is_empty() {
            source.target.clone()
        } else {
            source.pool.clone()
        };
        let elements = jigsaw_pool_elements(templates, &pool);
        if elements.is_empty() {
            continue;
        }
        let draw = rng.next_int_bounded(elements.len() as u32) as usize;
        let roll = rng.next_int_bounded(4) as usize;
        'candidates: for attempt in 0..elements.len() {
            let key = &elements[(draw + attempt) % elements.len()];
            let candidate = &templates[key];
            let candidate_connectors = template_jigsaw_connectors(candidate);
            let matching: Vec<&JigsawConnector> = candidate_connectors
                .iter()
                .filter(|connector| source.target.is_empty() || connector.name == source.target)
                .collect();
            for connector in matching {
                for rotation_step in 0..4 {
                    let rotation = Rotation::ALL[(roll + rotation_step) % 4];
                    let target_facing = connector.facing.rotated(rotation);
                    if target_facing != source_facing.opposite() {
                        continue;
                    }
                    if source.joint == JigsawJoint::Aligned
                        && connector.facing != source_facing.opposite()
                    {
                        continue;
                    }
                    let target_local = transform_template_offset(
                        connector.pos,
                        candidate.size,
                        rotation,
                        Mirror::None,
                    );
                    let origin = [
                        source_pos[0] - target_local[0],
                        source_pos[1] - target_local[1],
                        source_pos[2] - target_local[2],
                    ];
                    let bounds = jigsaw_piece_bounds(candidate, origin, rotation);
                    if envelope.is_some_and(|envelope| !envelope.contains(bounds)) {
                        continue;
                    }
                    if assembly
                        .pieces
                        .iter()
                        .any(|placed| jigsaw_pieces_conflict(placed.bounds, bounds))
                    {
                        assembly.rejected_collisions += 1;
                        continue;
                    }
                    let new_index = assembly.pieces.len();
                    assembly.pieces.push(JigsawPiece {
                        template: key.clone(),
                        origin,
                        rotation,
                        mirror: Mirror::None,
                        bounds,
                        depth: depth + 1,
                    });
                    assembly.attached += 1;
                    for next in 0..candidate_connectors.len() {
                        frontier.push_back((new_index, next, depth + 1));
                    }
                    break 'candidates;
                }
            }
        }
    }
    assembly
}

/// Village well: cobble ring, corner posts and a plank cap at the origin.
fn build_village_well(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    wx: i32,
    base_y: i32,
    wz: i32,
    palette: &StructurePalette,
) {
    for dx in -1..=1_i32 {
        for dz in -1..=1_i32 {
            if dx == 0 && dz == 0 {
                set_world(col, cx, cz, wx + dx, base_y, wz + dz, palette.air);
                continue;
            }
            set_world(col, cx, cz, wx + dx, base_y, wz + dz, palette.cobblestone);
        }
    }
    for (dx, dz) in [(-1, -1), (-1, 1), (1, -1), (1, 1)] {
        for dy in 1..=2 {
            set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, palette.oak_log);
        }
    }
    for dx in -1..=1_i32 {
        set_world(col, cx, cz, wx + dx, base_y + 3, wz, palette.oak_planks);
        set_world(col, cx, cz, wx, base_y + 3, wz + dx, palette.oak_planks);
    }
}

/// One code-built village house (9×7): plank floor, walled shell with a
/// door facing the village centre, stepped roof, and a crafting table
/// (furnace in alternate houses) so houses are probeable in tests.
/// Materials follow the village folder.
#[allow(clippy::too_many_arguments)]
fn build_village_house(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    wx: i32,
    base_y: i32,
    wz: i32,
    palette: &StructurePalette,
    folder: &str,
    door_toward_origin: (i32, i32),
    with_furnace: bool,
) {
    let (wall, roof, log) = match folder {
        "desert" => (palette.sandstone, palette.sandstone, palette.oak_log),
        "snowy" => (palette.spruce_log, palette.snow_block, palette.spruce_log),
        "taiga" => (
            palette.spruce_log,
            palette.dark_oak_planks,
            palette.spruce_log,
        ),
        "savanna" => (palette.oak_planks, palette.dark_oak_planks, palette.oak_log),
        _ => (palette.oak_planks, palette.dark_oak_planks, palette.oak_log),
    };
    let (hx, hz) = (4_i32, 3_i32);
    for dx in -hx..=hx {
        for dz in -hz..=hz {
            set_world(col, cx, cz, wx + dx, base_y, wz + dz, palette.oak_planks);
        }
    }
    for dy in 1..=3 {
        for dx in -hx..=hx {
            for dz in -hz..=hz {
                let edge = dx.abs() == hx || dz.abs() == hz;
                if !edge {
                    continue;
                }
                let corner = dx.abs() == hx && dz.abs() == hz;
                // Door wall faces the village centre: the wall whose
                // offset has the same sign as the toward-origin vector,
                // at its centre column.
                let on_door_wall =
                    door_toward_origin.0.signum() * dx + door_toward_origin.1.signum() * dz > 0
                        && (if door_toward_origin.0 != 0 {
                            dz == 0
                        } else {
                            dx == 0
                        });
                let door = on_door_wall && dy <= 2;
                let window = dy == 2 && !corner && !door && (dx == 0 || dz == 0);
                if door {
                    continue;
                }
                let block = if window {
                    palette.glass
                } else if corner {
                    log
                } else {
                    wall
                };
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, block);
            }
        }
    }
    for (dy, (ix, iz)) in [(4, (hx + 1, hz + 1)), (5, (hx, hz)), (6, (hx - 2, hz - 1))] {
        for dx in -ix..=ix {
            for dz in -iz..=iz {
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, roof);
            }
        }
    }
    set_world(
        col,
        cx,
        cz,
        wx - hx + 1,
        base_y + 1,
        wz - hz + 1,
        palette.crafting_table,
    );
    if with_furnace {
        set_world(
            col,
            cx,
            cz,
            wx + hx - 1,
            base_y + 1,
            wz - hz + 1,
            palette.furnace,
        );
    }
    set_world(
        col,
        cx,
        cz,
        wx + hx - 1,
        base_y + 1,
        wz + hz - 1,
        palette.chest,
    );
}

/// Procedural woodland mansion shell: two-floor dark-oak/stone-brick
/// hall (33×25) with partitioned rooms, glass windows, loot chests and
/// a crafting table. Vanilla-scale jigsaw assembly is out of scope; this
/// is the bounded shell+loot increment (spec §1 nice-to-have).
fn build_woodland_mansion(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    wx: i32,
    base_y: i32,
    wz: i32,
    palette: &StructurePalette,
) {
    let (hx, hz) = (16_i32, 12_i32);
    // Carve interior, then floors.
    for dy in 1..=9 {
        for dx in -hx..=hx {
            for dz in -hz..=hz {
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, palette.air);
            }
        }
    }
    for dx in -hx..=hx {
        for dz in -hz..=hz {
            set_world(
                col,
                cx,
                cz,
                wx + dx,
                base_y,
                wz + dz,
                palette.dark_oak_planks,
            );
            if !(dx == 2 && dz == 2) {
                // Ladder hole in the mid floor.
                set_world(
                    col,
                    cx,
                    cz,
                    wx + dx,
                    base_y + 5,
                    wz + dz,
                    palette.dark_oak_planks,
                );
            }
        }
    }
    // Perimeter walls with corner logs and window bands.
    for dy in 1..=9 {
        for dx in -hx..=hx {
            for dz in -hz..=hz {
                let edge = dx.abs() == hx || dz.abs() == hz;
                if !edge {
                    continue;
                }
                let corner = dx.abs() == hx && dz.abs() == hz;
                let door = dz == hz && (-1..=0).contains(&dx) && dy <= 2;
                if door {
                    continue;
                }
                let window = (dy == 3 || dy == 7) && !corner && (dx % 8 == 0 || dz % 8 == 0);
                let block = if window {
                    palette.glass
                } else if corner {
                    palette.dark_oak_log
                } else if dy % 5 == 0 {
                    palette.stone_bricks
                } else {
                    palette.dark_oak_planks
                };
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, block);
            }
        }
    }
    // Interior partitions with door gaps (ground and upper floor).
    for dy in [1_i32, 6] {
        for dz in -hz..=hz {
            if dz == 0 {
                continue;
            }
            set_world(
                col,
                cx,
                cz,
                wx,
                base_y + dy,
                wz + dz,
                palette.dark_oak_planks,
            );
            set_world(
                col,
                cx,
                cz,
                wx,
                base_y + dy + 1,
                wz + dz,
                palette.dark_oak_planks,
            );
        }
        for dx in -hx..=hx {
            if dx == 0 {
                continue;
            }
            set_world(
                col,
                cx,
                cz,
                wx + dx,
                base_y + dy,
                wz,
                palette.dark_oak_planks,
            );
            set_world(
                col,
                cx,
                cz,
                wx + dx,
                base_y + dy + 1,
                wz,
                palette.dark_oak_planks,
            );
        }
    }
    // Stepped roof.
    for (dy, (ix, iz)) in [
        (10, (hx + 1, hz + 1)),
        (11, (hx - 2, hz - 1)),
        (12, (hx - 5, hz - 3)),
    ] {
        for dx in -ix..=ix {
            for dz in -iz..=iz {
                set_world(
                    col,
                    cx,
                    cz,
                    wx + dx,
                    base_y + dy,
                    wz + dz,
                    palette.dark_oak_planks,
                );
            }
        }
    }
    for (dx, dz) in [(-12, -8), (12, -8), (-12, 8), (12, 8)] {
        set_world(col, cx, cz, wx + dx, base_y + 1, wz + dz, palette.chest);
    }
    set_world(
        col,
        cx,
        cz,
        wx - 8,
        base_y + 6,
        wz + 8,
        palette.crafting_table,
    );
}

/// Procedural trail ruins: a partially buried stone-brick tower ruin
/// (19×15) — walls rise from below grade, erode with height, and the
/// floor holds rubble and one chest.
#[allow(clippy::too_many_arguments)]
fn build_trail_ruins(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    wx: i32,
    base_y: i32,
    wz: i32,
    palette: &StructurePalette,
    rng: &mut Xoroshiro128PlusPlus,
) {
    let (hx, hz) = (9_i32, 7_i32);
    for dx in -hx..=hx {
        for dz in -hz..=hz {
            set_world(col, cx, cz, wx + dx, base_y, wz + dz, palette.cobblestone);
            set_world(col, cx, cz, wx + dx, base_y + 1, wz + dz, palette.air);
            if dx.abs() == hx || dz.abs() == hz {
                let height = 3 + (rng.next_int_bounded(4) as i32);
                for dy in 1..=height {
                    let block = if rng.next_float() < 0.35 {
                        palette.mossy_cobblestone
                    } else {
                        palette.stone_bricks
                    };
                    set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, block);
                }
            }
        }
    }
    for (dx, dz) in [(3, 2), (-4, -1), (0, 5)] {
        set_world(
            col,
            cx,
            cz,
            wx + dx,
            base_y + 1,
            wz + dz,
            palette.cobblestone,
        );
    }
    set_world(col, cx, cz, wx, base_y + 1, wz, palette.chest);
}

/// Procedural trial-chamber shell: buried stone-brick hall (33×25×7)
/// with pillars, spawner blocks (stand-ins until a `trial_spawner`
/// palette state exists), vault gold accents and chests. Carved out of
/// the rock like the stronghold portal room.
fn build_trial_chambers(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    wx: i32,
    base_y: i32,
    wz: i32,
    palette: &StructurePalette,
) {
    let (hx, hz) = (16_i32, 12_i32);
    for dy in 0..=6 {
        for dx in -hx..=hx {
            for dz in -hz..=hz {
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, palette.air);
            }
        }
    }
    // South corridor stub.
    for dz in 13..=18 {
        for dx in -1..=1 {
            for dy in 0..=3 {
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, palette.air);
            }
        }
    }
    for dx in -hx..=hx {
        for dz in -hz..=hz {
            set_world(col, cx, cz, wx + dx, base_y, wz + dz, palette.stone_bricks);
            set_world(
                col,
                cx,
                cz,
                wx + dx,
                base_y + 6,
                wz + dz,
                palette.stone_bricks,
            );
            let edge = dx.abs() == hx || dz.abs() == hz;
            if edge {
                for dy in 1..=5 {
                    if dz == hz && dx == 0 && dy <= 2 {
                        continue;
                    }
                    set_world(
                        col,
                        cx,
                        cz,
                        wx + dx,
                        base_y + dy,
                        wz + dz,
                        palette.stone_bricks,
                    );
                }
            }
        }
    }
    for (dx, dz) in [(-8, -6), (8, -6), (-8, 6), (8, 6), (-8, 0), (8, 0)] {
        for dy in 1..=5 {
            set_world(
                col,
                cx,
                cz,
                wx + dx,
                base_y + dy,
                wz + dz,
                palette.cobblestone,
            );
        }
    }
    set_world(col, cx, cz, wx, base_y + 1, wz, palette.spawner);
    set_world(col, cx, cz, wx - 8, base_y + 1, wz, palette.spawner);
    set_world(col, cx, cz, wx + 8, base_y + 1, wz, palette.spawner);
    for (dx, dz) in [(-14, -10), (14, -10), (-14, 10), (14, 10)] {
        set_world(
            col,
            cx,
            cz,
            wx + dx,
            base_y + 1,
            wz + dz,
            palette.gold_block,
        );
    }
    set_world(col, cx, cz, wx - 4, base_y + 1, wz - 10, palette.chest);
    set_world(col, cx, cz, wx + 4, base_y + 1, wz + 10, palette.chest);
}

/// Procedural ancient-city shell: deep sculk-floored hall (41×33×8) with
/// deepslate/stone-brick walls, sculk accents in lieu of sensor/shrieker
/// states (none exist in the worldgen palette yet), a spawner and two
/// chests.
#[allow(clippy::too_many_arguments)]
fn build_ancient_city(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    wx: i32,
    base_y: i32,
    wz: i32,
    palette: &StructurePalette,
    rng: &mut Xoroshiro128PlusPlus,
) {
    let (hx, hz) = (20_i32, 16_i32);
    for dy in 0..=7 {
        for dx in -hx..=hx {
            for dz in -hz..=hz {
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, palette.air);
            }
        }
    }
    for dx in -hx..=hx {
        for dz in -hz..=hz {
            let floor = if rng.next_float() < 0.25 {
                palette.sculk
            } else {
                palette.deepslate
            };
            set_world(col, cx, cz, wx + dx, base_y, wz + dz, floor);
            set_world(col, cx, cz, wx + dx, base_y + 7, wz + dz, palette.deepslate);
            let edge = dx.abs() == hx || dz.abs() == hz;
            if edge {
                for dy in 1..=6 {
                    if dz == hz && (-1..=0).contains(&dx) && dy <= 2 {
                        continue;
                    }
                    let block = if rng.next_float() < 0.2 {
                        palette.sculk
                    } else {
                        palette.deepslate
                    };
                    set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, block);
                }
            }
        }
    }
    // Pillars with sculk caps.
    for (dx, dz) in [(-12, -9), (12, -9), (-12, 9), (12, 9), (0, -9), (0, 9)] {
        for dy in 1..=6 {
            let block = if dy == 6 {
                palette.sculk
            } else {
                palette.stone_bricks
            };
            set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, block);
        }
    }
    set_world(col, cx, cz, wx, base_y + 1, wz, palette.spawner);
    set_world(col, cx, cz, wx, base_y + 1, wz - 1, palette.sculk);
    set_world(col, cx, cz, wx - 15, base_y + 1, wz + 12, palette.chest);
    set_world(col, cx, cz, wx + 15, base_y + 1, wz - 12, palette.chest);
}

/// Salt for the mineshaft frequency roll (spacing-1 set).
const STRUCTURE_MINESHAFT_SALT: u64 = 0x5354_5255_4354_0006;

/// Carves one mineshaft cell to air unless it is bedrock.
fn carve_mineshaft_cell(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    wx: i32,
    wy: i32,
    wz: i32,
    palette: &StructurePalette,
) {
    let (lx, lz) = (wx - cx * 16, wz - cz * 16);
    if (0..16).contains(&lx)
        && (0..16).contains(&lz)
        && (MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1).contains(&wy)
        && col.get_block(lx as usize, wy, lz as usize) != palette.bedrock
    {
        col.set_block(lx as usize, wy, lz as usize, palette.air);
    }
}

/// Procedural mineshaft: a 3-wide, 3-high main corridor with oak support
/// pillars and beams every five blocks, two side branches, and an
/// occasional chest at a branch end. Rails and fences are not modelled.
/// The mesa variant swaps oak supports for spruce and adds orange
/// terracotta beams. Tunnels carve through any non-bedrock block, clipped
/// to the generating chunk like template stamps; a shaft whose origin is
/// in this chunk does not deterministically continue into neighbours
/// (documented approximation — vanilla shafts are generated per-region).
#[allow(clippy::too_many_arguments)]
fn build_mineshaft(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    wx: i32,
    base_y: i32,
    wz: i32,
    palette: &StructurePalette,
    rng: &mut Xoroshiro128PlusPlus,
    mesa: bool,
) {
    let (support_log, beam) = if mesa {
        (palette.spruce_log, palette.orange_terracotta)
    } else {
        (palette.oak_log, palette.oak_planks)
    };
    let along_x = rng.next_float() < 0.5;
    let at = |along: i32, perp: i32| {
        if along_x {
            (wx + along, wz + perp)
        } else {
            (wx + perp, wz + along)
        }
    };
    for t in -8..16 {
        for p in -1..=1 {
            for dy in 0..3 {
                let (x, z) = at(t, p);
                carve_mineshaft_cell(col, cx, cz, x, base_y + dy, z, palette);
            }
        }
    }
    for t in (-5..20).step_by(5) {
        for side in [-1, 1] {
            let (x, z) = at(t, side);
            for dy in 0..3 {
                set_world(col, cx, cz, x, base_y + dy, z, support_log);
            }
        }
        for p in -1..=1 {
            let (x, z) = at(t, p);
            set_world(col, cx, cz, x, base_y + 2, z, beam);
        }
    }
    for _ in 0..2 {
        let t0 = -4 + rng.next_int_bounded(16) as i32;
        let side = if rng.next_float() < 0.5 { -1 } else { 1 };
        let len = 6 + rng.next_int_bounded(7) as i32;
        for s in 0..len {
            for p in -1..=1 {
                for dy in 0..3 {
                    let (x, z) = at(t0 + p, side * (2 + s));
                    carve_mineshaft_cell(col, cx, cz, x, base_y + dy, z, palette);
                }
            }
        }
        if rng.next_float() < 0.5 {
            let (x, z) = at(t0, side * (1 + len));
            set_world(col, cx, cz, x, base_y, z, palette.chest);
        }
    }
}

/// Procedural ocean monument: a 57×57 prismarine platform on the ocean
/// floor carrying a hollow main hall (33×33, sea-lantern studded brick
/// roof), four corner towers with stepped dark-prismarine caps and
/// lantern finials, and four wing boxes. This approximates the vanilla
/// monument's massing and materials only — interior rooms, the elder
/// guardian chamber and guardian spawns are not modelled. Interiors are
/// carved air (the monument is hollow), so the builder overwrites
/// terrain and water alike.
#[allow(clippy::too_many_arguments)]
fn build_ocean_monument(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    wx: i32,
    origin_y: i32,
    wz: i32,
    palette: &StructurePalette,
) {
    let base_y = (origin_y - 2).clamp(MIN_WORLD_Y + 2, MAX_WORLD_Y_MINUS_1 - 24);
    // Base platform (57×57, two layers) with a dark-prismarine trim line.
    for dy in 0..=1i32 {
        for dx in -28..=28i32 {
            for dz in -28..=28i32 {
                let block = if dy == 1 && (dx.abs() == 28 || dz.abs() == 28) {
                    palette.dark_prismarine
                } else {
                    palette.prismarine
                };
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, block);
            }
        }
    }
    // One hollow box: carve its volume, then lay floor and perimeter
    // walls (`cx/cz` here are the box centre offsets from the monument
    // centre, folded into `ox`/`oz`).
    let hollow_box =
        |col: &mut ChunkColumn, ox: i32, oz: i32, hx: i32, hz: i32, y0: i32, y1: i32, wall: u16| {
            for dy in y0..=y1 {
                for dx in -hx..=hx {
                    for dz in -hz..=hz {
                        set_world(
                            col,
                            cx,
                            cz,
                            wx + ox + dx,
                            base_y + dy,
                            wz + oz + dz,
                            palette.air,
                        );
                    }
                }
            }
            for dx in -hx..=hx {
                for dz in -hz..=hz {
                    set_world(col, cx, cz, wx + ox + dx, base_y + y0, wz + oz + dz, wall);
                    if dx.abs() == hx || dz.abs() == hz {
                        for dy in y0..=y1 {
                            set_world(col, cx, cz, wx + ox + dx, base_y + dy, wz + oz + dz, wall);
                        }
                    }
                }
            }
        };
    // Main hall and wings.
    hollow_box(col, 0, 0, 16, 16, 2, 13, palette.prismarine);
    hollow_box(col, -22, 0, 6, 8, 2, 9, palette.prismarine);
    hollow_box(col, 22, 0, 6, 8, 2, 9, palette.prismarine);
    hollow_box(col, 0, -22, 8, 6, 2, 9, palette.prismarine);
    hollow_box(col, 0, 22, 8, 6, 2, 9, palette.prismarine);
    // Hall roof: prismarine-brick slab one block wider than the hall,
    // with sea lanterns studding the grid joints.
    for dx in -17..=17 {
        for dz in -17..=17 {
            let block = if dx % 8 == 0 && dz % 8 == 0 {
                palette.sea_lantern
            } else {
                palette.prismarine_bricks
            };
            set_world(col, cx, cz, wx + dx, base_y + 14, wz + dz, block);
        }
    }
    // Wing roofs.
    for (ox, oz, hx, hz) in [(-22, 0, 6, 8), (22, 0, 6, 8), (0, -22, 8, 6), (0, 22, 8, 6)] {
        for dx in -hx..=hx {
            for dz in -hz..=hz {
                set_world(
                    col,
                    cx,
                    cz,
                    wx + ox + dx,
                    base_y + 10,
                    wz + oz + dz,
                    palette.prismarine_bricks,
                );
            }
        }
    }
    // Corner towers with stepped caps and lantern finials.
    for (ox, oz) in [(-22, -22), (-22, 22), (22, -22), (22, 22)] {
        hollow_box(col, ox, oz, 5, 5, 2, 17, palette.prismarine);
        for (dy, half) in [(18, 5), (19, 3), (20, 1)] {
            for dx in -half..=half {
                for dz in -half..=half {
                    set_world(
                        col,
                        cx,
                        cz,
                        wx + ox + dx,
                        base_y + dy,
                        wz + oz + dz,
                        palette.dark_prismarine,
                    );
                }
            }
        }
        set_world(
            col,
            cx,
            cz,
            wx + ox,
            base_y + 21,
            wz + oz,
            palette.sea_lantern,
        );
    }
    // Sea-lantern studs in the hall walls at mid-height.
    for along in (-16..=16).step_by(4) {
        for (dx, dz) in [(along, -16), (along, 16), (-16, along), (16, along)] {
            set_world(
                col,
                cx,
                cz,
                wx + dx,
                base_y + 8,
                wz + dz,
                palette.sea_lantern,
            );
        }
    }
    // South entrance: gaps in the hall's south wall (wz+16) and in the
    // south wing's outer wall (wz+28), so the hall is reachable from
    // outside through the wing interior.
    for dx in -1..=1 {
        for dy in 2..=4 {
            set_world(col, cx, cz, wx + dx, base_y + dy, wz + 16, palette.air);
            set_world(col, cx, cz, wx + dx, base_y + dy, wz + 28, palette.air);
        }
    }
}

/// Procedural stronghold portal room: a carved stone-brick chamber
/// (13×11 footprint, 8 high) around a lava basin, a raised platform and
/// the 12-block end-portal frame ring (eye-less; inserting eyes and
/// activation are handled by the portal interaction code). A short
/// entrance corridor leaves the south wall. This is an approximation of
/// the vanilla portal room only — the rest of the stronghold (corridors,
/// rooms, library) is not modelled. The room is carved out of whatever
/// terrain is present, unlike the above-ground procedural builders.
fn build_stronghold_portal_room(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    wx: i32,
    base_y: i32,
    wz: i32,
    palette: &StructurePalette,
) {
    // Carve the chamber volume out of the rock. The corridor stub is
    // carved only up to its ceiling (dy3) so no void is left above it.
    for dy in 0..=7 {
        for dx in -6..=6 {
            for dz in -5..=5 {
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, palette.air);
            }
        }
    }
    for dy in 0..=3 {
        for dx in -2..=1 {
            for dz in 6..=11 {
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, palette.air);
            }
        }
    }
    let wall_block = |dx: i32, dy: i32, dz: i32| {
        if (dx.abs() == 6 && dz.abs() == 5) || (dy == 3 && (dx == 0 || dz == 0)) {
            palette.mossy_cobblestone
        } else {
            palette.stone_bricks
        }
    };
    // Floor, ceiling and perimeter walls (2-wide doorway in the south
    // wall at dy 1..=2, aligned with the corridor stub).
    for dx in -6..=6 {
        for dz in -5..=5 {
            set_world(col, cx, cz, wx + dx, base_y, wz + dz, palette.stone_bricks);
            set_world(
                col,
                cx,
                cz,
                wx + dx,
                base_y + 7,
                wz + dz,
                palette.stone_bricks,
            );
            if dx.abs() == 6 || dz.abs() == 5 {
                for dy in 1..=6 {
                    if dz == 5 && (-1..=0).contains(&dx) && dy <= 2 {
                        continue;
                    }
                    set_world(
                        col,
                        cx,
                        cz,
                        wx + dx,
                        base_y + dy,
                        wz + dz,
                        wall_block(dx, dy, dz),
                    );
                }
            }
        }
    }
    // Corridor stub: stone floor/ceiling/walls, open 2-wide bore.
    for dz in 6..=11 {
        for dx in -2..=1 {
            set_world(col, cx, cz, wx + dx, base_y, wz + dz, palette.stone_bricks);
            set_world(
                col,
                cx,
                cz,
                wx + dx,
                base_y + 3,
                wz + dz,
                palette.stone_bricks,
            );
        }
        for dy in 1..=2 {
            set_world(
                col,
                cx,
                cz,
                wx - 2,
                base_y + dy,
                wz + dz,
                palette.stone_bricks,
            );
            set_world(
                col,
                cx,
                cz,
                wx + 1,
                base_y + dy,
                wz + dz,
                palette.stone_bricks,
            );
        }
    }
    // Lava basin under the platform, one step up onto it from the south.
    for dx in -3..=3 {
        for dz in -2..=2 {
            set_world(col, cx, cz, wx + dx, base_y + 1, wz + dz, palette.lava);
        }
    }
    for dx in -1..=1 {
        set_world(
            col,
            cx,
            cz,
            wx + dx,
            base_y + 1,
            wz + 3,
            palette.stone_bricks,
        );
    }
    // Raised platform (5×5) over the basin.
    for dx in -2..=2 {
        for dz in -2..=2 {
            set_world(
                col,
                cx,
                cz,
                wx + dx,
                base_y + 2,
                wz + dz,
                palette.stone_bricks,
            );
        }
    }
    // The 12 end-portal frame blocks: three per side around the 3×3
    // opening, corners left empty (matching the portal activation ring).
    for offset in -1..=1 {
        for (fx, fz) in [(offset, -2), (offset, 2), (-2, offset), (2, offset)] {
            set_world(
                col,
                cx,
                cz,
                wx + fx,
                base_y + 3,
                wz + fz,
                palette.end_portal_frame,
            );
        }
    }
}

/// Places structures in chunk `(cx, cz)`, using datapack templates and
/// procedural builders.
///
/// Decision layer: [`structure_candidates_with_count`] resolves the
/// chunk's structure *references* (starts whose bounding box touches this
/// chunk) from the pure [`structure_start_for_chunk`] determination —
/// per-kind random-spread grids, spacing-1 frequency rolls, and the
/// stronghold ring index. This function only *stamps* the referenced
/// starts: templates from the resolved datapack when available, the
/// code-built procedural builders otherwise (pyramids, swamp hut,
/// monument, mansion, trail ruins, trial chambers, ancient city,
/// village assembly, ruined portal / shipwreck / ocean-ruin fallbacks).
/// Origin biome and origin height both come from chunk-independent
/// samplers, so a structure spilling across a chunk border uses one
/// decision and one base Y in every chunk that rebuilds it, and the
/// rebuild window is the start's own bounding-box reach
/// ([`structure_reach_chunks`]) rather than a fixed ±1/±2 scan.
#[allow(clippy::too_many_arguments)]
pub fn place_structures_in_chunk_with_templates(
    seed: i64,
    cx: i32,
    cz: i32,
    col: &mut ChunkColumn,
    biome_at: &dyn Fn(i32, i32) -> &'static str,
    height_at: &dyn Fn(i32, i32) -> i32,
    palette: &StructurePalette,
    templates: &BTreeMap<String, ResolvedStructureTemplate>,
) {
    let mut discarded = Vec::new();
    place_structures_in_chunk_with_templates_reporting(
        seed,
        cx,
        cz,
        col,
        biome_at,
        height_at,
        palette,
        templates,
        &mut discarded,
    );
}

/// [`place_structures_in_chunk_with_templates`] plus the template-entity
/// hand-off: entities placed by templates in this chunk are appended to
/// `spawns` (in deterministic stamp order). The world integration point is
/// `world_core/worldgen/vanilla/mod.rs::generate_chunk`'s structures stage
/// (line ~1374) feeding the chunk's entity list, which `anvil::ChunkColumn`
/// does not carry today (it only stores `block_entities`); entities are
/// persisted through the region `entities` list handled by
/// `world/mod.rs` and `net/mod.rs`.
#[allow(clippy::too_many_arguments)]
pub fn place_structures_in_chunk_with_templates_reporting(
    seed: i64,
    cx: i32,
    cz: i32,
    col: &mut ChunkColumn,
    biome_at: &dyn Fn(i32, i32) -> &'static str,
    height_at: &dyn Fn(i32, i32) -> i32,
    palette: &StructurePalette,
    templates: &BTreeMap<String, ResolvedStructureTemplate>,
    spawns: &mut Vec<TemplateEntitySpawn>,
) {
    let (candidates, _examined) = structure_candidates_with_count(seed, cx, cz, biome_at);
    for candidate in &candidates {
        place_candidate(
            seed, cx, cz, col, biome_at, height_at, palette, templates, candidate, spawns,
        );
    }
}

/// World positions of every block with state `state` inside chunk
/// `(cx, cz)`. Returns empty when `state` is the air state (unresolved
/// palettes must never sweep the whole sky). Generation-time only: runs
/// once per referencing chunk, never on the terrain hot path.
fn positions_of_state(
    col: &ChunkColumn,
    cx: i32,
    cz: i32,
    state: u16,
    air: u16,
) -> Vec<(i32, i32, i32)> {
    if state == air {
        return Vec::new();
    }
    let mut out = Vec::new();
    for lx in 0..16usize {
        for lz in 0..16usize {
            for wy in MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1 {
                if col.get_block(lx, wy, lz) == state {
                    out.push((cx * 16 + lx as i32, wy, cz * 16 + lz as i32));
                }
            }
        }
    }
    out
}

/// Assigns loot/spawner block entities to the chest/spawner blocks a
/// candidate stamp just placed (Wave 21). Positions already present before
/// the stamp (e.g. dungeon chests from the earlier decoration pass, or a
/// previous candidate in the same chunk) are left alone; new positions get
/// deterministic contents from [`super::loot_functions`] keyed by
/// `(seed, kind, world position)`, so cross-chunk rebuilds are identical
/// and idempotent. Covers procedural builders and template stamps alike
/// (template chests at the palette's default chest state; non-default
/// property states are not swept — see the Wave 21 report).
#[allow(clippy::too_many_arguments)]
fn assign_structure_block_entities(
    seed: i64,
    cx: i32,
    cz: i32,
    col: &mut ChunkColumn,
    palette: &StructurePalette,
    kind: StructureKind,
    centre_wx: i32,
    _centre_wz: i32,
    before_chests: &[(i32, i32, i32)],
    before_spawners: &[(i32, i32, i32)],
) {
    let Some(loot_kind) = LootKind::from_structure_kind(kind) else {
        return;
    };
    for pos in positions_of_state(col, cx, cz, palette.chest, palette.air) {
        if !before_chests.contains(&pos) {
            super::loot_functions::place_loot_chest_entity(
                col, cx, cz, loot_kind, seed, pos.0, pos.1, pos.2,
            );
        }
    }
    for pos in positions_of_state(col, cx, cz, palette.spawner, palette.air) {
        if before_spawners.contains(&pos) {
            continue;
        }
        // The trial shell has no melee/ranged room distinction: west of
        // centre is the ranged stand-in, centre/east are melee (documented
        // approximation in loot_functions::SpawnerContext).
        let context = match kind {
            StructureKind::TrialChambers if pos.0 < centre_wx => SpawnerContext::TrialRanged,
            StructureKind::TrialChambers => SpawnerContext::TrialMelee,
            StructureKind::AncientCity => SpawnerContext::AncientCity,
            _ => SpawnerContext::Dungeon,
        };
        super::loot_functions::place_spawner_entity(
            col, cx, cz, context, seed, pos.0, pos.1, pos.2,
        );
    }
}

/// Stamps one referenced start, clipped to chunk `(cx, cz)`.
#[allow(clippy::too_many_arguments)]
fn place_candidate(
    seed: i64,
    cx: i32,
    cz: i32,
    col: &mut ChunkColumn,
    biome_at: &dyn Fn(i32, i32) -> &'static str,
    height_at: &dyn Fn(i32, i32) -> i32,
    palette: &StructurePalette,
    templates: &BTreeMap<String, ResolvedStructureTemplate>,
    candidate: &CandidateStart,
    spawns: &mut Vec<TemplateEntitySpawn>,
) {
    let start = &candidate.start;
    let (scx, scz) = (start.chunk_x, start.chunk_z);
    let wx = scx * 16 + 8;
    let wz = scz * 16 + 8;
    let (rx, rz) = (candidate.region_x, candidate.region_z);
    let surface_y = height_at(wx, wz).clamp(MIN_WORLD_Y, MAX_WORLD_Y_MINUS_1);
    let origin_y = structure_origin_y(start.kind, surface_y);
    // Terrain adaptation before the builder stamps its own blocks (W4).
    let (adaptation, half_x, half_z, fill) = structure_terrain_adaptation(start.kind, palette);
    adapt_terrain(
        col, cx, cz, wx, wz, origin_y, half_x, half_z, fill, adaptation, palette,
    );
    let transform_rng =
        |salt: u64| Xoroshiro128PlusPlus::from_seed(region_seed(seed, rx, rz, salt) as i64);
    // Wave 21 loot/spawner binding: snapshot pre-existing chest/spawner
    // positions (decoration-pass dungeon blocks, earlier candidates) so the
    // post-stamp sweep only binds blocks this candidate placed. Skipped
    // entirely for kinds whose builders place no chest (snapshot cost is
    // bounded to structure-referencing chunks).
    let binds_entities = LootKind::from_structure_kind(start.kind).is_some();
    let before_chests = if binds_entities {
        positions_of_state(col, cx, cz, palette.chest, palette.air)
    } else {
        Vec::new()
    };
    let before_spawners = if binds_entities {
        positions_of_state(col, cx, cz, palette.spawner, palette.air)
    } else {
        Vec::new()
    };
    match start.kind {
        StructureKind::BuriedTreasure => {
            // Spacing-1 set, locate offset [9,0,9] in the start chunk:
            // chest two blocks under a sand patch.
            let (tx, tz) = (cx * 16 + 9, cz * 16 + 9);
            let sy = height_at(tx, tz).clamp(MIN_WORLD_Y, MAX_WORLD_Y_MINUS_1);
            for dx in -2i32..=2 {
                for dz in -2i32..=2 {
                    if dx * dx + dz * dz <= 4 {
                        set_world(col, cx, cz, tx + dx, sy, tz + dz, palette.sand);
                    }
                }
            }
            set_world(col, cx, cz, tx, sy - 2, tz, palette.chest);
        }
        StructureKind::Mineshaft | StructureKind::MineshaftMesa => {
            // Reproduce the start roll's stream position, then draw the
            // shaft depth exactly as before this refactor.
            let mut rng =
                Xoroshiro128PlusPlus::from_seed(
                    region_seed(seed, cx, cz, STRUCTURE_MINESHAFT_SALT) as i64,
                );
            let _ = rng.next_double();
            let base_y = (surface_y - 10 - rng.next_int_bounded(16) as i32)
                .clamp(MIN_WORLD_Y + 3, MAX_WORLD_Y_MINUS_1 - 3);
            build_mineshaft(
                col,
                cx,
                cz,
                wx,
                base_y,
                wz,
                palette,
                &mut rng,
                start.kind == StructureKind::MineshaftMesa,
            );
        }
        StructureKind::Stronghold => {
            let base_y = structure_origin_y(start.kind, surface_y);
            build_stronghold_portal_room(col, cx, cz, wx, base_y, wz, palette);
        }
        StructureKind::Village => {
            place_village(
                seed, cx, cz, col, biome_at, wx, origin_y, wz, palette, templates, rx, rz, spawns,
            );
        }
        StructureKind::Igloo => {
            let biome_name = biome_at(wx, wz);
            if let Some(template) =
                template_for_kind(templates, StructureKind::Igloo, biome_name, seed, rx, rz)
                && let (Some(middle), Some(top)) =
                    (templates.get("igloo/middle"), templates.get("igloo/top"))
            {
                let (rotation, mirror) = structure_transform_at(seed, rx, rz);
                place_template_clipped_reporting(
                    col,
                    seed,
                    cx,
                    cz,
                    [wx, origin_y, wz],
                    template,
                    rotation,
                    mirror,
                    spawns,
                );
                let mid_y = origin_y + template.size[1];
                place_template_clipped_reporting(
                    col,
                    seed,
                    cx,
                    cz,
                    [wx, mid_y, wz],
                    middle,
                    rotation,
                    mirror,
                    spawns,
                );
                let top_y = mid_y + middle.size[1];
                place_template_clipped_reporting(
                    col,
                    seed,
                    cx,
                    cz,
                    [wx, top_y, wz],
                    top,
                    rotation,
                    mirror,
                    spawns,
                );
            }
        }
        StructureKind::DesertPyramid => {
            build_desert_pyramid(col, cx, cz, wx, origin_y, wz, palette);
        }
        StructureKind::JunglePyramid => {
            let mut rng = transform_rng(STRUCTURE_TRANSFORM_SALT);
            build_jungle_pyramid(col, cx, cz, wx, origin_y, wz, palette, &mut rng);
        }
        StructureKind::SwampHut => {
            build_swamp_hut(col, cx, cz, wx, origin_y, wz, palette);
        }
        StructureKind::OceanMonument => {
            build_ocean_monument(col, cx, cz, wx, surface_y, wz, palette);
        }
        StructureKind::WoodlandMansion => {
            build_woodland_mansion(col, cx, cz, wx, origin_y, wz, palette);
        }
        StructureKind::TrailRuins => {
            let mut rng = transform_rng(STRUCTURE_TRANSFORM_SALT);
            build_trail_ruins(col, cx, cz, wx, origin_y, wz, palette, &mut rng);
        }
        StructureKind::TrialChambers => {
            let base_y = structure_origin_y(start.kind, surface_y);
            build_trial_chambers(col, cx, cz, wx, base_y, wz, palette);
        }
        StructureKind::AncientCity => {
            let base_y = structure_origin_y(start.kind, surface_y);
            let mut rng = transform_rng(STRUCTURE_TRANSFORM_SALT);
            build_ancient_city(col, cx, cz, wx, base_y, wz, palette, &mut rng);
        }
        // Template-first kinds with procedural fallbacks (and the
        // template-only abandoned camp).
        StructureKind::RuinedPortal
        | StructureKind::PillagerOutpost
        | StructureKind::Shipwreck
        | StructureKind::ShipwreckBeached
        | StructureKind::OceanRuin
        | StructureKind::OceanRuinWarm
        | StructureKind::OceanRuinCold
        | StructureKind::AbandonedCamp => {
            place_template_kind(
                seed, cx, cz, col, biome_at, wx, surface_y, wz, palette, templates, rx, rz,
                start.kind, spawns,
            );
        }
    }
    if binds_entities {
        assign_structure_block_entities(
            seed,
            cx,
            cz,
            col,
            palette,
            start.kind,
            wx,
            wz,
            &before_chests,
            &before_spawners,
        );
    }
}

/// Stamps a village referenced at origin `(wx, wz)`: terrain-adapted
/// foundation, central well, then the multi-building assembly — either
/// house templates along the streets (jigsaw-lite) when the variant's
/// templates resolve, or code-built houses otherwise.
#[allow(clippy::too_many_arguments)]
fn place_village(
    seed: i64,
    cx: i32,
    cz: i32,
    col: &mut ChunkColumn,
    biome_at: &dyn Fn(i32, i32) -> &'static str,
    wx: i32,
    origin_y: i32,
    wz: i32,
    palette: &StructurePalette,
    templates: &BTreeMap<String, ResolvedStructureTemplate>,
    rx: i32,
    rz: i32,
    spawns: &mut Vec<TemplateEntitySpawn>,
) {
    let biome_name = biome_at(wx, wz);
    let bare = biome_name.strip_prefix("minecraft:").unwrap_or(biome_name);
    let Some(folder) = village_folder(bare) else {
        return;
    };
    // The foundation pad was already applied by the candidate's terrain
    // adaptation pass (BeardThin, 30-block footprint).
    build_village_well(col, cx, cz, wx, origin_y, wz, palette);
    // Real jigsaw assembly when the variant's templates expose jigsaw
    // connectors. The envelope is the jigsaw-lite piece union, so every
    // assembled piece stays inside the reference boxes of the start layer.
    if templates
        .values()
        .any(|template| !template_jigsaw_connectors(template).is_empty())
    {
        let envelope = relative_piece_boxes(StructureKind::Village, seed, rx, rz)
            .into_iter()
            .reduce(BoundingBox::union)
            .expect("village always has a well piece");
        let root_pools = [
            format!("village/{folder}/town_centers"),
            format!("village/{folder}/streets"),
            format!("village/{folder}/houses"),
        ];
        let root_pools: Vec<&str> = root_pools.iter().map(String::as_str).collect();
        let assembly = assemble_jigsaw(
            seed,
            rx,
            rz,
            templates,
            &root_pools,
            Some(envelope),
            JIGSAW_MAX_DEPTH,
            JIGSAW_MAX_PIECES,
        );
        if assembly.pieces.len() > 1 {
            for piece in &assembly.pieces {
                let Some(template) = templates.get(&piece.template) else {
                    continue;
                };
                place_template_clipped_reporting(
                    col,
                    seed,
                    cx,
                    cz,
                    [
                        wx + piece.origin[0],
                        origin_y + piece.origin[1],
                        wz + piece.origin[2],
                    ],
                    template,
                    piece.rotation,
                    piece.mirror,
                    spawns,
                );
            }
            return;
        }
    }
    let layout = village_layout(seed, rx, rz);
    let house_keys = village_house_template_keys(templates, bare);
    if house_keys.is_empty() {
        for (index, building) in layout.iter().enumerate() {
            let door_toward_origin = if building.offset_x == 0 && building.offset_z == 0 {
                (0, 1)
            } else if building.offset_x.abs() >= building.offset_z.abs() {
                (-building.offset_x.signum(), 0)
            } else {
                (0, -building.offset_z.signum())
            };
            build_village_house(
                col,
                cx,
                cz,
                wx + building.offset_x,
                origin_y,
                wz + building.offset_z,
                palette,
                folder,
                door_toward_origin,
                index % 2 == 1,
            );
        }
        return;
    }
    for building in &layout {
        let key = house_keys[(building.template_draw % house_keys.len() as u64) as usize];
        let Some(template) = templates.get(key.as_str()) else {
            continue;
        };
        let rotation = Rotation::ALL[(building.rotation % 4) as usize];
        let mirror = Mirror::ALL[(building.mirror % 3) as usize];
        place_template_clipped_reporting(
            col,
            seed,
            cx,
            cz,
            [wx + building.offset_x, origin_y, wz + building.offset_z],
            template,
            rotation,
            mirror,
            spawns,
        );
    }
}

/// Stamps a template-first kind, falling back to its procedural builder
/// when no template resolves. `AbandonedCamp` is template-only.
#[allow(clippy::too_many_arguments)]
fn place_template_kind(
    seed: i64,
    cx: i32,
    cz: i32,
    col: &mut ChunkColumn,
    biome_at: &dyn Fn(i32, i32) -> &'static str,
    wx: i32,
    origin_y: i32,
    wz: i32,
    palette: &StructurePalette,
    templates: &BTreeMap<String, ResolvedStructureTemplate>,
    rx: i32,
    rz: i32,
    kind: StructureKind,
    spawns: &mut Vec<TemplateEntitySpawn>,
) {
    let biome_name = biome_at(wx, wz);
    let template = template_for_kind(templates, kind, biome_name, seed, rx, rz);
    let beached = kind == StructureKind::ShipwreckBeached;
    // The beached wreck's sand pad is applied by the candidate's terrain
    // adaptation pass (BeardThin with a sand foundation).
    if let Some(template) = template {
        let (rotation, mirror) = structure_transform_at(seed, rx, rz);
        let y = if beached { origin_y - 2 } else { origin_y };
        place_template_clipped_reporting(
            col,
            seed,
            cx,
            cz,
            [wx, y, wz],
            template,
            rotation,
            mirror,
            spawns,
        );
        return;
    }
    let mut rng =
        Xoroshiro128PlusPlus::from_seed(region_seed(seed, rx, rz, STRUCTURE_TRANSFORM_SALT) as i64);
    match kind {
        StructureKind::RuinedPortal => {
            build_ruined_portal(col, cx, cz, wx, origin_y, wz, palette, &mut rng);
        }
        StructureKind::PillagerOutpost => {
            build_pillager_outpost(col, cx, cz, wx, origin_y, wz, palette);
        }
        StructureKind::Shipwreck => {
            build_shipwreck(col, cx, cz, wx, origin_y - 2, wz, palette, &mut rng, false);
        }
        StructureKind::ShipwreckBeached => {
            build_shipwreck(col, cx, cz, wx, origin_y - 2, wz, palette, &mut rng, true);
        }
        StructureKind::OceanRuinCold => {
            build_ocean_ruin(col, cx, cz, wx, origin_y, wz, palette, &mut rng, true);
        }
        StructureKind::OceanRuinWarm | StructureKind::OceanRuin => {
            build_ocean_ruin(col, cx, cz, wx, origin_y, wz, palette, &mut rng, false);
        }
        _ => {}
    }
}

/// Places structures in chunk `(cx, cz)` without any datapack templates.
///
/// Procedural builders (pyramids, mineshafts, villages, mansions, …)
/// still appear; template-only kinds (abandoned camp) place nothing.
/// See [`place_structures_in_chunk_with_templates`].
pub fn place_structures_in_chunk(
    seed: i64,
    cx: i32,
    cz: i32,
    col: &mut ChunkColumn,
    palette: &StructurePalette,
) {
    place_structures_in_chunk_with_templates(
        seed,
        cx,
        cz,
        col,
        &|_, _| "minecraft:plains",
        &|_, _| STRUCTURE_TEMPLATE_ORIGIN_Y,
        palette,
        &BTreeMap::new(),
    );
}

#[cfg(test)]
mod tests {
    use rad_core::registry_provider::{
        BlockRegistryEntry, RegistryProvider, RegistryProviderError, RegistryTagSet, TagDefinition,
        VersionMetadata,
    };

    use super::*;
    use crate::world_core::test_support::synthetic_26_3_test_provider;
    use crate::world_core::worldgen::vanilla::datapack::StructureTemplate;

    #[test]
    fn template_placement_clips_to_chunk_and_world_bounds() {
        let mut col = ChunkColumn::flat();
        let template = ResolvedStructureTemplate {
            size: [32, 384, 32],
            blocks: vec![
                ([0, 0, 0], 100),
                ([7, 0, 7], 101),
                ([-9, 0, 0], 102),
                ([8, 0, 0], 103),
                ([0, 0, -9], 104),
                ([0, 0, 8], 105),
                ([0, MIN_WORLD_Y - 64 - 1, 0], 106),
                ([0, MAX_WORLD_Y_MINUS_1 - 64 + 1, 0], 107),
                ([0, MIN_WORLD_Y - 64, 0], 108),
                ([0, MAX_WORLD_Y_MINUS_1 - 64, 0], 109),
            ],
            block_entities: Vec::new(),
            ..ResolvedStructureTemplate::default()
        };
        place_template_clipped(
            &mut col,
            0,
            0,
            0,
            [8, 64, 8],
            &template,
            Rotation::None,
            Mirror::None,
        );
        // Blocks inside the chunk are placed.
        assert_eq!(col.get_block(8, 64, 8), 100);
        assert_eq!(col.get_block(15, 64, 15), 101);
        // Blocks one past the chunk edges are ignored.
        assert_eq!(col.get_block(0, 64, 8), 0);
        assert_eq!(col.get_block(8, 64, 0), 0);
        // Exactly on the world Y limits is placed; one past the limits is ignored.
        assert_eq!(col.get_block(8, MIN_WORLD_Y, 8), 108);
        assert_eq!(col.get_block(8, MAX_WORLD_Y_MINUS_1, 8), 109);
    }

    #[test]
    fn quarter_turns_swap_x_and_z_extents() {
        assert_eq!(Rotation::None.rotated_size([3, 2, 5]), [3, 2, 5]);
        assert_eq!(Rotation::Clockwise90.rotated_size([3, 2, 5]), [5, 2, 3]);
        assert_eq!(Rotation::Clockwise180.rotated_size([3, 2, 5]), [3, 2, 5]);
        assert_eq!(
            Rotation::CounterClockwise90.rotated_size([3, 2, 5]),
            [5, 2, 3]
        );
    }

    #[test]
    fn rotation_and_mirror_transform_asymmetric_blocks() {
        let size = [2, 1, 2];
        let blocks = [[0, 0, 0], [1, 0, 0], [0, 0, 1]];
        let rotated = |rotation: Rotation| {
            blocks
                .iter()
                .map(|&pos| rotation.apply(pos, size))
                .collect::<Vec<_>>()
        };

        assert_eq!(
            rotated(Rotation::None),
            vec![[0, 0, 0], [1, 0, 0], [0, 0, 1]]
        );
        // Clockwise quarter turn: (x, z) -> (sz - 1 - z, x).
        assert_eq!(
            rotated(Rotation::Clockwise90),
            vec![[1, 0, 0], [1, 0, 1], [0, 0, 0]]
        );
        assert_eq!(
            rotated(Rotation::Clockwise180),
            vec![[1, 0, 1], [0, 0, 1], [1, 0, 0]]
        );
        // Counter-clockwise quarter turn: (x, z) -> (z, sx - 1 - x).
        assert_eq!(
            rotated(Rotation::CounterClockwise90),
            vec![[0, 0, 1], [0, 0, 0], [1, 0, 1]]
        );

        let mirrored = |mirror: Mirror| {
            blocks
                .iter()
                .map(|&pos| mirror.apply(pos, size))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            mirrored(Mirror::None),
            vec![[0, 0, 0], [1, 0, 0], [0, 0, 1]]
        );
        assert_eq!(
            mirrored(Mirror::LeftRight),
            vec![[1, 0, 0], [0, 0, 0], [1, 0, 1]]
        );
        assert_eq!(
            mirrored(Mirror::FrontBack),
            vec![[0, 0, 1], [1, 0, 1], [0, 0, 0]]
        );

        // Mirror is applied before rotation.
        assert_eq!(
            transform_template_offset([0, 0, 0], size, Rotation::Clockwise90, Mirror::LeftRight),
            [1, 0, 1]
        );

        // Every combination stays inside the rotated bounds and remains a bijection.
        let full_size = [3, 1, 2];
        for rotation in Rotation::ALL {
            let rotated_size = rotation.rotated_size(full_size);
            for mirror in Mirror::ALL {
                let mut seen = std::collections::BTreeSet::new();
                for x in 0..full_size[0] {
                    for z in 0..full_size[2] {
                        let pos = transform_template_offset([x, 0, z], full_size, rotation, mirror);
                        assert!(
                            (0..rotated_size[0]).contains(&pos[0])
                                && (0..rotated_size[2]).contains(&pos[2]),
                            "{rotation:?}/{mirror:?} produced {pos:?} outside {rotated_size:?}"
                        );
                        assert!(
                            seen.insert(pos),
                            "{rotation:?}/{mirror:?} is not a bijection"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn clipping_is_applied_after_rotation() {
        let template = ResolvedStructureTemplate {
            size: [1, 1, 4],
            blocks: vec![([0, 0, 0], 200)],
            block_entities: Vec::new(),
            ..ResolvedStructureTemplate::default()
        };
        // A clockwise quarter turn moves the block to x = sz - 1 = 3.
        let mut inside = ChunkColumn::flat();
        place_template_clipped(
            &mut inside,
            0,
            0,
            0,
            [12, 70, 5],
            &template,
            Rotation::Clockwise90,
            Mirror::None,
        );
        assert_eq!(inside.get_block(15, 70, 5), 200);

        let mut clipped = ChunkColumn::flat();
        place_template_clipped(
            &mut clipped,
            0,
            0,
            0,
            [15, 70, 5],
            &template,
            Rotation::Clockwise90,
            Mirror::None,
        );
        assert_eq!(
            clipped.get_block(15, 70, 5),
            0,
            "rotated block past the chunk edge must be dropped"
        );
    }

    #[test]
    fn template_block_entities_are_positioned_seeded_and_idempotent() {
        let loot_table = NbtTag::String("minecraft:chests/test".to_owned());
        let template = ResolvedStructureTemplate {
            size: [1, 1, 1],
            blocks: vec![([0, 0, 0], 300)],
            block_entities: vec![(
                [0, 0, 0],
                NbtTag::Compound(BTreeMap::from([
                    (
                        "id".to_owned(),
                        NbtTag::String("minecraft:chest".to_owned()),
                    ),
                    ("LootTable".to_owned(), loot_table.clone()),
                ])),
            )],
            ..ResolvedStructureTemplate::default()
        };
        let mut col = ChunkColumn::flat();
        place_template_clipped(
            &mut col,
            42,
            0,
            0,
            [8, 70, 8],
            &template,
            Rotation::None,
            Mirror::None,
        );
        assert_eq!(col.block_entities.len(), 1);
        let entity = &col.block_entities[0];
        assert_eq!(entity.get("x"), Some(&NbtTag::Int(8)));
        assert_eq!(entity.get("y"), Some(&NbtTag::Int(70)));
        assert_eq!(entity.get("z"), Some(&NbtTag::Int(8)));
        assert_eq!(entity.get("LootTable"), Some(&loot_table));
        let Some(NbtTag::Long(loot_seed)) = entity.get("LootTableSeed") else {
            panic!("data marker must get a LootTableSeed");
        };
        let loot_seed = *loot_seed;
        assert_ne!(loot_seed, 0);

        // Idempotent: rebuilding the same template at the same position
        // replaces the entity instead of duplicating it.
        place_template_clipped(
            &mut col,
            42,
            0,
            0,
            [8, 70, 8],
            &template,
            Rotation::None,
            Mirror::None,
        );
        assert_eq!(col.block_entities.len(), 1);
        assert_eq!(
            col.block_entities[0].get("LootTableSeed"),
            Some(&NbtTag::Long(loot_seed))
        );

        // Deterministic per world seed, different across seeds.
        let mut other_seed = ChunkColumn::flat();
        place_template_clipped(
            &mut other_seed,
            43,
            0,
            0,
            [8, 70, 8],
            &template,
            Rotation::None,
            Mirror::None,
        );
        assert_ne!(
            other_seed.block_entities[0].get("LootTableSeed"),
            Some(&NbtTag::Long(loot_seed))
        );

        // Y participates in the loot seed: the same marker one block higher
        // in a fresh column gets an independent seed.
        let mut higher = ChunkColumn::flat();
        place_template_clipped(
            &mut higher,
            42,
            0,
            0,
            [8, 71, 8],
            &template,
            Rotation::None,
            Mirror::None,
        );
        assert_ne!(
            higher.block_entities[0].get("LootTableSeed"),
            Some(&NbtTag::Long(loot_seed))
        );

        // Clipped-away positions produce no block entity.
        let mut clipped = ChunkColumn::flat();
        place_template_clipped(
            &mut clipped,
            42,
            1,
            0,
            [8, 70, 8],
            &template,
            Rotation::None,
            Mirror::None,
        );
        assert!(clipped.block_entities.is_empty());
    }

    #[test]
    fn template_selection_matches_kind_keywords() {
        let template = ResolvedStructureTemplate {
            size: [1, 1, 1],
            blocks: vec![([0, 0, 0], 1)],
            block_entities: Vec::new(),
            ..ResolvedStructureTemplate::default()
        };
        let templates = BTreeMap::from([
            ("desert_pyramid".to_owned(), template.clone()),
            ("ruined_portal/portal_1".to_owned(), template.clone()),
            ("village/plains/houses/small_house_1".to_owned(), template),
        ]);
        assert!(
            template_for_kind(
                &templates,
                StructureKind::RuinedPortal,
                "minecraft:plains",
                1,
                0,
                0
            )
            .is_some()
        );
        assert!(
            template_for_kind(
                &templates,
                StructureKind::Village,
                "minecraft:plains",
                1,
                0,
                0
            )
            .is_some()
        );
        assert!(
            template_for_kind(
                &templates,
                StructureKind::DesertPyramid,
                "minecraft:desert",
                1,
                0,
                0
            )
            .is_some()
        );
        assert!(
            template_for_kind(
                &templates,
                StructureKind::PillagerOutpost,
                "minecraft:plains",
                1,
                0,
                0
            )
            .is_none()
        );
    }

    #[test]
    fn empty_template_map_places_nothing_without_references() {
        // Procedural builders run without templates, so "places nothing"
        // is now asserted on a chunk with no structure references at all
        // (found deterministically through the starts/references API).
        let palette = StructurePalette::default();
        let seed = 7;
        let (cx, cz) = (0..64)
            .flat_map(|i| (0..64).map(move |j| (i, j)))
            .find(|&(x, z)| {
                structure_references_for_chunk(seed, x, z, &|_, _| "minecraft:plains").is_empty()
            })
            .expect("a chunk with no structure references");
        let mut legacy = ChunkColumn::flat();
        place_structures_in_chunk(seed, cx, cz, &mut legacy, &palette);
        let mut wrapped = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            cx,
            cz,
            &mut wrapped,
            &|_, _| "minecraft:plains",
            &|_, _| STRUCTURE_TEMPLATE_ORIGIN_Y,
            &palette,
            &BTreeMap::new(),
        );
        for x in 0..16 {
            for z in 0..16 {
                for y in MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1 {
                    assert_eq!(
                        legacy.get_block(x, y, z),
                        wrapped.get_block(x, y, z),
                        "columns differ at ({x}, {y}, {z})"
                    );
                }
            }
        }
        // And both are identical to the untouched flat column: no
        // placeholder geometry is stamped anywhere.
        let flat = ChunkColumn::flat();
        for x in 0..16 {
            for z in 0..16 {
                for y in MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1 {
                    assert_eq!(
                        wrapped.get_block(x, y, z),
                        flat.get_block(x, y, z),
                        "empty templates changed ({x}, {y}, {z})"
                    );
                }
            }
        }
    }

    #[test]
    fn templates_are_placed_on_the_terrain_surface() {
        let palette = StructurePalette::default();
        let state = 77;
        let template = ResolvedStructureTemplate {
            size: [1, 1, 1],
            blocks: vec![([0, 0, 0], state)],
            block_entities: Vec::new(),
            ..ResolvedStructureTemplate::default()
        };
        let mut templates = BTreeMap::new();
        templates.insert(
            "village/plains/houses/test_house".to_owned(),
            template.clone(),
        );
        templates.insert("ruined_portal/test".to_owned(), template.clone());
        // Find a seed whose village-set candidate for region (0, 0) is chunk (0, 0).
        let seed = (0..10_000)
            .find(|&candidate| region_structure_chunk(candidate, 0, 0, 34, 8, 10387312) == (0, 0))
            .expect("a seed with a village origin inside chunk (0, 0)");
        let height_at = |wx: i32, wz: i32| {
            if wx == 8 && wz == 8 { 70 } else { MIN_WORLD_Y }
        };
        let mut col = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            0,
            0,
            &mut col,
            &|_, _| "minecraft:plains",
            &height_at,
            &palette,
            &templates,
        );
        assert_eq!(col.get_block(8, 70, 8), state);
        assert_eq!(col.get_block(8, STRUCTURE_TEMPLATE_ORIGIN_Y, 8), 0);
        assert_ne!(col.get_block(8, 70, 8), palette.obsidian);

        // Heights beyond the world bounds are clamped into the buildable range.
        let height_at_clamped = |wx: i32, wz: i32| {
            if wx == 8 && wz == 8 {
                MAX_WORLD_Y_MINUS_1 + 50
            } else {
                MIN_WORLD_Y
            }
        };
        let mut clamped = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            0,
            0,
            &mut clamped,
            &|_, _| "minecraft:plains",
            &height_at_clamped,
            &palette,
            &templates,
        );
        assert_eq!(clamped.get_block(8, MAX_WORLD_Y_MINUS_1, 8), state);
    }

    #[test]
    fn desert_pyramid_builds_tiers_entrance_and_chamber() {
        let palette = StructurePalette::default();
        let mut col = ChunkColumn::flat();
        build_desert_pyramid(&mut col, 0, 0, 8, 70, 8, &palette);
        assert_eq!(col.get_block(0, 70, 0), palette.sandstone);
        assert_eq!(col.get_block(8, 74, 2), palette.chiseled_sandstone);
        // Centre ground floor is the entrance corridor endpoint.
        assert_eq!(col.get_block(8, 70, 8), 0);
        assert_eq!(col.get_block(9, 67, 9), palette.chest);
        assert_eq!(col.get_block(8, 67, 8), palette.tnt);
        // Entrance corridor runs from the south face to the centre.
        assert_eq!(col.get_block(8, 70, 15), 0);
    }

    #[test]
    fn swamp_hut_builds_legs_floor_and_roof() {
        let palette = StructurePalette::default();
        let mut col = ChunkColumn::flat();
        build_swamp_hut(&mut col, 0, 0, 8, 70, 8, &palette);
        assert_eq!(col.get_block(6, 68, 6), palette.dark_oak_log);
        assert_eq!(col.get_block(8, 72, 8), palette.dark_oak_planks);
        assert_eq!(col.get_block(8, 79, 8), palette.dark_oak_planks);
        // Door opening on the south wall stays air.
        assert_eq!(col.get_block(8, 73, 10), 0);
    }

    #[test]
    fn village_template_follows_the_biome_variant() {
        let template = ResolvedStructureTemplate {
            size: [1, 1, 1],
            blocks: vec![([0, 0, 0], 1)],
            block_entities: Vec::new(),
            ..ResolvedStructureTemplate::default()
        };
        let templates = BTreeMap::from([
            (
                "village/taiga/houses/taiga_house".to_owned(),
                template.clone(),
            ),
            (
                "village/plains/houses/plains_house".to_owned(),
                template.clone(),
            ),
        ]);
        // Old-growth taiga villages use taiga houses, not plains houses.
        assert!(
            template_for_kind(
                &templates,
                StructureKind::Village,
                "minecraft:old_growth_spruce_taiga",
                1,
                0,
                0
            )
            .is_some()
        );
        let plains_only =
            BTreeMap::from([("village/plains/houses/plains_house".to_owned(), template)]);
        assert!(
            template_for_kind(
                &plains_only,
                StructureKind::Village,
                "minecraft:old_growth_spruce_taiga",
                1,
                0,
                0
            )
            .is_none(),
            "taiga biome must not fall back to plains houses"
        );
    }

    #[test]
    fn village_candidate_in_ocean_biome_places_nothing() {
        let palette = StructurePalette::default();
        let template = ResolvedStructureTemplate {
            size: [1, 1, 1],
            blocks: vec![([0, 0, 0], 77)],
            block_entities: Vec::new(),
            ..ResolvedStructureTemplate::default()
        };
        let templates = BTreeMap::from([("village/plains/houses/test_house".to_owned(), template)]);
        let seed = (0..10_000)
            .find(|&candidate| region_structure_chunk(candidate, 0, 0, 34, 8, 10387312) == (0, 0))
            .expect("a seed with a village origin inside chunk (0, 0)");
        let mut col = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            0,
            0,
            &mut col,
            &|_, _| "minecraft:ocean",
            &|_, _| 70,
            &palette,
            &templates,
        );
        // Ocean-legal kinds (ruins/shipwrecks) may stamp procedurally,
        // but the village template state must never appear here.
        for x in 0..16 {
            for z in 0..16 {
                for y in MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1 {
                    assert_ne!(
                        col.get_block(x, y, z),
                        77,
                        "ocean biome gate leaked a village template at ({x}, {y}, {z})"
                    );
                }
            }
        }
    }

    #[test]
    fn jungle_pyramid_builds_hollow_shell_with_chests() {
        let palette = StructurePalette::default();
        let mut col = ChunkColumn::flat();
        let mut rng = Xoroshiro128PlusPlus::from_seed(3);
        build_jungle_pyramid(&mut col, 0, 0, 8, 70, 8, &palette, &mut rng);
        let edge = col.get_block(8, 70, 2);
        assert!(edge == palette.cobblestone || edge == palette.mossy_cobblestone);
        assert_eq!(col.get_block(14, 70, 14), palette.stone_bricks);
        assert_eq!(col.get_block(8, 71, 8), 0, "interior must stay hollow");
        assert_eq!(col.get_block(10, 71, 6), palette.chest);
        assert_eq!(col.get_block(7, 70, 14), 0, "entrance must be carved");
    }

    #[test]
    fn igloo_stacks_three_templates_or_places_nothing() {
        let palette = StructurePalette::default();
        let part = |state: u16| ResolvedStructureTemplate {
            size: [1, 1, 1],
            blocks: vec![([0, 0, 0], state)],
            block_entities: Vec::new(),
            ..ResolvedStructureTemplate::default()
        };
        let templates = BTreeMap::from([
            ("igloo/bottom".to_owned(), part(11)),
            ("igloo/middle".to_owned(), part(22)),
            ("igloo/top".to_owned(), part(33)),
        ]);
        let seed = (0..10_000)
            .find(|&candidate| region_structure_chunk(candidate, 0, 0, 32, 8, 14357618) == (0, 0))
            .expect("a seed with an igloo origin inside chunk (0, 0)");
        let mut col = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            0,
            0,
            &mut col,
            &|_, _| "minecraft:snowy_plains",
            &|_, _| 70,
            &palette,
            &templates,
        );
        assert_eq!(col.get_block(8, 70, 8), 11);
        assert_eq!(col.get_block(8, 71, 8), 22);
        assert_eq!(col.get_block(8, 72, 8), 33);

        let incomplete: BTreeMap<String, ResolvedStructureTemplate> = BTreeMap::from([
            ("igloo/bottom".to_owned(), part(11)),
            ("igloo/middle".to_owned(), part(22)),
        ]);
        let mut bare = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            0,
            0,
            &mut bare,
            &|_, _| "minecraft:snowy_plains",
            &|_, _| 70,
            &palette,
            &incomplete,
        );
        assert_eq!(
            bare.get_block(8, 70, 8),
            0,
            "incomplete igloo must place nothing"
        );
        assert_eq!(bare.get_block(8, 71, 8), 0);
    }

    #[test]
    fn buried_treasure_places_chest_under_sand_on_beach_only() {
        let palette = StructurePalette::default();
        let seed = (0..100_000)
            .find(|&candidate| {
                let mut rng = Xoroshiro128PlusPlus::from_seed(region_seed(
                    candidate,
                    0,
                    0,
                    STRUCTURE_TREASURE_SALT,
                ) as i64);
                rng.next_double() < 0.01
            })
            .expect("a seed passing the treasure frequency roll");
        let mut col = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            0,
            0,
            &mut col,
            &|_, _| "minecraft:beach",
            &|_, _| 70,
            &palette,
            &BTreeMap::new(),
        );
        assert_eq!(col.get_block(9, 68, 9), palette.chest);
        assert_eq!(col.get_block(9, 70, 9), palette.sand);

        let mut ocean = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            0,
            0,
            &mut ocean,
            &|_, _| "minecraft:ocean",
            &|_, _| 70,
            &palette,
            &BTreeMap::new(),
        );
        assert_ne!(ocean.get_block(9, 68, 9), palette.chest);
    }

    #[test]
    fn desert_pyramid_is_gated_to_desert_biomes() {
        let palette = StructurePalette::default();
        let seed = (0..10_000)
            .find(|&candidate| region_structure_chunk(candidate, 0, 0, 32, 8, 14357617) == (0, 0))
            .expect("a seed with a desert pyramid origin inside chunk (0, 0)");
        let mut col = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            0,
            0,
            &mut col,
            &|_, _| "minecraft:ocean",
            &|_, _| 70,
            &palette,
            &BTreeMap::new(),
        );
        for x in 0..16 {
            for z in 0..16 {
                for y in MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1 {
                    assert_ne!(
                        col.get_block(x, y, z),
                        palette.sandstone,
                        "pyramid built in ocean at ({x}, {y}, {z})"
                    );
                }
            }
        }
    }

    #[test]
    fn mineshaft_carves_tunnel_with_supports() {
        let palette = StructurePalette::default();
        let mut placed_chest = false;
        for seed in 0..50i64 {
            let mut col = ChunkColumn::flat();
            let mut rng = Xoroshiro128PlusPlus::from_seed(seed);
            build_mineshaft(&mut col, 0, 0, 8, 56, 8, &palette, &mut rng, false);
            assert_eq!(col.get_block(8, 57, 8), palette.air, "tunnel not carved");
            let mut logs = 0;
            let mut chests = 0;
            for x in 0..16 {
                for z in 0..16 {
                    for y in MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1 {
                        match col.get_block(x, y, z) {
                            b if b == palette.oak_log => logs += 1,
                            b if b == palette.chest => chests += 1,
                            _ => {}
                        }
                    }
                }
            }
            assert!(logs > 0, "no support pillars for seed {seed}");
            if chests > 0 {
                placed_chest = true;
                break;
            }
        }
        assert!(placed_chest, "no seed in 0..50 placed a branch chest");
    }

    #[test]
    fn stronghold_portal_room_carves_chamber_with_frame_ring() {
        let palette = StructurePalette::default();
        let mut col = ChunkColumn::flat();
        build_stronghold_portal_room(&mut col, 0, 0, 8, 40, 8, &palette);
        // Floor and ceiling slabs.
        assert_eq!(col.get_block(8, 40, 8), palette.stone_bricks);
        assert_eq!(col.get_block(8, 47, 8), palette.stone_bricks);
        // Chamber carved: centre column is lava basin (dy1), platform
        // (dy2), then open portal well (dy3..=6) under the ceiling.
        assert_eq!(col.get_block(8, 41, 8), palette.lava);
        assert_eq!(col.get_block(8, 42, 8), palette.stone_bricks);
        assert_eq!(col.get_block(8, 43, 8), 0);
        assert_eq!(col.get_block(8, 44, 8), 0);
        // Exactly the 12 ring positions hold frame blocks at dy3 (the
        // activation ring in `portals::try_activate_end_portal`), and
        // all four corners are empty.
        for offset in -1..=1 {
            for (fx, fz) in [(offset, -2), (offset, 2), (-2, offset), (2, offset)] {
                assert_eq!(
                    col.get_block((8 + fx) as usize, 43, (8 + fz) as usize),
                    palette.end_portal_frame,
                    "missing frame at ({fx}, {fz})"
                );
            }
        }
        for (fx, fz) in [(-2, -2), (-2, 2), (2, -2), (2, 2)] {
            assert_eq!(col.get_block((8 + fx) as usize, 43, (8 + fz) as usize), 0);
        }
        // South doorway and corridor bore stay open; corridor wall is stone.
        assert_eq!(col.get_block(8, 41, 13), 0);
        assert_eq!(col.get_block(8, 41, 15), 0);
        assert_eq!(col.get_block(6, 41, 15), palette.stone_bricks);
        // Ring placement integration: a ring chunk gains a portal room
        // below the surface sampler height.
        let seed = 777_2026;
        let (scx, scz) = stronghold_chunks(seed)[0];
        let mut ring = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            scx,
            scz,
            &mut ring,
            &|_, _| "minecraft:plains",
            &|_, _| 70,
            &palette,
            &BTreeMap::new(),
        );
        let mut ring_frames = 0;
        for x in 0..16 {
            for z in 0..16 {
                for y in MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1 {
                    if ring.get_block(x, y, z) == palette.end_portal_frame {
                        ring_frames += 1;
                    }
                }
            }
        }
        assert_eq!(ring_frames, 12, "portal room must place its 12 frames");

        // The south-neighbour chunk rebuilds the same room (base_y=46
        // from the height sampler) and receives the corridor spill at
        // local z=0..3 (dz 6..11 relative to the ring-chunk centre;
        // the chamber and doorway sit in the ring chunk itself).
        let mut south = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            scx,
            scz + 1,
            &mut south,
            &|_, _| "minecraft:plains",
            &|_, _| 70,
            &palette,
            &BTreeMap::new(),
        );
        assert_eq!(south.get_block(7, 47, 0), 0, "corridor bore must carve");
        assert_eq!(
            south.get_block(6, 47, 0),
            palette.stone_bricks,
            "corridor wall must be rebuilt in the neighbour chunk"
        );
        // No void above the corridor ceiling in the neighbour chunk.
        assert_ne!(south.get_block(7, 51, 0), 0);
    }

    #[test]
    fn ocean_monument_builds_platform_hall_and_lanterns() {
        let palette = StructurePalette::default();
        let mut col = ChunkColumn::flat();
        build_ocean_monument(&mut col, 0, 0, 8, 42, 8, &palette);
        // base_y = origin_y - 2 = 40: platform slab at dy0, hall roof at
        // dy14 (y=54) with a sea lantern stud at its centre grid joint.
        assert_eq!(col.get_block(8, 40, 8), palette.prismarine);
        assert_eq!(col.get_block(0, 40, 0), palette.prismarine);
        assert_eq!(col.get_block(8, 54, 8), palette.sea_lantern);
        assert_eq!(col.get_block(9, 54, 8), palette.prismarine_bricks);
        // Hall interior is carved air (flat terrain was solid here).
        assert_eq!(col.get_block(8, 45, 8), 0);
        assert_eq!(col.get_block(8, 50, 8), 0);

        // Placement integration: deep-ocean biome gate on the procedural
        // set (spacing 32, separation 5, salt 10387313).
        let seed = (0..10_000)
            .find(|&candidate| region_structure_chunk(candidate, 0, 0, 32, 5, 10387313) == (0, 0))
            .expect("a seed with a monument candidate in chunk (0, 0)");
        let mut placed = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            0,
            0,
            &mut placed,
            &|_, _| "minecraft:deep_ocean",
            &|_, _| 40,
            &palette,
            &BTreeMap::new(),
        );
        let mut bricks = 0;
        for x in 0..16 {
            for z in 0..16 {
                for y in MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1 {
                    if placed.get_block(x, y, z) == palette.prismarine_bricks {
                        bricks += 1;
                    }
                }
            }
        }
        assert!(bricks > 0, "monument roof must reach the candidate chunk");

        // Wrong biome: nothing built.
        let mut ocean = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            0,
            0,
            &mut ocean,
            &|_, _| "minecraft:ocean",
            &|_, _| 40,
            &palette,
            &BTreeMap::new(),
        );
        for x in 0..16 {
            for z in 0..16 {
                for y in MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1 {
                    assert_ne!(ocean.get_block(x, y, z), palette.prismarine_bricks);
                }
            }
        }

        // Reach: chunks two away from the candidate still receive their
        // platform strip (footprint ±28 around the candidate centre).
        for (ccx, local_x) in [(2, 0usize), (-2, 15usize)] {
            let mut edge = ChunkColumn::flat();
            place_structures_in_chunk_with_templates(
                seed,
                ccx,
                0,
                &mut edge,
                &|_, _| "minecraft:deep_ocean",
                &|_, _| 40,
                &palette,
                &BTreeMap::new(),
            );
            assert_eq!(
                edge.get_block(local_x, 38, 8),
                palette.prismarine,
                "platform strip missing in reach-2 chunk {ccx}"
            );
        }

        // Tower finial + wing/entrance geometry, seen from the chunks
        // that actually contain them (centre world (8, 8), base_y=40).
        let mut tower_chunk = ChunkColumn::flat();
        build_ocean_monument(&mut tower_chunk, 1, 1, 8, 42, 8, &palette);
        // South-east tower finial at world (30, 61, 30) -> local (14, 14).
        assert_eq!(tower_chunk.get_block(14, 61, 14), palette.sea_lantern);
        // Its north wall at world (30, 50, 25) -> local (14, 50, 9).
        assert_eq!(tower_chunk.get_block(14, 50, 9), palette.prismarine);

        let mut wing_chunk = ChunkColumn::flat();
        build_ocean_monument(&mut wing_chunk, 0, 1, 8, 42, 8, &palette);
        // South wing roof at world (8, 50, 31) -> local (8, 50, 15).
        assert_eq!(wing_chunk.get_block(8, 50, 15), palette.prismarine_bricks);
        // Entrance gaps: hall south wall world z=24 -> local 8; wing
        // outer wall world z=36 -> local 4. Both open at dy2..=4.
        assert_eq!(wing_chunk.get_block(8, 43, 8), 0);
        assert_eq!(wing_chunk.get_block(8, 43, 4), 0);

        // Clamp: an absurd origin height keeps the finial inside the
        // world (base_y clamped to MAX-1-24, finial at +21).
        let mut clamped = ChunkColumn::flat();
        build_ocean_monument(&mut clamped, 1, 1, 8, 1000, 8, &palette);
        assert_eq!(
            clamped.get_block(14, MAX_WORLD_Y_MINUS_1 - 3, 14),
            palette.sea_lantern
        );
    }

    /// Pinned self-golden: village centre chunk hash at seed 42, region (0,0).
    const VILLAGE_CENTRE_FIXTURE_HASH: u64 = 2949807585735047824;

    /// FNV-1a hash over every block state in the column (test helper).
    fn chunk_hash(col: &ChunkColumn) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for x in 0..16 {
            for z in 0..16 {
                for y in MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1 {
                    hash ^= u64::from(col.get_block(x, y, z));
                    hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
                }
            }
        }
        hash
    }

    fn count_state(col: &ChunkColumn, state: u16) -> usize {
        let mut n = 0;
        for x in 0..16 {
            for z in 0..16 {
                for y in MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1 {
                    if col.get_block(x, y, z) == state {
                        n += 1;
                    }
                }
            }
        }
        n
    }

    #[test]
    fn starts_are_pure_and_reference_scan_is_bounded() {
        // Pure start determination: candidate chunk of region (0,0) is a
        // start in its biome and not in a wrong biome.
        let (mcx, mcz) = region_structure_chunk(99, 0, 0, 80, 20, 10387319);
        assert!(
            structure_start_for_chunk(
                StructureKind::WoodlandMansion,
                99,
                mcx,
                mcz,
                "minecraft:dark_forest"
            )
            .is_some()
        );
        assert!(
            structure_start_for_chunk(
                StructureKind::WoodlandMansion,
                99,
                mcx,
                mcz,
                "minecraft:plains"
            )
            .is_none()
        );
        // References are deterministic and the candidate count is bounded
        // by the fixed scan (spec §5): 9 regions per grid kind + O(1).
        let biome_at = |_, _| "minecraft:plains";
        let (first, examined) = structure_starts_with_count(42, 5, -3, &biome_at);
        let (second, examined2) = structure_starts_with_count(42, 5, -3, &biome_at);
        let keys = |v: &Vec<StructureStart>| {
            v.iter()
                .map(|s| (s.kind, s.chunk_x, s.chunk_z))
                .collect::<Vec<_>>()
        };
        assert_eq!(keys(&first), keys(&second));
        assert_eq!(examined, examined2);
        assert!(
            examined <= 9 * GRID_KINDS.len() + 12,
            "candidates examined {examined} exceeded the bounded scan"
        );
    }

    #[test]
    fn structure_coverage_ledger_is_total_and_unique() {
        let ids: std::collections::BTreeSet<&str> =
            STRUCTURE_COVERAGE.iter().map(|(id, _)| *id).collect();
        assert_eq!(
            ids.len(),
            STRUCTURE_COVERAGE.len(),
            "duplicate structure id"
        );
        let covered_kind = |coverage: &StructureCoverage| match coverage {
            StructureCoverage::Generated(kind) => Some(*kind),
            StructureCoverage::Extension(kind, _) => Some(*kind),
            StructureCoverage::GeneratedElsewhere(_) | StructureCoverage::Deferred(_) => None,
        };
        for kind in overworld_structure_kinds() {
            assert!(
                STRUCTURE_COVERAGE
                    .iter()
                    .any(|(_, coverage)| covered_kind(coverage) == Some(kind)),
                "{kind:?} has no coverage entry"
            );
        }
        for (id, coverage) in STRUCTURE_COVERAGE {
            assert!(id.contains(':'), "structure id {id} must be namespaced");
            match coverage {
                StructureCoverage::Deferred(reason) => assert!(!reason.is_empty()),
                StructureCoverage::Extension(_, reason) => assert!(!reason.is_empty()),
                StructureCoverage::GeneratedElsewhere(module) => {
                    assert!(module.starts_with("vanilla/"), "{module}");
                }
                StructureCoverage::Generated(_) => {}
            }
        }
    }

    #[test]
    fn every_overworld_structure_kind_finds_a_start_in_a_bounded_search() {
        const PROBE_BIOMES: &[&str] = &[
            "plains",
            "desert",
            "jungle",
            "swamp",
            "dark_forest",
            "deep_ocean",
            "warm_ocean",
            "cold_ocean",
            "beach",
            "snowy_plains",
            "badlands",
            "deep_dark",
            "taiga",
            "old_growth_spruce_taiga",
            "mangrove_swamp",
            "stony_shore",
            "ocean",
            "river",
            "forest",
            "savanna",
            "cherry_grove",
            "pale_garden",
            "mushroom_fields",
            "windswept_hills",
        ];
        let seed = 424_242;
        let probe_biome = |kind: StructureKind| {
            PROBE_BIOMES
                .iter()
                .copied()
                .find(|bare| structure_biome_allowed(kind, bare))
                .unwrap_or_else(|| panic!("no probe biome allows {kind:?}"))
        };
        for kind in overworld_structure_kinds() {
            if kind == StructureKind::Stronghold {
                // The ring is biome-independent (biome sampled only for
                // logging in vanilla, never for placement).
                let (cx, cz) = stronghold_chunks(seed)[0];
                assert!(
                    candidate_for(kind, seed, cx, cz, "").is_some(),
                    "stronghold ring chunk must be a start"
                );
                continue;
            }
            // The mesa shaft only resolves in the badlands family; the plain
            // shaft refuses badlands (see `candidate_for`).
            let bare = match kind {
                StructureKind::MineshaftMesa => "badlands",
                StructureKind::Mineshaft => "plains",
                _ => probe_biome(kind),
            };
            let biome = format!("minecraft:{bare}");
            match kind {
                StructureKind::BuriedTreasure
                | StructureKind::Mineshaft
                | StructureKind::MineshaftMesa => {
                    let mut found = None;
                    'scan: for cx in -40..=40 {
                        for cz in -40..=40 {
                            if let Some(candidate) = candidate_for(kind, seed, cx, cz, &biome) {
                                found = Some(candidate);
                                break 'scan;
                            }
                        }
                    }
                    assert!(
                        found.is_some(),
                        "{kind:?}: no start in the bounded 81x81 chunk scan"
                    );
                }
                _ => {
                    let (spacing, separation, salt, _) =
                        placement_for(kind).expect("grid placement for kind");
                    let mut found = None;
                    'regions: for rx in -4..=4 {
                        for rz in -4..=4 {
                            let (scx, scz) =
                                region_structure_chunk(seed, rx, rz, spacing, separation, salt);
                            if let Some(candidate) = candidate_for(kind, seed, scx, scz, &biome) {
                                found = Some((rx, rz, candidate));
                                break 'regions;
                            }
                        }
                    }
                    let (rx, rz, candidate) = found
                        .unwrap_or_else(|| panic!("{kind:?}: no start in the bounded region scan"));
                    assert_eq!((candidate.region_x, candidate.region_z), (rx, rz));
                    assert_eq!(candidate.start.kind, kind);
                    let (scx, scz) =
                        region_structure_chunk(seed, rx, rz, spacing, separation, salt);
                    assert_eq!(
                        (candidate.start.chunk_x, candidate.start.chunk_z),
                        (scx, scz)
                    );
                }
            }
        }
    }

    #[test]
    fn new_kinds_have_seeded_starts_in_their_biomes_only() {
        // Presence probes (spec §1/§6.2): the region-(0,0) candidate of
        // each new set is a start in its home biome, and not in a
        // wrong biome where the split is meaningful.
        let probes: &[(StructureKind, &str, &str)] = &[
            (
                StructureKind::WoodlandMansion,
                "minecraft:dark_forest",
                "minecraft:plains",
            ),
            (
                StructureKind::TrailRuins,
                "minecraft:plains",
                "minecraft:desert",
            ),
            (
                StructureKind::TrialChambers,
                "minecraft:plains",
                "minecraft:ocean",
            ),
            (
                StructureKind::AncientCity,
                "minecraft:deep_dark",
                "minecraft:plains",
            ),
            (
                StructureKind::OceanRuinCold,
                "minecraft:cold_ocean",
                "minecraft:warm_ocean",
            ),
            (
                StructureKind::OceanRuinWarm,
                "minecraft:warm_ocean",
                "minecraft:cold_ocean",
            ),
            (
                StructureKind::ShipwreckBeached,
                "minecraft:beach",
                "minecraft:deep_ocean",
            ),
            (
                StructureKind::RuinedPortal,
                "minecraft:desert",
                "minecraft:desert",
            ),
        ];
        for &(kind, home, wrong) in probes {
            let (spacing, separation, salt, _) =
                placement_for(kind).expect("grid placement for probe kind");
            let (scx, scz) = region_structure_chunk(12345, 0, 0, spacing, separation, salt);
            let start = structure_start_for_chunk(kind, 12345, scx, scz, home)
                .unwrap_or_else(|| panic!("{kind:?} must start at its region candidate in {home}"));
            assert_eq!((start.chunk_x, start.chunk_z), (scx, scz));
            if wrong != home {
                assert!(
                    structure_start_for_chunk(kind, 12345, scx, scz, wrong).is_none(),
                    "{kind:?} must not start in {wrong}"
                );
            }
        }
        assert_eq!(ruined_portal_variant("desert"), "desert");
        assert_eq!(ruined_portal_variant("jungle"), "jungle");
        assert_eq!(ruined_portal_variant("swamp"), "swamp");
        assert_eq!(ruined_portal_variant("warm_ocean"), "ocean");
        assert_eq!(ruined_portal_variant("jagged_peaks"), "mountain");
        assert_eq!(ruined_portal_variant("plains"), "standard");
    }

    #[test]
    fn village_assembly_has_multiple_buildings() {
        for seed in 0..20 {
            let offsets = village_building_offsets(seed, 0, 0);
            assert!(
                offsets.len() >= 3,
                "seed {seed}: only {} buildings",
                offsets.len()
            );
            let distinct: std::collections::BTreeSet<(i32, i32)> =
                offsets.iter().copied().collect();
            assert_eq!(
                distinct.len(),
                offsets.len(),
                "seed {seed}: duplicate slots"
            );
        }
        // Block probe: procedural houses each place a crafting table, so
        // generating the 3×3 around a village origin finds ≥2 houses.
        let palette = StructurePalette::default();
        let seed = 42;
        let (vcx, vcz) = region_structure_chunk(seed, 0, 0, 34, 8, 10387312);
        let mut tables = 0;
        for dx in -1..=1i32 {
            for dz in -1..=1i32 {
                let mut col = ChunkColumn::flat();
                place_structures_in_chunk_with_templates(
                    seed,
                    vcx + dx,
                    vcz + dz,
                    &mut col,
                    &|_, _| "minecraft:plains",
                    &|_, _| 70,
                    &palette,
                    &BTreeMap::new(),
                );
                tables += count_state(&col, palette.crafting_table);
            }
        }
        assert!(
            tables >= 2,
            "expected ≥2 village houses, found {tables} crafting tables"
        );
    }

    #[test]
    fn structure_chunks_hash_equal_across_generations_and_order() {
        let palette = StructurePalette::default();
        let seed = 42;
        let (vcx, vcz) = region_structure_chunk(seed, 0, 0, 34, 8, 10387312);
        let generate = |cx: i32, cz: i32| {
            let mut col = ChunkColumn::flat();
            place_structures_in_chunk_with_templates(
                seed,
                cx,
                cz,
                &mut col,
                &|_, _| "minecraft:plains",
                &|_, _| 70,
                &palette,
                &BTreeMap::new(),
            );
            chunk_hash(&col)
        };
        let chunks: Vec<(i32, i32)> = (-1..=1)
            .flat_map(|dx| (-1..=1).map(move |dz| (vcx + dx, vcz + dz)))
            .collect();
        let forward: Vec<u64> = chunks.iter().map(|&(cx, cz)| generate(cx, cz)).collect();
        let mut reversed: Vec<u64> = chunks
            .iter()
            .rev()
            .map(|&(cx, cz)| generate(cx, cz))
            .collect();
        reversed.reverse();
        assert_eq!(forward, reversed, "generation order changed chunk output");
        // Dropped-and-regenerated: the centre chunk is identical again.
        assert_eq!(generate(vcx, vcz), forward[4]);
        // Pinned self-golden: loud diff on any intended structure change.
        assert_eq!(forward[4], VILLAGE_CENTRE_FIXTURE_HASH);
    }

    #[test]
    fn terrain_adaptation_flattens_foundation_and_preserves_bedrock() {
        let palette = StructurePalette::default();
        let mut col = ChunkColumn::flat();
        // Hill blocks above the foundation and a bedrock floor.
        col.set_block(8, 71, 8, palette.cobblestone);
        col.set_block(8, 69, 8, palette.bedrock);
        adapt_foundation(
            &mut col,
            0,
            0,
            8,
            8,
            4,
            4,
            70,
            palette.stone_bricks,
            &palette,
        );
        assert_eq!(col.get_block(8, 71, 8), palette.air, "hill must be cleared");
        assert_eq!(
            col.get_block(8, 69, 8),
            palette.bedrock,
            "bedrock is never adapted"
        );
        assert_eq!(
            col.get_block(7, 68, 8),
            palette.stone_bricks,
            "pad layer missing"
        );
        assert_eq!(
            col.get_block(12, 72, 12),
            palette.air,
            "footprint edge must clear"
        );
    }

    #[test]
    fn terrain_adaptation_kinds_shape_terrain_deterministically() {
        let palette = StructurePalette::default();
        let run = |adaptation: TerrainAdaptation| {
            let mut col = ChunkColumn::flat();
            // Hill above the origin, bedrock floor below, an air pocket in
            // the fill range and one just outside it.
            col.set_block(8, 72, 8, palette.cobblestone);
            col.set_block(8, 68, 8, palette.bedrock);
            col.set_block(8, 67, 8, palette.air);
            col.set_block(8, 74, 8, palette.air);
            col.set_block(8, 76, 8, palette.cobblestone);
            adapt_terrain(
                &mut col,
                0,
                0,
                8,
                8,
                70,
                2,
                2,
                palette.stone_bricks,
                adaptation,
                &palette,
            );
            (chunk_hash(&col), col)
        };

        let none = run(TerrainAdaptation::None).1;
        assert_eq!(none.get_block(8, 72, 8), palette.cobblestone);
        assert_eq!(none.get_block(8, 67, 8), 0);

        let thin = run(TerrainAdaptation::BeardThin).1;
        assert_eq!(thin.get_block(8, 72, 8), 0, "thin clears above origin");
        assert_eq!(thin.get_block(8, 69, 8), palette.stone_bricks);
        assert_eq!(thin.get_block(8, 68, 8), palette.bedrock);

        let beard_box = run(TerrainAdaptation::BeardBox).1;
        assert_eq!(
            beard_box.get_block(11, 72, 11),
            0,
            "box adaptation is one block wider than thin"
        );
        assert_eq!(beard_box.get_block(8, 66, 8), palette.stone_bricks);
        assert_eq!(beard_box.get_block(8, 68, 8), palette.bedrock);

        let encapsulated = run(TerrainAdaptation::Encapsulate).1;
        assert_eq!(
            encapsulated.get_block(8, 70, 8),
            palette.stone_bricks,
            "encapsulate fills air at the origin"
        );
        assert_eq!(
            encapsulated.get_block(8, 74, 8),
            palette.stone_bricks,
            "encapsulate seals air pockets inside the box"
        );
        assert_eq!(
            encapsulated.get_block(8, 76, 8),
            0,
            "encapsulate clears above the box"
        );

        let buried = run(TerrainAdaptation::Bury).1;
        assert_eq!(
            buried.get_block(8, 72, 8),
            palette.cobblestone,
            "bury leaves the terrain above untouched"
        );
        assert_eq!(
            buried.get_block(8, 67, 8),
            palette.stone_bricks,
            "bury fills air below the origin"
        );
        assert_eq!(
            buried.get_block(8, 74, 8),
            0,
            "bury never fills above the origin"
        );

        // Determinism: every kind reproduces the same chunk hash, and the
        // five kinds are pairwise distinct (each really shapes terrain).
        let kinds = [
            TerrainAdaptation::None,
            TerrainAdaptation::BeardThin,
            TerrainAdaptation::BeardBox,
            TerrainAdaptation::Encapsulate,
            TerrainAdaptation::Bury,
        ];
        let mut hashes = std::collections::BTreeSet::new();
        for adaptation in kinds {
            assert_eq!(run(adaptation).0, run(adaptation).0, "{adaptation:?}");
            hashes.insert(run(adaptation).0);
        }
        assert_eq!(hashes.len(), kinds.len(), "adaptation kinds must differ");
    }

    #[test]
    fn structure_adaptation_and_origin_are_mapped_per_kind() {
        let palette = StructurePalette::default();
        let adaptation = |kind| structure_terrain_adaptation(kind, &palette).0;
        assert_eq!(
            adaptation(StructureKind::Village),
            TerrainAdaptation::BeardThin
        );
        assert_eq!(
            adaptation(StructureKind::WoodlandMansion),
            TerrainAdaptation::BeardBox
        );
        assert_eq!(
            adaptation(StructureKind::TrailRuins),
            TerrainAdaptation::Bury
        );
        assert_eq!(
            adaptation(StructureKind::TrialChambers),
            TerrainAdaptation::Encapsulate
        );
        assert_eq!(
            adaptation(StructureKind::AncientCity),
            TerrainAdaptation::Bury
        );
        assert_eq!(
            adaptation(StructureKind::Stronghold),
            TerrainAdaptation::Bury
        );
        assert_eq!(
            adaptation(StructureKind::OceanMonument),
            TerrainAdaptation::None
        );
        // Buried kinds share one origin between adaptation and builder.
        assert_eq!(structure_origin_y(StructureKind::TrailRuins, 70), 66);
        assert_eq!(structure_origin_y(StructureKind::TrialChambers, 70), 50);
        assert_eq!(structure_origin_y(StructureKind::AncientCity, 70), 22);
        assert_eq!(structure_origin_y(StructureKind::Village, 70), 70);
        // Clamped at the world floor.
        assert!(structure_origin_y(StructureKind::AncientCity, MIN_WORLD_Y) >= MIN_WORLD_Y + 4);
    }

    #[test]
    fn trial_and_ancient_shells_place_spawner_chests_and_sculk() {
        let palette = StructurePalette::default();
        let mut spawners = 0;
        let mut chests = 0;
        let mut golds = 0;
        for cx in -1..=1i32 {
            for cz in -1..=1i32 {
                let mut col = ChunkColumn::flat();
                build_trial_chambers(&mut col, cx, cz, 8, 30, 8, &palette);
                spawners += count_state(&col, palette.spawner);
                chests += count_state(&col, palette.chest);
                golds += count_state(&col, palette.gold_block);
            }
        }
        assert_eq!(spawners, 3, "trial spawner stand-ins");
        assert_eq!(chests, 2, "trial vault chests");
        assert_eq!(golds, 4, "trial vault gold accents");

        let mut sculk = 0;
        let mut city_spawners = 0;
        for cx in -2..=2i32 {
            for cz in -2..=2i32 {
                let mut col = ChunkColumn::flat();
                let mut rng = Xoroshiro128PlusPlus::from_seed(5);
                build_ancient_city(&mut col, cx, cz, 8, 10, 8, &palette, &mut rng);
                sculk += count_state(&col, palette.sculk);
                city_spawners += count_state(&col, palette.spawner);
            }
        }
        assert!(sculk > 0, "ancient city must have sculk");
        assert_eq!(city_spawners, 1, "ancient city spawner");
    }

    #[test]
    fn placement_assigns_loot_and_spawner_block_entities() {
        use rad_core::nbt::NbtTag as Tag;
        let palette = StructurePalette::default();
        let run = |kind: StructureKind, radius: i32| {
            let pieces = start_pieces(kind, 42, 0, 0, 0, 0);
            let bounds = pieces
                .iter()
                .copied()
                .reduce(BoundingBox::union)
                .expect("a start piece");
            let candidate = CandidateStart {
                start: StructureStart {
                    kind,
                    chunk_x: 0,
                    chunk_z: 0,
                    bounds,
                    pieces,
                },
                region_x: 0,
                region_z: 0,
            };
            let mut entities = Vec::new();
            let mut spawns = Vec::new();
            for cx in -radius..=radius {
                for cz in -radius..=radius {
                    let mut col = ChunkColumn::flat();
                    place_candidate(
                        42,
                        cx,
                        cz,
                        &mut col,
                        &|_, _| "minecraft:desert",
                        &|_, _| 64,
                        &palette,
                        &BTreeMap::new(),
                        &candidate,
                        &mut spawns,
                    );
                    entities.extend(col.block_entities);
                }
            }
            entities
        };
        let be_id = |be: &BTreeMap<String, Tag>| match be.get("id") {
            Some(Tag::String(id)) => id.clone(),
            _ => String::new(),
        };
        let spawner_entity = |be: &BTreeMap<String, Tag>| match (be.get("SpawnData"), be.get("x")) {
            (Some(Tag::Compound(spawn)), Some(Tag::Int(x))) => {
                let entity = match spawn.get("entity") {
                    Some(Tag::Compound(entity)) => match entity.get("id") {
                        Some(Tag::String(id)) => id.clone(),
                        _ => String::new(),
                    },
                    _ => String::new(),
                };
                (*x, entity)
            }
            _ => (i32::MIN, String::new()),
        };

        // Desert pyramid: 4 treasure chests, all with non-empty Items.
        let pyramid = run(StructureKind::DesertPyramid, 1);
        let pyramid_chests: Vec<_> = pyramid
            .iter()
            .filter(|be| be_id(be) == "minecraft:chest")
            .collect();
        assert_eq!(
            pyramid_chests.len(),
            4,
            "pyramid chest BEs: {pyramid_chests:?}"
        );
        for be in &pyramid_chests {
            match be.get("Items") {
                Some(Tag::List(items)) => {
                    assert!(!items.is_empty(), "pyramid chest must have loot");
                    for item in items {
                        let Tag::Compound(map) = item else {
                            panic!("loot entry must be a compound");
                        };
                        assert!(
                            matches!(map.get("id"), Some(Tag::String(name)) if name.starts_with("minecraft:"))
                        );
                    }
                }
                other => panic!("chest BE missing Items list: {other:?}"),
            }
        }
        // Rebuild determinism: same candidate again yields identical BEs.
        assert_eq!(run(StructureKind::DesertPyramid, 1), pyramid);

        // Trial chambers: centre+east melee (zombie), west ranged (skeleton),
        // plus 2 loot chests.
        let trial = run(StructureKind::TrialChambers, 2);
        let mut trial_spawns: Vec<(i32, String)> = trial
            .iter()
            .filter(|be| be_id(be) == "minecraft:mob_spawner")
            .map(spawner_entity)
            .collect();
        trial_spawns.sort();
        assert_eq!(
            trial_spawns,
            vec![
                (0, "minecraft:skeleton".to_string()),
                (8, "minecraft:zombie".to_string()),
                (16, "minecraft:zombie".to_string()),
            ],
            "trial spawner bindings by position"
        );
        assert_eq!(
            trial
                .iter()
                .filter(|be| be_id(be) == "minecraft:chest")
                .count(),
            2,
            "trial chest BEs"
        );

        // Ancient city: single warden-bound spawner stand-in.
        let city = run(StructureKind::AncientCity, 2);
        let city_spawns: Vec<(i32, String)> = city
            .iter()
            .filter(|be| be_id(be) == "minecraft:mob_spawner")
            .map(spawner_entity)
            .collect();
        assert_eq!(city_spawns, vec![(8, "minecraft:warden".to_string())]);
        assert_eq!(
            city.iter()
                .filter(|be| be_id(be) == "minecraft:chest")
                .count(),
            2,
            "ancient city chest BEs"
        );
    }

    #[test]
    fn mesa_mineshaft_uses_spruce_and_terracotta_supports() {
        let palette = StructurePalette::default();
        let mesa = |mesa: bool| {
            let mut col = ChunkColumn::flat();
            let mut rng = Xoroshiro128PlusPlus::from_seed(3);
            build_mineshaft(&mut col, 0, 0, 8, 56, 8, &palette, &mut rng, mesa);
            (
                count_state(&col, palette.spruce_log),
                count_state(&col, palette.orange_terracotta),
            )
        };
        let (spruce, terracotta) = mesa(true);
        assert!(spruce > 0 && terracotta > 0, "mesa supports missing");
        let (spruce_plain, _) = mesa(false);
        assert_eq!(spruce_plain, 0, "plain mineshaft must not use spruce");
    }

    #[test]
    fn ocean_ruin_cold_warm_material_split() {
        let palette = StructurePalette::default();
        let build = |cold: bool| {
            let mut mossy = 0;
            let mut sand = 0;
            for cx in -1..=1i32 {
                for cz in -1..=1i32 {
                    let mut col = ChunkColumn::flat();
                    let mut rng = Xoroshiro128PlusPlus::from_seed(9);
                    build_ocean_ruin(&mut col, cx, cz, 8, 40, 8, &palette, &mut rng, cold);
                    mossy += count_state(&col, palette.mossy_cobblestone);
                    sand += count_state(&col, palette.sand);
                }
            }
            (mossy, sand)
        };
        let (cold_mossy, _) = build(true);
        let (warm_mossy, warm_sand) = build(false);
        assert!(cold_mossy > 0, "cold ruin must use mossy cobble");
        assert_eq!(warm_mossy, 0, "warm ruin must not use mossy cobble");
        assert!(warm_sand > 0, "warm ruin must be sand-dusted");
    }

    #[test]
    fn ruined_portal_and_beached_wreck_fallbacks_place_signature_blocks() {
        let palette = StructurePalette::default();
        // Ruined portal: obsidian always; crying obsidian appears for
        // some seeds (0.12 per wall block).
        let mut any_crying = false;
        for seed in 0..20i64 {
            let mut col = ChunkColumn::flat();
            let mut rng = Xoroshiro128PlusPlus::from_seed(seed);
            build_ruined_portal(&mut col, 0, 0, 8, 70, 8, &palette, &mut rng);
            assert!(count_state(&col, palette.obsidian) > 0);
            assert!(count_state(&col, palette.lava) > 0);
            assert!(count_state(&col, palette.chest) > 0);
            if count_state(&col, palette.crying_obsidian) > 0 {
                any_crying = true;
            }
        }
        assert!(any_crying, "no seed produced crying obsidian");
        // Beached wreck: sand piled on the hull, chest aboard.
        let mut sand = 0;
        let mut chests = 0;
        for cx in -1..=1i32 {
            for cz in -1..=1i32 {
                let mut col = ChunkColumn::flat();
                let mut rng = Xoroshiro128PlusPlus::from_seed(4);
                build_shipwreck(&mut col, cx, cz, 8, 68, 8, &palette, &mut rng, true);
                sand += count_state(&col, palette.sand);
                chests += count_state(&col, palette.chest);
            }
        }
        assert!(
            sand > 0 && chests == 1,
            "beached wreck sand={sand} chests={chests}"
        );
    }

    /// Synthetic provider extended with one property-carrying block.
    struct PropertyProvider {
        base: crate::world_core::test_support::Synthetic26_3TestProvider,
    }

    fn prop_block_entry() -> BlockRegistryEntry {
        BlockRegistryEntry {
            block_id: 500,
            name: "test:prop_block".to_owned(),
            default_state: 100,
            min_state: 100,
            max_state: 103,
        }
    }

    impl RegistryProvider for PropertyProvider {
        fn metadata(&self) -> VersionMetadata {
            self.base.metadata()
        }

        fn block_by_name(&self, name: &str) -> Option<BlockRegistryEntry> {
            if name == "test:prop_block" {
                return Some(prop_block_entry());
            }
            self.base.block_by_name(name)
        }

        fn block_by_state(&self, state: u16) -> Option<BlockRegistryEntry> {
            if (100..=103).contains(&state) {
                return Some(prop_block_entry());
            }
            self.base.block_by_state(state)
        }

        fn state_with_properties(&self, state: u16, properties: &[(&str, &str)]) -> Option<u16> {
            if (100..=103).contains(&state)
                && properties.len() == 1
                && properties[0] == ("facing", "north")
            {
                return Some(102);
            }
            None
        }

        fn item_by_name(&self, name: &str) -> Option<i32> {
            self.base.item_by_name(name)
        }

        fn item_name_by_id(&self, id: i32) -> Option<&str> {
            self.base.item_name_by_id(id)
        }

        fn entity_by_name(&self, name: &str) -> Option<i32> {
            self.base.entity_by_name(name)
        }

        fn menu_by_name(&self, name: &str) -> Option<i32> {
            self.base.menu_by_name(name)
        }

        fn block_tags(&self) -> Result<Vec<TagDefinition>, RegistryProviderError> {
            self.base.block_tags()
        }

        fn item_tags(&self) -> Result<Vec<TagDefinition>, RegistryProviderError> {
            self.base.item_tags()
        }

        fn core_registry_tags(&self) -> Result<Vec<RegistryTagSet>, RegistryProviderError> {
            self.base.core_registry_tags()
        }
    }

    #[test]
    fn resolve_structure_templates_applies_palette_properties() {
        let base = synthetic_26_3_test_provider();
        let planks_state = base
            .block_by_name("minecraft:oak_planks")
            .expect("synthetic oak planks")
            .default_state;
        let provider = PropertyProvider { base };
        let air_state = provider
            .block_by_name("minecraft:air")
            .expect("synthetic air")
            .default_state;

        let mut pack = VanillaDatapack::fallback();
        pack.structures.insert(
            "test:props".to_owned(),
            StructureTemplate {
                size: [4, 1, 1],
                palette: vec![
                    "minecraft:oak_planks".to_owned(),
                    "test:unknown".to_owned(),
                    "test:prop_block".to_owned(),
                    "test:prop_block".to_owned(),
                    "minecraft:air".to_owned(),
                ],
                palette_properties: vec![
                    BTreeMap::new(),
                    BTreeMap::new(),
                    BTreeMap::from([("facing".to_owned(), "north".to_owned())]),
                    BTreeMap::from([("facing".to_owned(), "south".to_owned())]),
                    BTreeMap::new(),
                ],
                blocks: vec![
                    ([0, 0, 0], 0),
                    ([1, 0, 0], 1),
                    ([2, 0, 0], 2),
                    ([3, 0, 0], 3),
                    // Resolves to air: its block entity must be dropped.
                    ([4, 0, 0], 4),
                ],
                block_entities: vec![
                    // Kept: its block resolved.
                    (
                        [2, 0, 0],
                        NbtTag::Compound(BTreeMap::from([(
                            "LootTable".to_owned(),
                            NbtTag::String("minecraft:chests/test".to_owned()),
                        )])),
                    ),
                    // Dropped: its palette entry is unresolved.
                    (
                        [1, 0, 0],
                        NbtTag::Compound(BTreeMap::from([(
                            "LootTable".to_owned(),
                            NbtTag::String("minecraft:chests/dropped".to_owned()),
                        )])),
                    ),
                    // Dropped: its palette entry resolved to air.
                    (
                        [4, 0, 0],
                        NbtTag::Compound(BTreeMap::from([(
                            "LootTable".to_owned(),
                            NbtTag::String("minecraft:chests/air".to_owned()),
                        )])),
                    ),
                ],
            },
        );

        let resolved = resolve_structure_templates(&pack, &provider);
        let template = resolved.get("test:props").expect("resolved template");
        assert_eq!(template.size, [4, 1, 1]);
        assert_eq!(
            template.blocks,
            vec![
                ([0, 0, 0], planks_state),
                // Property applied through the provider.
                ([2, 0, 0], 102),
                // Unknown property value falls back to the default state.
                ([3, 0, 0], 100),
                // Air resolves as a block but cannot carry a block entity.
                ([4, 0, 0], air_state),
            ]
        );
        assert_eq!(
            template.block_entities,
            vec![(
                [2, 0, 0],
                NbtTag::Compound(BTreeMap::from([(
                    "LootTable".to_owned(),
                    NbtTag::String("minecraft:chests/test".to_owned()),
                )]))
            )],
            "only block entities on resolved blocks survive"
        );
    }

    /// Finds `(seed, start_chunk)` of a woodland mansion whose origin is in
    /// region `(0, 0)` and whose 5x5 neighbourhood has no pillager outpost
    /// (the only other structure that can start in the void biome and use
    /// dark-oak blocks, which would pollute the block counts below).
    fn mansion_start() -> (i64, i32, i32) {
        let (spacing, separation, salt, _) =
            placement_for(StructureKind::WoodlandMansion).expect("mansion placement set");
        for seed in 0..10_000i64 {
            let (scx, scz) = region_structure_chunk(seed, 0, 0, spacing, separation, salt);
            if structure_start_for_chunk(
                StructureKind::WoodlandMansion,
                seed,
                scx,
                scz,
                "minecraft:dark_forest",
            )
            .is_none()
            {
                continue;
            }
            let outpost_in_window = (-2..=2).any(|dx| {
                (-2..=2).any(|dz| {
                    structure_start_for_chunk(
                        StructureKind::PillagerOutpost,
                        seed,
                        scx + dx,
                        scz + dz,
                        "minecraft:the_void",
                    )
                    .is_some()
                })
            });
            if !outpost_in_window {
                return (seed, scx, scz);
            }
        }
        panic!("no isolated mansion start in region (0, 0) for seeds 0..10_000");
    }

    #[test]
    fn mansion_piece_boxes_reference_every_intersecting_chunk() {
        // WG-17 acceptance: references come from the assembled piece boxes,
        // not the old per-kind half-extent estimate. The mansion shell is
        // ±17/±13 (walls + roof overhang), tighter than the ±20 estimate but
        // still covering all eight neighbours; every intersecting chunk must
        // rebuild mansion blocks and nothing may leak outside the union.
        let palette = StructurePalette::default();
        let (seed, scx, scz) = mansion_start();
        let origin = (scx * 16 + 8, scz * 16 + 8);
        let start = structure_start_for_chunk(
            StructureKind::WoodlandMansion,
            seed,
            scx,
            scz,
            "minecraft:dark_forest",
        )
        .expect("mansion start");
        assert_eq!(start.pieces.len(), 1);
        assert_eq!(start.bounds.max_x - origin.0, 17, "piece-box x extent");
        assert_eq!(start.bounds.max_z - origin.1, 13, "piece-box z extent");
        assert_eq!(start.bounds.min_x - origin.0, -17);
        assert_eq!(start.bounds.min_z - origin.1, -13);
        // Only the mansion's origin biome is dark forest; every other
        // origin is a biome no structure can start in, so neighbour chunks
        // contain mansion blocks only (strongholds/mineshafts use other
        // palettes).
        let biome_at = |wx: i32, wz: i32| {
            if (wx, wz) == origin {
                "minecraft:dark_forest"
            } else {
                "minecraft:the_void"
            }
        };
        let mansion_blocks = |dx: i32, dz: i32| -> usize {
            let mut col = ChunkColumn::flat();
            place_structures_in_chunk_with_templates(
                seed,
                scx + dx,
                scz + dz,
                &mut col,
                &biome_at,
                &|_, _| 70,
                &palette,
                &BTreeMap::new(),
            );
            let mut count = 0;
            for x in 0..16usize {
                for z in 0..16usize {
                    for y in MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1 {
                        let block = col.get_block(x, y, z);
                        if block == palette.dark_oak_planks || block == palette.dark_oak_log {
                            count += 1;
                        }
                    }
                }
            }
            count
        };

        let mut intersecting = 0;
        for dz in -2..=2 {
            for dx in -2..=2 {
                let intersects = start
                    .pieces
                    .iter()
                    .any(|piece| piece.intersects_chunk_xz(scx + dx, scz + dz));
                let blocks = mansion_blocks(dx, dz);
                if intersects {
                    intersecting += 1;
                    assert!(
                        blocks > 0,
                        "intersecting chunk ({dx}, {dz}) did not rebuild the mansion"
                    );
                } else {
                    assert_eq!(
                        blocks, 0,
                        "mansion leaked into unreferenced chunk ({dx}, {dz})"
                    );
                }
            }
        }
        assert_eq!(intersecting, 9, "mansion must reference its 3x3 window");
    }

    /// A jigsaw block entity NBT compound as vanilla templates store it.
    fn jigsaw_nbt(facing: &str, name: &str, target: &str, pool: &str, joint: &str) -> NbtTag {
        NbtTag::Compound(BTreeMap::from([
            (
                "id".to_owned(),
                NbtTag::String("minecraft:jigsaw".to_owned()),
            ),
            ("facing".to_owned(), NbtTag::String(facing.to_owned())),
            ("name".to_owned(), NbtTag::String(name.to_owned())),
            ("target".to_owned(), NbtTag::String(target.to_owned())),
            ("pool".to_owned(), NbtTag::String(pool.to_owned())),
            ("joint".to_owned(), NbtTag::String(joint.to_owned())),
        ]))
    }

    /// `(pos, facing, name, target, pool, joint)` of a fixture connector.
    type ConnectorFixture = (
        [i32; 3],
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        &'static str,
    );

    /// One template that is both a solid block and a jigsaw hub.
    fn jigsaw_template(
        size: [i32; 3],
        state: u16,
        connectors: Vec<ConnectorFixture>,
    ) -> ResolvedStructureTemplate {
        ResolvedStructureTemplate {
            size,
            blocks: vec![([0, 0, 0], state)],
            block_entities: connectors
                .into_iter()
                .map(|(pos, facing, name, target, pool, joint)| {
                    (pos, jigsaw_nbt(facing, name, target, pool, joint))
                })
                .collect(),
            ..ResolvedStructureTemplate::default()
        }
    }

    fn fixture_village_templates() -> BTreeMap<String, ResolvedStructureTemplate> {
        BTreeMap::from([
            (
                "village/plains/town_centers/centre".to_owned(),
                jigsaw_template(
                    [5, 4, 5],
                    10,
                    vec![(
                        [2, 1, 4],
                        "south",
                        "minecraft:town_centre",
                        "minecraft:street",
                        "village/plains/streets",
                        "rollable",
                    )],
                ),
            ),
            (
                "village/plains/streets/street".to_owned(),
                jigsaw_template(
                    [9, 4, 5],
                    11,
                    vec![
                        (
                            [4, 1, 0],
                            "north",
                            "minecraft:street",
                            "minecraft:house",
                            "village/plains/houses",
                            "aligned",
                        ),
                        (
                            [8, 1, 2],
                            "east",
                            "minecraft:street_end",
                            "minecraft:terminator",
                            "village/plains/terminators",
                            "rollable",
                        ),
                    ],
                ),
            ),
            (
                "village/plains/houses/house".to_owned(),
                jigsaw_template(
                    [7, 4, 5],
                    12,
                    vec![([3, 1, 0], "north", "minecraft:house", "", "", "rollable")],
                ),
            ),
            (
                "village/plains/terminators/terminator".to_owned(),
                jigsaw_template(
                    [3, 4, 3],
                    13,
                    vec![([0, 1, 1], "west", "minecraft:terminator", "", "", "aligned")],
                ),
            ),
        ])
    }

    #[test]
    fn jigsaw_village_assembly_is_deterministic_and_bounded() {
        let templates = fixture_village_templates();
        let root_pools = ["village/plains/town_centers"];
        let envelope = relative_piece_boxes(StructureKind::Village, 42, 0, 0)
            .into_iter()
            .reduce(BoundingBox::union)
            .expect("village envelope");
        let assemble = || {
            assemble_jigsaw(
                42,
                0,
                0,
                &templates,
                &root_pools,
                Some(envelope),
                JIGSAW_MAX_DEPTH,
                JIGSAW_MAX_PIECES,
            )
        };
        let first = assemble();
        let second = assemble();
        assert_eq!(first, second, "same-seed assembly must be reproducible");
        assert!(
            first.pieces.len() >= 3,
            "expected town centre + street + house, got {:?}",
            first.pieces
        );
        assert!(first.pieces.len() <= JIGSAW_MAX_PIECES);
        assert!(first.attached >= 2, "expected at least two attachments");
        for piece in &first.pieces {
            assert!(
                envelope.contains(piece.bounds),
                "piece {:?} escaped the reference envelope",
                piece.template
            );
            assert!(piece.depth <= JIGSAW_MAX_DEPTH);
        }
        // Frontier order is fixed, so the root is always first and the
        // assembly never revisits a connector forever.
        assert_eq!(
            first.pieces[0].template,
            "village/plains/town_centers/centre"
        );
        assert_eq!(first.pieces[0].depth, 0);
        // Piece cap is a hard bound.
        let capped = assemble_jigsaw(
            42,
            0,
            0,
            &templates,
            &root_pools,
            Some(envelope),
            JIGSAW_MAX_DEPTH,
            1,
        );
        assert_eq!(capped.pieces.len(), 1);
    }

    #[test]
    fn template_entities_hand_off_transformed_spawns() {
        let template = ResolvedStructureTemplate {
            size: [4, 4, 4],
            blocks: vec![([0, 0, 0], 1)],
            block_entities: Vec::new(),
            entities: vec![
                TemplateEntity {
                    entity_type: "minecraft:villager".to_owned(),
                    position: [1.5, 1.0, 2.5],
                    rotation: [90.0, 0.0],
                    nbt: None,
                },
                // Far outside the generating chunk after placement.
                TemplateEntity {
                    entity_type: "minecraft:iron_golem".to_owned(),
                    position: [30.0, 1.0, 2.5],
                    rotation: [0.0, 0.0],
                    nbt: None,
                },
            ],
            ..ResolvedStructureTemplate::default()
        };
        let mut col = ChunkColumn::flat();
        let mut spawns = Vec::new();
        place_template_clipped_reporting(
            &mut col,
            0,
            0,
            0,
            [8, 64, 8],
            &template,
            Rotation::None,
            Mirror::None,
            &mut spawns,
        );
        assert_eq!(
            spawns,
            vec![TemplateEntitySpawn {
                entity_type: "minecraft:villager".to_owned(),
                position: [9.5, 65.0, 10.5],
                rotation: [90.0, 0.0],
                nbt: None,
            }],
            "only entities inside the chunk are handed off"
        );
        // Rebuilding the same chunk yields the same list.
        let mut again = Vec::new();
        place_template_clipped_reporting(
            &mut col,
            0,
            0,
            0,
            [8, 64, 8],
            &template,
            Rotation::None,
            Mirror::None,
            &mut again,
        );
        assert_eq!(again, spawns);
        // Rotation transforms position (fractional) and yaw.
        let mut rotated = Vec::new();
        place_template_clipped_reporting(
            &mut col,
            0,
            0,
            0,
            [8, 64, 8],
            &template,
            Rotation::Clockwise90,
            Mirror::None,
            &mut rotated,
        );
        assert_eq!(rotated.len(), 1);
        assert_eq!(rotated[0].position, [9.5, 65.0, 9.5]);
        assert_eq!(rotated[0].rotation[0], 180.0);
        // The non-reporting entry point stays infallible and discards spawns.
        place_template_clipped(
            &mut col,
            0,
            0,
            0,
            [8, 64, 8],
            &template,
            Rotation::None,
            Mirror::None,
        );
    }

    #[test]
    fn processor_rules_ignore_and_remap_template_states() {
        let template = ResolvedStructureTemplate {
            size: [3, 1, 1],
            blocks: vec![([0, 0, 0], 10), ([1, 0, 0], 11), ([2, 0, 0], 12)],
            processors: vec![
                ProcessorRule::BlockIgnore { state: 11 },
                ProcessorRule::BlockRotate { from: 12, to: 13 },
                ProcessorRule::BlockMirror { from: 10, to: 14 },
            ],
            ..ResolvedStructureTemplate::default()
        };
        let mut rotated = ChunkColumn::flat();
        place_template_clipped(
            &mut rotated,
            0,
            0,
            0,
            [0, 64, 0],
            &template,
            Rotation::Clockwise180,
            Mirror::None,
        );
        // 180° maps x -> 2 - x; ignored 11 never appears, 12 becomes 13.
        assert_eq!(rotated.get_block(0, 64, 0), 13);
        assert_eq!(rotated.get_block(2, 64, 0), 10);
        assert_eq!(rotated.get_block(1, 64, 0), 0);

        let mut mirrored = ChunkColumn::flat();
        place_template_clipped(
            &mut mirrored,
            0,
            0,
            0,
            [0, 64, 0],
            &template,
            Rotation::None,
            Mirror::LeftRight,
        );
        // Mirror maps x -> 2 - x and applies the mirror remap; the rotate
        // rule stays inactive without a rotation.
        assert_eq!(mirrored.get_block(0, 64, 0), 12);
        assert_eq!(mirrored.get_block(2, 64, 0), 14);
        assert_eq!(mirrored.get_block(1, 64, 0), 0);
    }

    #[test]
    fn chunk_pos_packing_roundtrips_signed_coordinates() {
        for (x, z) in [
            (0, 0),
            (1, -1),
            (-1, 1),
            (i32::MIN, i32::MAX),
            (12345, -67890),
        ] {
            assert_eq!(unpack_chunk_pos(pack_chunk_pos(x, z)), (x, z));
        }
    }

    #[test]
    fn persisted_structure_start_nbt_roundtrip_and_foreign_shapes() {
        let start = PersistedStructureStart {
            kind_id: "minecraft:village_plains".to_owned(),
            chunk_x: -3,
            chunk_z: 7,
            pieces: vec![
                BoundingBox {
                    min_x: -4,
                    min_y: MIN_WORLD_Y,
                    min_z: -9,
                    max_x: 20,
                    max_y: MAX_WORLD_Y_MINUS_1,
                    max_z: 8,
                },
                BoundingBox {
                    min_x: 10,
                    min_y: 60,
                    min_z: 0,
                    max_x: 11,
                    max_y: 65,
                    max_z: 1,
                },
            ],
            references: vec![(-4, 8), (-3, 7), (-2, 7)],
        };
        let tag = start.to_nbt();
        assert_eq!(
            PersistedStructureStart::from_nbt(&start.kind_id, &tag),
            Some(start)
        );

        // Wrong compound key type / missing coordinates: rejected, no panic.
        assert_eq!(
            PersistedStructureStart::from_nbt(
                "minecraft:village_plains",
                &NbtTag::String("x".into())
            ),
            None
        );
        let mut missing = BTreeMap::new();
        missing.insert("ChunkX".to_owned(), NbtTag::Int(1));
        assert_eq!(
            PersistedStructureStart::from_nbt(
                "minecraft:village_plains",
                &NbtTag::Compound(missing)
            ),
            None
        );
        // Foreign Children/BB/references shapes: tolerated field by field.
        let mut foreign = BTreeMap::new();
        foreign.insert("ChunkX".to_owned(), NbtTag::Int(1));
        foreign.insert("ChunkZ".to_owned(), NbtTag::Int(2));
        foreign.insert(
            "Children".to_owned(),
            NbtTag::List(vec![
                NbtTag::String("not-a-piece".into()),
                NbtTag::Compound(BTreeMap::from([(
                    "BB".to_owned(),
                    NbtTag::IntArray(vec![1, 2]),
                )])),
            ]),
        );
        foreign.insert("references".to_owned(), NbtTag::Int(4));
        foreign.insert("UnknownField".to_owned(), NbtTag::Long(9));
        let decoded =
            PersistedStructureStart::from_nbt("minecraft:test", &NbtTag::Compound(foreign))
                .unwrap();
        assert_eq!((decoded.chunk_x, decoded.chunk_z), (1, 2));
        assert!(decoded.pieces.is_empty());
        assert!(decoded.references.is_empty());
        // Oversized id rejected.
        assert_eq!(
            PersistedStructureStart::from_nbt(&"x".repeat(MAX_PERSISTED_ID_LEN + 1), &tag),
            None
        );
    }

    #[test]
    fn structure_references_nbt_roundtrip_and_malformed_tolerance() {
        let mut references = BTreeMap::new();
        references.insert("minecraft:village_plains".to_owned(), vec![(-1, 2), (0, 0)]);
        references.insert("minecraft:mineshaft".to_owned(), vec![(5, -5)]);
        let tag = structure_references_to_nbt(&references);
        assert_eq!(structure_references_from_nbt(Some(&tag)), references);

        // Non-compound, non-long-array and empty-id entries are dropped.
        let mut malformed = BTreeMap::new();
        malformed.insert("minecraft:village_plains".to_owned(), NbtTag::Int(1));
        malformed.insert(String::new(), NbtTag::LongArray(vec![0]));
        assert!(structure_references_from_nbt(Some(&NbtTag::Compound(malformed))).is_empty());
        assert!(structure_references_from_nbt(Some(&NbtTag::List(vec![]))).is_empty());
    }

    #[test]
    fn template_entities_nbt_roundtrip_and_malformed_entries() {
        let entities = vec![
            TemplateEntitySpawn {
                entity_type: "minecraft:villager".to_owned(),
                position: [12.5, 64.0, -3.25],
                rotation: [90.0, 0.0],
                nbt: Some(NbtTag::Compound(BTreeMap::from([(
                    "Profession".to_owned(),
                    NbtTag::String("minecraft:farmer".into()),
                )]))),
            },
            TemplateEntitySpawn {
                entity_type: "minecraft:witch".to_owned(),
                position: [0.0, 70.0, 1.0],
                rotation: [0.0, 0.0],
                nbt: None,
            },
        ];
        let tag = template_entities_to_nbt(&entities);
        assert_eq!(template_entities_from_nbt(Some(&tag)), entities);

        // Entries without a bounded id or a 3-value Pos are skipped.
        let malformed = NbtTag::List(vec![
            NbtTag::Compound(BTreeMap::from([(
                "Pos".to_owned(),
                NbtTag::List(vec![
                    NbtTag::Double(0.0),
                    NbtTag::Double(0.0),
                    NbtTag::Double(0.0),
                ]),
            )])),
            NbtTag::Compound(BTreeMap::from([
                ("id".to_owned(), NbtTag::String("minecraft:pig".into())),
                ("Pos".to_owned(), NbtTag::List(vec![NbtTag::Double(0.0)])),
            ])),
            NbtTag::String("not-an-entity".into()),
        ]);
        assert!(template_entities_from_nbt(Some(&malformed)).is_empty());
    }

    #[test]
    fn persisted_structures_for_chunk_anchors_starts_and_references() {
        let seed = 42;
        let biome = |_: i32, _: i32| "minecraft:plains";
        // Find a chunk with at least one anchored start by walking a small area.
        let (cx, cz) = (0..64)
            .flat_map(|x| (0..64).map(move |z| (x, z)))
            .find(|&(x, z)| {
                !persisted_structures_for_chunk(seed, x, z, &biome)
                    .starts
                    .is_empty()
            })
            .expect("some chunk in the search area has an anchored start");
        let persisted = persisted_structures_for_chunk(seed, cx, cz, &biome);
        assert!(!persisted.starts.is_empty());
        for start in &persisted.starts {
            assert_eq!((start.chunk_x, start.chunk_z), (cx, cz));
            assert!(!start.pieces.is_empty());
            // A start always references its own chunk.
            assert!(start.references.contains(&(cx, cz)));
            let id = &start.kind_id;
            assert!(
                persisted
                    .references
                    .get(id)
                    .is_some_and(|chunks| chunks.contains(&(cx, cz)))
            );
        }
        // Empty chunk: no anchored starts but still a valid (possibly empty) map.
        let (ex, ez) = (0..64)
            .flat_map(|x| (0..64).map(move |z| (x, z)))
            .find(|&(x, z)| {
                persisted_structures_for_chunk(seed, x, z, &biome)
                    .starts
                    .is_empty()
            })
            .expect("some chunk in the search area has no anchored start");
        assert!(
            persisted_structures_for_chunk(seed, ex, ez, &biome)
                .starts
                .is_empty()
        );
    }
}
