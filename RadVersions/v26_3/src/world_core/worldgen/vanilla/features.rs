//! Vanilla Overworld vegetation (`PlacedFeature`), data-driven ore, and cave-biome decoration pipeline.

use std::collections::BTreeMap;

use rad_core::registry_provider::RegistryProvider;
use serde_json::Value;

use super::biome::VanillaBiome;
use super::datapack::{BlockStateRef, PlacedFeatureDef, VanillaDatapack};
use super::random::Xoroshiro128PlusPlus;
use crate::world_core::anvil::{ChunkColumn, MAX_WORLD_Y, MIN_WORLD_Y};

/// Exclusive upper bound for placeable feature blocks (matching the world height).
const MAX_FEATURE_Y: i32 = 320;

/// Ordinal of the `underground_ores` decoration step in vanilla generation order.
const ORE_STEP: u32 = 6;

/// Hard cap on resolved ore positions per feature per chunk (perf bound).
const MAX_ORE_POSITIONS_PER_FEATURE: usize = 1024;

/// Hard cap on one ore blob's walk length (perf bound; vanilla sizes <= ~64).
const MAX_ORE_BLOB_SIZE: i32 = 256;

/// Heuristic ore kind for the no-datapack fallback path.
///
/// Mirrors the spec §2.2 Y-banded table as a single-kind partition (the
/// heuristic emits exactly one ore state per noise-threshold cell, unlike
/// vanilla's overlapping distributions): diamond only in its deep peak
/// band, redstone only below y=-32, lapis/gold in their shallow bands,
/// iron/copper mid-depth, coal above, emerald in mountains below sea
/// level. The stone/deepslate variant choice stays with the caller (it
/// knows the base cell), so this returns the kind only.
///
/// TODO(coordinator): adopt in `vanilla/mod.rs::ore_state_for` (one-line
/// mapping kind -> normal/deepslate state pair) when the heuristic path is
/// next touched there; the current hard bands there put redstone at
/// y=-15..15 and lapis at 16..32, outside the spec ranges this replaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeuristicOreKind {
    /// Coal ore (everywhere, shallow fallback band).
    Coal,
    /// Iron ore.
    Iron,
    /// Copper ore.
    Copper,
    /// Gold ore.
    Gold,
    /// Redstone ore (deep only).
    Redstone,
    /// Lapis lazuli ore.
    Lapis,
    /// Diamond ore (deep only).
    Diamond,
    /// Emerald ore (mountains only).
    Emerald,
}

/// Spec §2.2-aligned heuristic ore kind for height `wy` (see [`HeuristicOreKind`]).
#[must_use]
pub fn heuristic_ore_kind_for_y(wy: i32, mountain: bool) -> HeuristicOreKind {
    if mountain && wy < 0 {
        return HeuristicOreKind::Emerald;
    }
    match wy {
        -64..=-49 => HeuristicOreKind::Diamond,
        -48..=-33 => HeuristicOreKind::Redstone,
        -32..=-17 => HeuristicOreKind::Lapis,
        -16..=0 => HeuristicOreKind::Gold,
        1..=48 => HeuristicOreKind::Iron,
        49..=80 => HeuristicOreKind::Copper,
        _ => HeuristicOreKind::Coal,
    }
}

/// Block-state palette used by the vegetation decorators.
#[derive(Debug, Clone, Copy)]
pub struct FeaturePalette {
    /// Air state ID.
    pub air: u16,
    /// Oak log state ID.
    pub oak_log: u16,
    /// Oak leaves state ID.
    pub oak_leaves: u16,
    /// Birch log state ID.
    pub birch_log: u16,
    /// Birch leaves state ID.
    pub birch_leaves: u16,
    /// Spruce log state ID.
    pub spruce_log: u16,
    /// Spruce leaves state ID.
    pub spruce_leaves: u16,
    /// Jungle log state ID.
    pub jungle_log: u16,
    /// Jungle leaves state ID.
    pub jungle_leaves: u16,
    /// Acacia log state ID.
    pub acacia_log: u16,
    /// Acacia leaves state ID.
    pub acacia_leaves: u16,
    /// Dark oak log state ID.
    pub dark_oak_log: u16,
    /// Dark oak leaves state ID.
    pub dark_oak_leaves: u16,
    /// Cherry log state ID.
    pub cherry_log: u16,
    /// Cherry leaves state ID.
    pub cherry_leaves: u16,
    /// Mangrove log state ID.
    pub mangrove_log: u16,
    /// Mangrove leaves state ID.
    pub mangrove_leaves: u16,
    /// Pale oak log state ID.
    pub pale_oak_log: u16,
    /// Pale oak leaves state ID.
    pub pale_oak_leaves: u16,
    /// Short grass state ID.
    pub short_grass: u16,
    /// Leaf litter state ID (forest tree `place_on_ground` decorator).
    ///
    /// `WorldgenPalette` does not carry this block, so
    /// [`FeaturePalette::from_worldgen`] falls back to short grass; the
    /// datapack generator overrides it with the provider-resolved state
    /// (see `VanillaOverworldGenerator::leaf_litter_state`).
    pub leaf_litter: u16,
    /// Generic flower state ID.
    pub flower: u16,
    /// Dandelion state ID.
    pub dandelion: u16,
    /// Lower half of a tall grass plant.
    pub tall_grass_lower: u16,
    /// Upper half of a tall grass plant.
    pub tall_grass_upper: u16,
    /// Fern state ID.
    pub fern: u16,
    /// Dead bush state ID.
    pub dead_bush: u16,
    /// Brown mushroom state ID.
    pub brown_mushroom: u16,
    /// Red mushroom state ID.
    pub red_mushroom: u16,
    /// Mushroom stem state ID (huge mushroom trunk).
    pub mushroom_stem: u16,
    /// Brown mushroom block state ID (huge brown mushroom cap).
    pub brown_mushroom_block: u16,
    /// Red mushroom block state ID (huge red mushroom cap).
    pub red_mushroom_block: u16,
    /// Snow layer state ID.
    pub snow_layer: u16,
    /// Sand state ID.
    pub sand: u16,
    /// Red sand state ID.
    pub red_sand: u16,
    /// Cactus state ID.
    pub cactus: u16,
    /// Sugar cane state ID.
    pub sugar_cane: u16,
    /// Kelp state ID.
    pub kelp: u16,
    /// Gravel state ID (ocean-floor substrate checks).
    pub gravel: u16,
    /// Packed ice state ID (ice-spike / iceberg cones).
    pub packed_ice: u16,
    /// Snow block state ID.
    pub snow_block: u16,
    /// Seagrass state ID (provider-resolved; see
    /// [`FeaturePalette::resolve_provider_blocks`]).
    pub seagrass: u16,
    /// Sea pickle state ID (provider-resolved).
    pub sea_pickle: u16,
    /// Coral block state ID (provider-resolved, warm oceans).
    pub coral_block: u16,
    /// Coral fan state ID (provider-resolved, warm oceans).
    pub coral_fan: u16,
    /// Lily pad state ID (provider-resolved).
    pub lily_pad: u16,
    /// Vine state ID (provider-resolved).
    pub vine: u16,
    /// Glow lichen state ID (provider-resolved).
    pub glow_lichen: u16,
    /// Bamboo state ID (provider-resolved).
    pub bamboo: u16,
    /// Pumpkin state ID (provider-resolved).
    pub pumpkin: u16,
    /// Melon state ID (provider-resolved).
    pub melon: u16,
    /// Azure bluet state ID (provider-resolved flower species).
    pub azure_bluet: u16,
    /// Blue orchid state ID (provider-resolved flower species).
    pub blue_orchid: u16,
    /// Allium state ID (provider-resolved flower species).
    pub allium: u16,
    /// Oxeye daisy state ID (provider-resolved flower species).
    pub oxeye_daisy: u16,
    /// Cornflower state ID (provider-resolved flower species).
    pub cornflower: u16,
    /// Pink tulip state ID (provider-resolved flower species).
    pub pink_tulip: u16,
    /// Moss block state ID.
    pub moss_block: u16,
    /// Pointed dripstone state ID.
    pub pointed_dripstone: u16,
    /// Sculk state ID.
    pub sculk: u16,
    /// Dirt state ID.
    pub dirt: u16,
    /// Grass block state ID.
    pub grass_block: u16,
    /// Water source state ID.
    pub water: u16,
    /// Lava source state ID.
    pub lava: u16,
    /// Stone state ID.
    pub stone: u16,
    /// Deepslate state ID.
    pub deepslate: u16,
    /// Smooth basalt state ID (geode outer layer).
    pub smooth_basalt: u16,
    /// Calcite state ID (geode middle layer).
    pub calcite: u16,
    /// Budding amethyst state ID (geode alternate inner layer).
    pub budding_amethyst: u16,
    /// Amethyst block state ID (geode inner layer).
    pub amethyst_block: u16,
    /// Amethyst cluster state ID (geode inner placement).
    pub amethyst_cluster: u16,
    /// Small amethyst bud state ID.
    pub amethyst_bud_small: u16,
    /// Medium amethyst bud state ID.
    pub amethyst_bud_medium: u16,
    /// Large amethyst bud state ID.
    pub amethyst_bud_large: u16,
    /// Dripstone block state ID (speleothem base).
    pub dripstone_block: u16,
    /// Pointed dripstone hanging tip state ID.
    pub pointed_down_tip: u16,
    /// Pointed dripstone hanging frustum state ID.
    pub pointed_down_frustum: u16,
    /// Pointed dripstone hanging base state ID.
    pub pointed_down_base: u16,
    /// Pointed dripstone standing tip state ID.
    pub pointed_up_tip: u16,
    /// Pointed dripstone standing frustum state ID.
    pub pointed_up_frustum: u16,
    /// Pointed dripstone standing base state ID.
    pub pointed_up_base: u16,
    /// Cobblestone state ID (monster rooms).
    pub cobblestone: u16,
    /// Mossy cobblestone state ID (monster rooms).
    pub mossy_cobblestone: u16,
    /// Chest state ID (monster rooms).
    pub chest: u16,
    /// Spawner state ID (monster rooms).
    pub spawner: u16,
}

impl FeaturePalette {
    /// Builds the decoration palette from the resolved worldgen palette.
    #[must_use]
    pub fn from_worldgen(pal: &crate::world_core::worldgen::WorldgenPalette) -> Self {
        let ground = pal.ground_cover;
        Self {
            air: pal.air,
            oak_log: pal.oak_log,
            oak_leaves: pal.oak_leaves,
            birch_log: pal.birch_log,
            birch_leaves: pal.birch_leaves,
            spruce_log: pal.spruce_log,
            spruce_leaves: pal.spruce_leaves,
            jungle_log: pal.jungle_log,
            jungle_leaves: pal.jungle_leaves,
            acacia_log: pal.acacia_log,
            acacia_leaves: pal.acacia_leaves,
            dark_oak_log: pal.dark_oak_log,
            dark_oak_leaves: pal.dark_oak_leaves,
            cherry_log: pal.cherry_log,
            cherry_leaves: pal.cherry_leaves,
            mangrove_log: pal.mangrove_log,
            mangrove_leaves: pal.mangrove_leaves,
            pale_oak_log: pal.pale_oak_log,
            pale_oak_leaves: pal.pale_oak_leaves,
            short_grass: pal.short_grass,
            leaf_litter: pal.short_grass,
            flower: pal.poppy,
            dandelion: pal.dandelion,
            tall_grass_lower: ground.tall_grass_lower,
            tall_grass_upper: ground.tall_grass_upper,
            fern: ground.fern,
            dead_bush: ground.dead_bush,
            brown_mushroom: ground.brown_mushroom,
            red_mushroom: ground.red_mushroom,
            mushroom_stem: ground.mushroom_stem,
            brown_mushroom_block: ground.brown_mushroom_block,
            red_mushroom_block: ground.red_mushroom_block,
            lava: pal.lava,
            stone: pal.stone,
            deepslate: pal.deepslate,
            smooth_basalt: ground.smooth_basalt,
            calcite: ground.calcite,
            budding_amethyst: ground.budding_amethyst,
            amethyst_block: ground.amethyst_block,
            amethyst_cluster: ground.amethyst_cluster,
            amethyst_bud_small: ground.amethyst_bud_small,
            amethyst_bud_medium: ground.amethyst_bud_medium,
            amethyst_bud_large: ground.amethyst_bud_large,
            dripstone_block: ground.dripstone_block,
            pointed_down_tip: ground.pointed_down_tip,
            pointed_down_frustum: ground.pointed_down_frustum,
            pointed_down_base: ground.pointed_down_base,
            pointed_up_tip: ground.pointed_up_tip,
            pointed_up_frustum: ground.pointed_up_frustum,
            pointed_up_base: ground.pointed_up_base,
            cobblestone: pal.cobblestone,
            mossy_cobblestone: pal.mossy_cobblestone,
            chest: pal.chest,
            spawner: pal.spawner,
            snow_layer: ground.snow_layer,
            sand: pal.sand,
            red_sand: ground.red_sand,
            cactus: pal.cactus,
            sugar_cane: pal.sugar_cane,
            kelp: pal.kelp,
            gravel: pal.gravel,
            packed_ice: pal.packed_ice,
            snow_block: pal.snow_block,
            // Not carried by `WorldgenPalette`: left at the air marker so
            // placement stays disabled until `resolve_provider_blocks` runs
            // (the datapack generator must wire it like `leaf_litter_state`
            // in `vanilla/mod.rs`; see that method's docs).
            seagrass: pal.air,
            sea_pickle: pal.air,
            coral_block: pal.air,
            coral_fan: pal.air,
            lily_pad: pal.air,
            vine: pal.air,
            glow_lichen: pal.air,
            bamboo: pal.air,
            pumpkin: pal.air,
            melon: pal.air,
            azure_bluet: pal.air,
            blue_orchid: pal.air,
            allium: pal.air,
            oxeye_daisy: pal.air,
            cornflower: pal.air,
            pink_tulip: pal.air,
            moss_block: pal.moss_block,
            pointed_dripstone: pal.pointed_dripstone,
            sculk: pal.sculk,
            dirt: pal.dirt,
            grass_block: pal.grass_block,
            water: pal.water,
        }
    }

    /// Resolves the provider-only decoration blocks (seagrass, coral, … and
    /// the extra flower species) that `WorldgenPalette` does not carry.
    ///
    /// Blocks the provider does not know keep the air marker, which disables
    /// their placement. Wiring (coordinator, `vanilla/mod.rs`): call this on
    /// the feature palette when the generator is built from a datapack,
    /// exactly like the existing `leaf_litter_state` override; until then
    /// those decorations stay off on the datapack path while kelp, packed
    /// ice, gravel and snow block (all carried by `WorldgenPalette`) are live
    /// through [`Self::from_worldgen`].
    pub fn resolve_provider_blocks(&mut self, provider: &dyn RegistryProvider) {
        let opt = |name: &str| -> Option<u16> {
            provider
                .block_by_name(name)
                .map(|entry| entry.default_state)
        };
        if let Some(state) = opt("minecraft:seagrass") {
            self.seagrass = state;
        }
        if let Some(state) = opt("minecraft:sea_pickle") {
            self.sea_pickle = state;
        }
        if let Some(state) = opt("minecraft:tube_coral_block") {
            self.coral_block = state;
        }
        if let Some(state) = opt("minecraft:tube_coral_fan") {
            self.coral_fan = state;
        }
        if let Some(state) = opt("minecraft:lily_pad") {
            self.lily_pad = state;
        }
        if let Some(state) = opt("minecraft:vine") {
            self.vine = state;
        }
        if let Some(state) = opt("minecraft:glow_lichen") {
            self.glow_lichen = state;
        }
        if let Some(state) = opt("minecraft:bamboo") {
            self.bamboo = state;
        }
        if let Some(state) = opt("minecraft:pumpkin") {
            self.pumpkin = state;
        }
        if let Some(state) = opt("minecraft:melon") {
            self.melon = state;
        }
        if let Some(state) = opt("minecraft:azure_bluet") {
            self.azure_bluet = state;
        }
        if let Some(state) = opt("minecraft:blue_orchid") {
            self.blue_orchid = state;
        }
        if let Some(state) = opt("minecraft:allium") {
            self.allium = state;
        }
        if let Some(state) = opt("minecraft:oxeye_daisy") {
            self.oxeye_daisy = state;
        }
        if let Some(state) = opt("minecraft:cornflower") {
            self.cornflower = state;
        }
        if let Some(state) = opt("minecraft:pink_tulip") {
            self.pink_tulip = state;
        }
    }

    /// Copies the provider-resolved decoration fields (the exact set
    /// [`Self::resolve_provider_blocks`] fills) from `resolved` over
    /// this palette. Used by the datapack generator, whose decoration
    /// palette comes from the caller-supplied worldgen palette while
    /// the provider is only available at construction time.
    pub fn overlay_provider_resolved(&mut self, resolved: &FeaturePalette) {
        self.seagrass = resolved.seagrass;
        self.sea_pickle = resolved.sea_pickle;
        self.coral_block = resolved.coral_block;
        self.coral_fan = resolved.coral_fan;
        self.lily_pad = resolved.lily_pad;
        self.vine = resolved.vine;
        self.glow_lichen = resolved.glow_lichen;
        self.bamboo = resolved.bamboo;
        self.pumpkin = resolved.pumpkin;
        self.melon = resolved.melon;
        self.azure_bluet = resolved.azure_bluet;
        self.blue_orchid = resolved.blue_orchid;
        self.allium = resolved.allium;
        self.oxeye_daisy = resolved.oxeye_daisy;
        self.cornflower = resolved.cornflower;
        self.pink_tulip = resolved.pink_tulip;
    }

    /// Whether a provider-resolved block state is usable (not the air marker).
    #[must_use]
    pub fn is_resolved(&self, state: u16) -> bool {
        state != self.air
    }
}

impl Default for FeaturePalette {
    fn default() -> Self {
        Self {
            air: 0,
            oak_log: 19,
            oak_leaves: 20,
            birch_log: 21,
            birch_leaves: 22,
            spruce_log: 23,
            spruce_leaves: 24,
            jungle_log: 33,
            jungle_leaves: 34,
            acacia_log: 35,
            acacia_leaves: 36,
            dark_oak_log: 37,
            dark_oak_leaves: 38,
            cherry_log: 39,
            cherry_leaves: 40,
            mangrove_log: 41,
            mangrove_leaves: 42,
            pale_oak_log: 43,
            pale_oak_leaves: 44,
            short_grass: 25,
            leaf_litter: 54,
            flower: 26,
            dandelion: 45,
            tall_grass_lower: 46,
            tall_grass_upper: 47,
            fern: 48,
            dead_bush: 49,
            brown_mushroom: 50,
            red_mushroom: 51,
            mushroom_stem: 55,
            brown_mushroom_block: 56,
            red_mushroom_block: 57,
            lava: 58,
            stone: 59,
            deepslate: 76,
            smooth_basalt: 61,
            calcite: 62,
            budding_amethyst: 63,
            amethyst_block: 64,
            amethyst_cluster: 65,
            amethyst_bud_small: 66,
            amethyst_bud_medium: 67,
            amethyst_bud_large: 68,
            dripstone_block: 69,
            pointed_down_tip: 70,
            pointed_down_frustum: 71,
            pointed_down_base: 72,
            pointed_up_tip: 73,
            pointed_up_frustum: 74,
            pointed_up_base: 75,
            cobblestone: 77,
            mossy_cobblestone: 78,
            chest: 79,
            spawner: 80,
            snow_layer: 52,
            sand: 6,
            red_sand: 53,
            cactus: 27,
            sugar_cane: 28,
            kelp: 29,
            gravel: 81,
            packed_ice: 82,
            snow_block: 83,
            seagrass: 84,
            sea_pickle: 85,
            coral_block: 86,
            coral_fan: 87,
            lily_pad: 88,
            vine: 89,
            glow_lichen: 90,
            bamboo: 91,
            pumpkin: 92,
            melon: 93,
            azure_bluet: 94,
            blue_orchid: 95,
            allium: 96,
            oxeye_daisy: 97,
            cornflower: 98,
            pink_tulip: 99,
            moss_block: 30,
            pointed_dripstone: 31,
            sculk: 32,
            dirt: 5,
            grass_block: 2,
            water: 10,
        }
    }
}

/// Tree species placed by the Overworld vegetation decorator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeKind {
    /// Small-to-medium oak with a rounded blob canopy.
    Oak,
    /// Tall, wide-crowned oak variant.
    FancyOak,
    /// Narrow birch with a slim canopy.
    Birch,
    /// Conical, layered spruce.
    Spruce,
    /// Wide-crowned dark oak with a 2x2 trunk.
    DarkOak,
    /// Slanted acacia with a flat canopy.
    Acacia,
    /// Tall jungle tree.
    Jungle,
    /// Very tall, thick mega jungle tree.
    MegaJungle,
    /// Pink-canopied cherry tree.
    Cherry,
    /// Stilt-rooted mangrove.
    Mangrove,
    /// Pale oak from the pale garden.
    PaleOak,
}

/// Oak-only biome candidates.
const OAK_ONLY: &[TreeKind] = &[TreeKind::Oak];
/// Mixed oak forest candidates.
const FOREST_TREES: &[TreeKind] = &[TreeKind::Oak, TreeKind::Birch, TreeKind::FancyOak];
/// Birch-only biome candidates.
const BIRCH_ONLY: &[TreeKind] = &[TreeKind::Birch];
/// Spruce-only biome candidates.
const SPRUCE_ONLY: &[TreeKind] = &[TreeKind::Spruce];
/// Jungle biome candidates.
const JUNGLE_TREES: &[TreeKind] = &[TreeKind::Jungle, TreeKind::MegaJungle];
/// Acacia-only biome candidates.
const ACACIA_ONLY: &[TreeKind] = &[TreeKind::Acacia];
/// Dark oak-only biome candidates.
const DARK_OAK_ONLY: &[TreeKind] = &[TreeKind::DarkOak];
/// Cherry-only biome candidates.
const CHERRY_ONLY: &[TreeKind] = &[TreeKind::Cherry];
/// Mangrove-only biome candidates.
const MANGROVE_ONLY: &[TreeKind] = &[TreeKind::Mangrove];
/// Pale oak-only biome candidates.
const PALE_OAK_ONLY: &[TreeKind] = &[TreeKind::PaleOak];
/// No trees: oceans, caves, peaks without a tree feature, beaches, badlands.
const NO_TREES: &[TreeKind] = &[];

#[must_use]
pub fn set_decoration_seed(world_seed: i64, chunk_x: i32, chunk_z: i32) -> i64 {
    let mut rng = Xoroshiro128PlusPlus::from_seed(world_seed);
    let a = rng.next_long() | 1;
    let b = rng.next_long() | 1;
    (i64::from(chunk_x).wrapping_mul(a as i64))
        .wrapping_add(i64::from(chunk_z).wrapping_mul(b as i64))
        ^ world_seed
}

#[must_use]
pub fn set_feature_seed(deco_seed: i64, index: u32, step: u32) -> Xoroshiro128PlusPlus {
    let salt = i64::from(index).wrapping_add(i64::from(step).wrapping_mul(10_000));
    Xoroshiro128PlusPlus::from_seed(deco_seed.wrapping_add(salt))
}

/// Tree species that may be planted by a biome resource name.
fn tree_candidates_for_biome(name: &str) -> &'static [TreeKind] {
    let bare = name.strip_prefix("minecraft:").unwrap_or(name);
    match bare {
        "plains" | "sunflower_plains" | "meadow" | "swamp" => OAK_ONLY,
        "forest" | "flower_forest" | "dappled_forest" => FOREST_TREES,
        "birch_forest" | "old_growth_birch_forest" => BIRCH_ONLY,
        "taiga"
        | "snowy_taiga"
        | "snowy_plains"
        | "ice_spikes"
        | "old_growth_pine_taiga"
        | "old_growth_spruce_taiga"
        | "grove"
        | "snowy_slopes"
        | "windswept_hills"
        | "windswept_gravelly_hills"
        | "windswept_forest"
        | "stony_shore" => SPRUCE_ONLY,
        "jungle" | "sparse_jungle" | "bamboo_jungle" => JUNGLE_TREES,
        "savanna" | "savanna_plateau" | "windswept_savanna" => ACACIA_ONLY,
        "dark_forest" => DARK_OAK_ONLY,
        "pale_garden" => PALE_OAK_ONLY,
        "cherry_grove" => CHERRY_ONLY,
        "mangrove_swamp" => MANGROVE_ONLY,
        "wooded_badlands" => OAK_ONLY,
        // Explicitly treeless biomes (also wins over the family fallback,
        // which would otherwise map e.g. `stony_peaks` to spruce).
        "desert"
        | "badlands"
        | "eroded_badlands"
        | "beach"
        | "snowy_beach"
        | "river"
        | "frozen_river"
        | "warm_ocean"
        | "lukewarm_ocean"
        | "deep_lukewarm_ocean"
        | "ocean"
        | "deep_ocean"
        | "cold_ocean"
        | "deep_cold_ocean"
        | "frozen_ocean"
        | "deep_frozen_ocean"
        | "mushroom_fields"
        | "stony_peaks"
        | "frozen_peaks"
        | "jagged_peaks"
        | "lush_caves"
        | "dripstone_caves"
        | "deep_dark" => NO_TREES,
        // Family fallback so biomes added by newer versions still receive the
        // tree species of their climate family instead of nothing.
        _ => family_tree_candidates(bare),
    }
}

/// Species fallback for biome names without an explicit entry.
fn family_tree_candidates(bare: &str) -> &'static [TreeKind] {
    if bare.contains("forest") {
        FOREST_TREES
    } else if bare.contains("taiga")
        || bare.contains("grove")
        || bare.contains("snowy")
        || bare.contains("peaks")
        || bare.contains("slopes")
    {
        SPRUCE_ONLY
    } else if bare.contains("jungle") {
        JUNGLE_TREES
    } else if bare.contains("savanna") {
        ACACIA_ONLY
    } else if bare.contains("swamp") || bare.contains("badlands") {
        OAK_ONLY
    } else if bare.contains("cherry") {
        CHERRY_ONLY
    } else {
        &[]
    }
}

/// Number of tree placement passes per chunk.
///
/// Each pass picks one random column, looks up that column's biome and plants
/// one tree there with probability `trees per chunk / TREE_ATTEMPTS`, so the
/// expected attempts per chunk equal the area-weighted vanilla count for any
/// density (0.05 plains .. 50 jungle). The pass count must exceed the largest
/// biome count: with only 10 passes a 16-attempt biome (dark forest) is
/// capped at ten columns and the surplus attempts are wasted re-planting the
/// same column. 64 passes keep same-column collisions negligible while the
/// per-pass Bernoulli draw stays cheap.
const TREE_ATTEMPTS: u32 = 64;

/// Tree density over one column's worth of a biome, in expected blocks per chunk.
///
/// Values are derived from the vanilla biome feature lists and their
/// `placed_feature` count/rarity modifiers (for example `trees_plains` is a
/// weighted count of `{0: 19, 1: 1}` = 0.05 trees per chunk, while
/// `trees_birch_and_oak_leaf_litter` is 10.1). Forest ground cover is calibrated
/// against the seed-5 vanilla baseline world.
#[derive(Debug, Clone, Copy)]
struct BiomeDecoration {
    /// Expected trees per chunk.
    trees: f32,
    /// Expected short grass blocks per chunk.
    short_grass: f32,
    /// Fraction of grass that is a fern instead (taiga, jungle).
    fern_fraction: f32,
    /// Expected tall grass plants per chunk.
    tall_grass: f32,
    /// Expected flower blocks per chunk.
    flowers: f32,
    /// Expected dead bushes per chunk.
    dead_bush: f32,
    /// Expected cactus plants per chunk.
    cactus: f32,
    /// Expected sugar cane plants per chunk.
    sugar_cane: f32,
    /// Expected mushrooms per chunk.
    mushrooms: f32,
    /// Expected kelp stalks per chunk (ocean/river floors).
    kelp: f32,
    /// Expected seagrass tufts per chunk (ocean/river floors).
    seagrass: f32,
    /// Expected sea pickles per chunk (warm-ocean sand/gravel floors).
    sea_pickle: f32,
    /// Expected coral placements per chunk (warm/lukewarm oceans only).
    coral: f32,
    /// Expected lily pads per chunk (still water surfaces).
    lily_pad: f32,
    /// Expected vines grown on tree logs per chunk (jungle/dark forest).
    vines: f32,
    /// Expected bamboo stalks per chunk.
    bamboo: f32,
    /// Expected pumpkins per chunk (patch scatter).
    pumpkin: f32,
    /// Expected melons per chunk (patch scatter).
    melon: f32,
    /// Expected glow lichen patches per chunk (lush caves).
    glow_lichen: f32,
    /// Expected ice spikes / iceberg cones per chunk.
    ice_spikes: f32,
    /// Whether the top layer freezes and snow covers the surface.
    snow: bool,
}

impl BiomeDecoration {
    /// Bare profile with only a tree density.
    const fn trees(trees: f32) -> Self {
        Self {
            trees,
            short_grass: 0.0,
            fern_fraction: 0.0,
            tall_grass: 0.0,
            flowers: 0.0,
            dead_bush: 0.0,
            cactus: 0.0,
            sugar_cane: 0.0,
            mushrooms: 0.0,
            kelp: 0.0,
            seagrass: 0.0,
            sea_pickle: 0.0,
            coral: 0.0,
            lily_pad: 0.0,
            vines: 0.0,
            bamboo: 0.0,
            pumpkin: 0.0,
            melon: 0.0,
            glow_lichen: 0.0,
            ice_spikes: 0.0,
            snow: false,
        }
    }

    const fn grass(mut self, short_grass: f32) -> Self {
        self.short_grass = short_grass;
        self
    }

    const fn fern(mut self, fern_fraction: f32) -> Self {
        self.fern_fraction = fern_fraction;
        self
    }

    const fn tall(mut self, tall_grass: f32) -> Self {
        self.tall_grass = tall_grass;
        self
    }

    const fn flowers(mut self, flowers: f32) -> Self {
        self.flowers = flowers;
        self
    }

    const fn dead_bush(mut self, dead_bush: f32) -> Self {
        self.dead_bush = dead_bush;
        self
    }

    const fn cactus(mut self, cactus: f32) -> Self {
        self.cactus = cactus;
        self
    }

    const fn sugar_cane(mut self, sugar_cane: f32) -> Self {
        self.sugar_cane = sugar_cane;
        self
    }

    const fn mushrooms(mut self, mushrooms: f32) -> Self {
        self.mushrooms = mushrooms;
        self
    }

    const fn snow(mut self) -> Self {
        self.snow = true;
        self
    }

    const fn kelp(mut self, kelp: f32) -> Self {
        self.kelp = kelp;
        self
    }

    const fn seagrass(mut self, seagrass: f32) -> Self {
        self.seagrass = seagrass;
        self
    }

    const fn sea_pickle(mut self, sea_pickle: f32) -> Self {
        self.sea_pickle = sea_pickle;
        self
    }

    const fn coral(mut self, coral: f32) -> Self {
        self.coral = coral;
        self
    }

    const fn lily_pad(mut self, lily_pad: f32) -> Self {
        self.lily_pad = lily_pad;
        self
    }

    const fn vines(mut self, vines: f32) -> Self {
        self.vines = vines;
        self
    }

    const fn bamboo(mut self, bamboo: f32) -> Self {
        self.bamboo = bamboo;
        self
    }

    const fn pumpkin(mut self, pumpkin: f32) -> Self {
        self.pumpkin = pumpkin;
        self
    }

    const fn melon(mut self, melon: f32) -> Self {
        self.melon = melon;
        self
    }

    const fn glow_lichen(mut self, glow_lichen: f32) -> Self {
        self.glow_lichen = glow_lichen;
        self
    }

    const fn ice_spikes(mut self, ice_spikes: f32) -> Self {
        self.ice_spikes = ice_spikes;
        self
    }
}

/// No vegetation at all.
const BARE: BiomeDecoration = BiomeDecoration::trees(0.0);
/// Vanilla `trees_plains` (0.05/chunk) with dense open grass.
const PLAINS: BiomeDecoration = BiomeDecoration::trees(0.05)
    .grass(200.0)
    .tall(3.0)
    .flowers(20.0);
/// Vanilla `trees_birch_and_oak_leaf_litter` (10.1 attempts/chunk); measured
/// vanilla seed-5 forest keeps only ~2.9 short grass/chunk (canopy shade and
/// leaf litter cover the ground), so the grass expectation is calibrated to
/// the black-box count rather than the raw `patch_grass_forest` count.
const FOREST: BiomeDecoration = BiomeDecoration::trees(10.1).grass(4.5).flowers(2.0);
/// Flower forest: fewer trees but many flowers.
const FLOWER_FOREST: BiomeDecoration = BiomeDecoration::trees(6.1).grass(25.0).flowers(45.0);
/// Birch forests use `trees_birch` (10.1/chunk).
const BIRCH_FOREST: BiomeDecoration = BiomeDecoration::trees(10.1).grass(3.0).flowers(2.0);
/// Dark forest: `dark_forest_vegetation` count 16, mushrooms and few flowers.
const DARK_FOREST: BiomeDecoration = BiomeDecoration::trees(16.0)
    .grass(10.0)
    .flowers(2.0)
    .mushrooms(6.0)
    .vines(12.0);
/// Taiga family: `trees_taiga` (10.1/chunk), fern-heavy grass.
const TAIGA: BiomeDecoration = BiomeDecoration::trees(10.1)
    .grass(180.0)
    .fern(0.8)
    .flowers(2.0)
    .mushrooms(2.0)
    .pumpkin(1.0);
/// Old-growth taigas add a second mushroom pass.
const OLD_GROWTH_TAIGA: BiomeDecoration = BiomeDecoration::trees(10.1)
    .grass(180.0)
    .fern(0.8)
    .flowers(2.0)
    .mushrooms(4.0);
/// Snowy taiga: same trees as taiga plus a frozen top layer.
const SNOWY_TAIGA: BiomeDecoration = BiomeDecoration::trees(10.1)
    .grass(150.0)
    .fern(0.8)
    .flowers(2.0)
    .mushrooms(2.0)
    .snow();
/// Grove: spruce forest at altitude with snow.
const GROVE: BiomeDecoration = BiomeDecoration::trees(10.1).grass(5.0).snow();
/// Meadow: rare trees, flower-covered grass.
const MEADOW: BiomeDecoration = BiomeDecoration::trees(0.01).grass(90.0).flowers(80.0);
/// Cherry grove: cherry trees (10.1/chunk) with grass and cherry flowers.
const CHERRY_GROVE: BiomeDecoration = BiomeDecoration::trees(10.1)
    .grass(60.0)
    .flowers(20.0)
    .tall(3.0);
/// Jungle: `trees_jungle` count 50, dense grass with some ferns.
const JUNGLE: BiomeDecoration = BiomeDecoration::trees(50.1)
    .grass(255.0)
    .fern(0.25)
    .flowers(4.0)
    .vines(24.0)
    .melon(2.0);
/// Sparse jungle: `trees_sparse_jungle` count 2.
const SPARSE_JUNGLE: BiomeDecoration = BiomeDecoration::trees(2.1)
    .grass(200.0)
    .fern(0.25)
    .flowers(4.0);
/// Bamboo jungle: vanilla places bamboo instead of a tree feature, so only a
/// few stray trees remain on top of dense grass.
const BAMBOO_JUNGLE: BiomeDecoration = BiomeDecoration::trees(2.0)
    .grass(255.0)
    .fern(0.25)
    .flowers(4.0)
    .vines(12.0)
    .bamboo(32.0);
/// Savanna: `trees_savanna` count 1, tall grass and dense grass.
const SAVANNA: BiomeDecoration = BiomeDecoration::trees(1.1)
    .grass(250.0)
    .tall(19.0)
    .flowers(4.0);
/// Swamp: `trees_swamp` count 2, mushrooms and cane.
const SWAMP: BiomeDecoration = BiomeDecoration::trees(2.1)
    .grass(100.0)
    .flowers(2.0)
    .mushrooms(20.0)
    .sugar_cane(6.0)
    .lily_pad(4.0)
    .melon(1.0);
/// Mangrove swamp: `trees_mangrove` count 25 of a tree patch.
const MANGROVE_SWAMP: BiomeDecoration = BiomeDecoration::trees(12.0)
    .grass(100.0)
    .mushrooms(4.0)
    .sugar_cane(4.0);
/// Desert: no trees, dead bushes, cactus and some dry grass.
const DESERT: BiomeDecoration = BiomeDecoration::trees(0.0)
    .grass(20.0)
    .flowers(2.0)
    .dead_bush(8.0)
    .cactus(2.0)
    .sugar_cane(6.0);
/// Badlands: dry grass, dead bushes, cactus.
const BADLANDS: BiomeDecoration = BiomeDecoration::trees(0.0)
    .grass(20.0)
    .flowers(2.0)
    .dead_bush(4.0)
    .cactus(2.0)
    .sugar_cane(4.0);
/// Wooded badlands: `trees_badlands` count 5.
const WOODED_BADLANDS: BiomeDecoration = BiomeDecoration::trees(5.1)
    .grass(20.0)
    .flowers(2.0)
    .dead_bush(4.0);
/// Snowy plains/ice spikes: `trees_snowy` weighted count {0: 9, 1: 1} = 0.1.
const SNOWY_PLAINS: BiomeDecoration = BiomeDecoration::trees(0.1).grass(5.0).snow();
/// Peaks and slopes: no vegetation, snow cover.
const SNOWY_PEAKS: BiomeDecoration = BiomeDecoration::trees(0.0).snow();
/// Stony peaks: bare steep rock with sparse dry grass, no tree feature.
const STONY_PEAKS: BiomeDecoration = BiomeDecoration::trees(0.0).grass(5.0).flowers(1.0);
/// Windswept hills family: `trees_windswept_hills` = 0.1.
const WINDSWEPT: BiomeDecoration = BiomeDecoration::trees(0.1).grass(20.0).flowers(2.0);
/// Beach: no vegetation besides occasional cane.
const BEACH: BiomeDecoration = BiomeDecoration::trees(0.0).sugar_cane(6.0);
/// River banks: cane along the water.
const RIVER: BiomeDecoration = BiomeDecoration::trees(0.0)
    .sugar_cane(8.0)
    .seagrass(16.0)
    .lily_pad(2.0);
/// Pale garden: `pale_garden_vegetation` count 16.
const PALE_GARDEN: BiomeDecoration = BiomeDecoration::trees(16.0).grass(10.0).flowers(12.0);
/// Mushroom fields: no trees, mushrooms.
const MUSHROOM_FIELDS: BiomeDecoration = BiomeDecoration::trees(0.0).mushrooms(4.0);
/// Temperate ocean floor: kelp beds and seagrass meadows.
const OCEAN: BiomeDecoration = BiomeDecoration::trees(0.0)
    .kelp(4.0)
    .seagrass(24.0)
    .sea_pickle(1.0);
/// Deep ocean: sparser kelp/seagrass than the shallow temperate ocean.
const DEEP_OCEAN: BiomeDecoration = BiomeDecoration::trees(0.0).kelp(2.0).seagrass(16.0);
/// Cold oceans: thin seagrass, little kelp, no pickles/coral.
const COLD_OCEAN: BiomeDecoration = BiomeDecoration::trees(0.0).kelp(2.0).seagrass(12.0);
/// Frozen oceans: sparse seagrass under the ice, iceberg cones at the surface.
const FROZEN_OCEAN: BiomeDecoration = BiomeDecoration::trees(0.0).seagrass(4.0).ice_spikes(0.4);
/// Warm ocean: kelp/seagrass plus coral blocks/fans and sea pickles.
const WARM_OCEAN: BiomeDecoration = BiomeDecoration::trees(0.0)
    .kelp(4.0)
    .seagrass(24.0)
    .sea_pickle(3.0)
    .coral(10.0);
/// Lukewarm oceans: coral thins out with depth/temperature.
const LUKEWARM_OCEAN: BiomeDecoration = BiomeDecoration::trees(0.0)
    .kelp(4.0)
    .seagrass(24.0)
    .sea_pickle(2.0)
    .coral(3.0);
/// Deep lukewarm: no coral (too dark), pickles rare.
const DEEP_LUKEWARM_OCEAN: BiomeDecoration = BiomeDecoration::trees(0.0)
    .kelp(2.0)
    .seagrass(16.0)
    .sea_pickle(1.0);
/// Ice spikes biome: sparse spruce (trees_snowy) plus packed-ice spikes.
const ICE_SPIKES: BiomeDecoration = BiomeDecoration::trees(0.1)
    .grass(5.0)
    .snow()
    .ice_spikes(0.8);
/// Lush caves: glow lichen on cave floors, mushrooms.
const LUSH_CAVES: BiomeDecoration = BiomeDecoration::trees(0.0).mushrooms(4.0).glow_lichen(24.0);
/// Dripstone caves: sparse glow lichen.
const DRIPSTONE_CAVES: BiomeDecoration = BiomeDecoration::trees(0.0).glow_lichen(6.0);

/// Decoration profile for a biome resource name (or coarse biome name).
fn decoration_for_biome(name: &str) -> BiomeDecoration {
    let bare = name.strip_prefix("minecraft:").unwrap_or(name);
    match bare {
        "plains" | "sunflower_plains" => PLAINS,
        "forest" | "dappled_forest" => FOREST,
        "birch_forest" | "old_growth_birch_forest" => BIRCH_FOREST,
        "flower_forest" => FLOWER_FOREST,
        "dark_forest" => DARK_FOREST,
        "taiga" => TAIGA,
        "snowy_taiga" => SNOWY_TAIGA,
        "old_growth_pine_taiga" | "old_growth_spruce_taiga" => OLD_GROWTH_TAIGA,
        "grove" => GROVE,
        "meadow" => MEADOW,
        "cherry_grove" => CHERRY_GROVE,
        "jungle" => JUNGLE,
        "bamboo_jungle" => BAMBOO_JUNGLE,
        "sparse_jungle" => SPARSE_JUNGLE,
        "savanna" | "savanna_plateau" | "windswept_savanna" => SAVANNA,
        "swamp" => SWAMP,
        "mangrove_swamp" => MANGROVE_SWAMP,
        "desert" => DESERT,
        "badlands" | "eroded_badlands" => BADLANDS,
        "wooded_badlands" => WOODED_BADLANDS,
        "snowy_plains" => SNOWY_PLAINS,
        "ice_spikes" => ICE_SPIKES,
        "ocean" => OCEAN,
        "deep_ocean" => DEEP_OCEAN,
        "cold_ocean" | "deep_cold_ocean" => COLD_OCEAN,
        "frozen_ocean" | "deep_frozen_ocean" => FROZEN_OCEAN,
        "warm_ocean" => WARM_OCEAN,
        "lukewarm_ocean" => LUKEWARM_OCEAN,
        "deep_lukewarm_ocean" => DEEP_LUKEWARM_OCEAN,
        "lush_caves" => LUSH_CAVES,
        "dripstone_caves" => DRIPSTONE_CAVES,
        "snowy_slopes" | "frozen_peaks" | "jagged_peaks" => SNOWY_PEAKS,
        "windswept_hills" | "windswept_gravelly_hills" | "windswept_forest" | "stony_shore" => {
            WINDSWEPT
        }
        "stony_peaks" => STONY_PEAKS,
        "beach" | "snowy_beach" => BEACH,
        "river" | "frozen_river" => RIVER,
        "pale_garden" => PALE_GARDEN,
        "mushroom_fields" => MUSHROOM_FIELDS,
        _ if bare.contains("ocean") => BARE,
        _ => BARE,
    }
}

/// Picks a tree species for the biome resource `name`.
///
/// Sole production caller is `decorate_chunk_named` with the deco-seeded
/// `tree_rng` (`set_feature_seed(deco_seed, 0, 9)`), so the bounded draw uses
/// the proven Java-31 variant for feature-placement streams.
fn tree_kind_for_biome(name: &str, rng: &mut Xoroshiro128PlusPlus) -> Option<TreeKind> {
    let candidates = tree_candidates_for_biome(name);
    if candidates.is_empty() {
        return None;
    }
    // The forest family uses the datapack `random_selector` of
    // `trees_birch_and_oak_leaf_litter`: birch chance 0.20, fancy oak chance
    // 0.10, otherwise the default oak. That reproduces the measured vanilla
    // oak:birch log ratio (about 83:17) instead of an even three-way split.
    let bare = name.strip_prefix("minecraft:").unwrap_or(name);
    if matches!(bare, "forest" | "flower_forest" | "dappled_forest") {
        let roll = rng.next_float();
        return Some(if roll < 0.20 {
            TreeKind::Birch
        } else if roll < 0.30 {
            TreeKind::FancyOak
        } else {
            TreeKind::Oak
        });
    }
    Some(candidates[rng.next_int_bounded_java31(candidates.len() as u32) as usize])
}

fn set_if_in_chunk(col: &mut ChunkColumn, lx: isize, wy: i32, lz: isize, block: u16) {
    if (0..16).contains(&lx) && (0..16).contains(&lz) && (MIN_WORLD_Y..MAX_FEATURE_Y).contains(&wy)
    {
        col.set_block(lx as usize, wy, lz as usize, block);
    }
}

/// Pushes one full square leaf layer into `cells`.
///
/// Vanilla trims canopy corners irregularly; with column-local generation the
/// full layers reproduce the measured vanilla leaf-per-tree counts (~51)
/// once border clipping is filtered out, so the corners are kept.
fn leaf_disc_cells(
    cells: &mut Vec<(isize, i32, isize)>,
    cx: isize,
    y: i32,
    cz: isize,
    radius: isize,
) {
    for dx in -radius..=radius {
        for dz in -radius..=radius {
            cells.push((cx + dx, y, cz + dz));
        }
    }
}

/// All leaf states of the palette (for canopy-occupancy checks).
fn all_leaf_states(palette: &FeaturePalette) -> [u16; 9] {
    [
        palette.oak_leaves,
        palette.birch_leaves,
        palette.spruce_leaves,
        palette.jungle_leaves,
        palette.acacia_leaves,
        palette.dark_oak_leaves,
        palette.cherry_leaves,
        palette.mangrove_leaves,
        palette.pale_oak_leaves,
    ]
}

/// Log and leaf states used by `kind`.
fn tree_blocks(kind: TreeKind, palette: &FeaturePalette) -> (u16, u16) {
    match kind {
        TreeKind::Oak | TreeKind::FancyOak => (palette.oak_log, palette.oak_leaves),
        TreeKind::Birch => (palette.birch_log, palette.birch_leaves),
        TreeKind::Spruce => (palette.spruce_log, palette.spruce_leaves),
        TreeKind::Jungle | TreeKind::MegaJungle => (palette.jungle_log, palette.jungle_leaves),
        TreeKind::Acacia => (palette.acacia_log, palette.acacia_leaves),
        TreeKind::DarkOak => (palette.dark_oak_log, palette.dark_oak_leaves),
        TreeKind::Cherry => (palette.cherry_log, palette.cherry_leaves),
        TreeKind::Mangrove => (palette.mangrove_log, palette.mangrove_leaves),
        TreeKind::PaleOak => (palette.pale_oak_log, palette.pale_oak_leaves),
    }
}

/// Trunk height in blocks for `kind`.
///
/// Reached in production only via `place_tree` from `decorate_chunk_named`
/// with the deco-seeded `tree_rng`, so bounded draws use the Java-31 variant
/// proven for feature-placement streams.
fn tree_height(kind: TreeKind, rng: &mut Xoroshiro128PlusPlus) -> i32 {
    match kind {
        TreeKind::Oak => 4 + rng.next_int_bounded_java31(3) as i32,
        TreeKind::FancyOak => 6 + rng.next_int_bounded_java31(3) as i32,
        TreeKind::Birch => 5 + rng.next_int_bounded_java31(3) as i32,
        TreeKind::Spruce => 6 + rng.next_int_bounded_java31(4) as i32,
        // Measured vanilla dark oak trunks are 7..9 high (black-box seed-42
        // forest census: modes 7/8/9), not the 5..7 of a plain oak.
        TreeKind::DarkOak => 7 + rng.next_int_bounded_java31(3) as i32,
        TreeKind::Acacia => 5 + rng.next_int_bounded_java31(3) as i32,
        TreeKind::Jungle => 8 + rng.next_int_bounded_java31(5) as i32,
        TreeKind::MegaJungle => 10 + rng.next_int_bounded_java31(5) as i32,
        TreeKind::Cherry => 6 + rng.next_int_bounded_java31(3) as i32,
        TreeKind::Mangrove => 5 + rng.next_int_bounded_java31(3) as i32,
        TreeKind::PaleOak => 6 + rng.next_int_bounded_java31(3) as i32,
    }
}

/// Horizontal trunk lean of `kind` at trunk layer `dy` (`height - 1` is the top log).
fn trunk_lean(kind: TreeKind, dy: i32, height: i32) -> isize {
    match kind {
        TreeKind::Acacia if dy >= height - 2 => 1,
        _ => 0,
    }
}

/// Every solid cell (trunk logs plus mangrove stilt roots) of a tree, relative to its base.
fn trunk_cells(kind: TreeKind, height: i32) -> Vec<(isize, i32, isize)> {
    let mut cells = Vec::with_capacity(height as usize * 4 + 4);
    for dy in 0..height {
        match kind {
            TreeKind::DarkOak | TreeKind::MegaJungle => {
                for (dx, dz) in [(0isize, 0isize), (1, 0), (0, 1), (1, 1)] {
                    cells.push((dx, dy, dz));
                }
            }
            _ => cells.push((trunk_lean(kind, dy, height), dy, 0)),
        }
    }
    if kind == TreeKind::Mangrove {
        for (dx, dz) in [(-1isize, 0isize), (1, 0), (0, -1), (0, 1)] {
            cells.push((dx, 0, dz));
        }
    }
    cells
}

/// Every canopy cell of a tree of `kind` whose trunk top is at
/// `(top_x, top_y, top_z)` (the geometry of [`place_canopy`]).
fn canopy_cells(
    kind: TreeKind,
    top_x: isize,
    top_y: i32,
    top_z: isize,
    height: i32,
) -> Vec<(isize, i32, isize)> {
    let mut cells = Vec::new();
    match kind {
        TreeKind::Oak => {
            leaf_disc_cells(&mut cells, top_x, top_y - 2, top_z, 2);
            leaf_disc_cells(&mut cells, top_x, top_y - 1, top_z, 2);
            leaf_disc_cells(&mut cells, top_x, top_y, top_z, 1);
            cells.push((top_x, top_y + 1, top_z));
        }
        TreeKind::FancyOak => {
            leaf_disc_cells(&mut cells, top_x, top_y - 3, top_z, 1);
            leaf_disc_cells(&mut cells, top_x, top_y - 2, top_z, 2);
            leaf_disc_cells(&mut cells, top_x, top_y - 1, top_z, 3);
            leaf_disc_cells(&mut cells, top_x, top_y, top_z, 2);
            leaf_disc_cells(&mut cells, top_x, top_y + 1, top_z, 1);
        }
        TreeKind::Birch => {
            // Measured vanilla birch canopy footprints are ~24-30 columns
            // (one radius-2 disc), not a radius-1 column.
            leaf_disc_cells(&mut cells, top_x, top_y - 2, top_z, 2);
            leaf_disc_cells(&mut cells, top_x, top_y - 1, top_z, 1);
            leaf_disc_cells(&mut cells, top_x, top_y, top_z, 1);
            cells.push((top_x, top_y + 1, top_z));
        }
        TreeKind::Spruce => {
            // Layered conical skirt: wide at the bottom, narrowing to the tip.
            let base_y = top_y - height + 1;
            for dy in 2..height {
                let remaining = height - dy;
                let radius = if remaining >= 5 {
                    3
                } else if remaining >= 3 {
                    2
                } else if remaining >= 1 {
                    1
                } else {
                    0
                };
                leaf_disc_cells(&mut cells, top_x, base_y + dy, top_z, radius);
            }
            cells.push((top_x, top_y + 1, top_z));
        }
        TreeKind::Jungle => {
            leaf_disc_cells(&mut cells, top_x, top_y - 3, top_z, 1);
            leaf_disc_cells(&mut cells, top_x, top_y - 2, top_z, 2);
            leaf_disc_cells(&mut cells, top_x, top_y - 1, top_z, 2);
            leaf_disc_cells(&mut cells, top_x, top_y, top_z, 1);
            cells.push((top_x, top_y + 1, top_z));
        }
        TreeKind::MegaJungle => {
            leaf_disc_cells(&mut cells, top_x, top_y - 4, top_z, 2);
            leaf_disc_cells(&mut cells, top_x, top_y - 3, top_z, 3);
            leaf_disc_cells(&mut cells, top_x, top_y - 2, top_z, 3);
            leaf_disc_cells(&mut cells, top_x, top_y - 1, top_z, 2);
            leaf_disc_cells(&mut cells, top_x, top_y, top_z, 1);
        }
        TreeKind::Acacia => {
            // Flat, wide umbrella canopy above the slanted trunk.
            leaf_disc_cells(&mut cells, top_x, top_y - 1, top_z, 2);
            leaf_disc_cells(&mut cells, top_x, top_y, top_z, 2);
            leaf_disc_cells(&mut cells, top_x, top_y + 1, top_z, 1);
        }
        TreeKind::DarkOak => {
            leaf_disc_cells(&mut cells, top_x, top_y - 2, top_z, 2);
            leaf_disc_cells(&mut cells, top_x, top_y - 1, top_z, 3);
            leaf_disc_cells(&mut cells, top_x, top_y, top_z, 2);
            leaf_disc_cells(&mut cells, top_x, top_y + 1, top_z, 1);
        }
        TreeKind::Cherry => {
            leaf_disc_cells(&mut cells, top_x, top_y - 2, top_z, 2);
            leaf_disc_cells(&mut cells, top_x, top_y - 1, top_z, 3);
            leaf_disc_cells(&mut cells, top_x, top_y, top_z, 2);
            leaf_disc_cells(&mut cells, top_x, top_y + 1, top_z, 1);
            // Drooping edges give the cherry its rounded silhouette.
            for (dx, dz) in [(2isize, 0isize), (-2, 0), (0, 2), (0, -2)] {
                cells.push((top_x + dx, top_y - 2, top_z + dz));
            }
        }
        TreeKind::Mangrove => {
            leaf_disc_cells(&mut cells, top_x, top_y - 1, top_z, 2);
            leaf_disc_cells(&mut cells, top_x, top_y, top_z, 2);
            leaf_disc_cells(&mut cells, top_x, top_y + 1, top_z, 1);
        }
        TreeKind::PaleOak => {
            leaf_disc_cells(&mut cells, top_x, top_y - 2, top_z, 2);
            leaf_disc_cells(&mut cells, top_x, top_y - 1, top_z, 2);
            leaf_disc_cells(&mut cells, top_x, top_y, top_z, 1);
            // Hanging pale leaves below the canopy rim.
            for (dx, dz) in [(2isize, 0isize), (-2, 0), (0, 2), (0, -2)] {
                cells.push((top_x + dx, top_y - 2, top_z + dz));
                cells.push((top_x + dx, top_y - 3, top_z + dz));
            }
        }
    }

    cells
}

/// Places the species-specific canopy around the top of the trunk.
///
/// Canopy cells only replace air or existing leaves; solid cells (terrain
/// bumps, other trunks) are skipped rather than failing the tree, matching
/// the vanilla foliage placer. A strict fail-the-tree check instead thins
/// tall trees on slopes far below their measured density.
#[allow(clippy::too_many_arguments)]
fn place_canopy(
    col: &mut ChunkColumn,
    kind: TreeKind,
    top_x: isize,
    top_y: i32,
    top_z: isize,
    height: i32,
    leaves: u16,
    palette: &FeaturePalette,
) {
    let leaf_states = all_leaf_states(palette);
    for (x, y, z) in canopy_cells(kind, top_x, top_y, top_z, height) {
        if !(0..16).contains(&x)
            || !(0..16).contains(&z)
            || !(MIN_WORLD_Y..MAX_FEATURE_Y).contains(&y)
        {
            continue;
        }
        let block = col.get_block(x as usize, y, z as usize);
        if block == palette.air || leaf_states.contains(&block) {
            col.set_block(x as usize, y, z as usize, leaves);
        }
    }
}

/// Widest canopy radius of `kind` (the ground footprint leaf litter covers).
fn canopy_ground_radius(kind: TreeKind) -> isize {
    match kind {
        TreeKind::Oak => 2,
        TreeKind::FancyOak => 3,
        TreeKind::Birch => 1,
        TreeKind::Spruce => 3,
        TreeKind::Jungle => 2,
        TreeKind::MegaJungle => 3,
        TreeKind::Acacia => 2,
        TreeKind::DarkOak => 3,
        TreeKind::Cherry => 3,
        TreeKind::Mangrove => 2,
        TreeKind::PaleOak => 2,
    }
}

/// Scatters leaf litter on the ground under the canopy of a just-planted tree.
///
/// Mirrors the datapack `place_on_ground` decorator of the leaf-litter tree
/// features (`tries: 96`/`150`, height search 2): each try picks a random
/// offset in the square of the widest canopy layer (birch, whose canopy is a
/// single radius-1 column, uses radius 2 so its litter ring is not a stub),
/// scans down from just above the trunk base for the first solid block, and
/// places litter on top of it when that block is grass or dirt and the cell
/// above is air. Repeated tries saturate the footprint, giving roughly
/// twenty litter blocks per tree (measured vanilla: ~23/tree).
fn place_leaf_litter(
    col: &mut ChunkColumn,
    lx: isize,
    base_y: i32,
    lz: isize,
    kind: TreeKind,
    palette: &FeaturePalette,
    rng: &mut Xoroshiro128PlusPlus,
) {
    let radius = if kind == TreeKind::Birch {
        2
    } else {
        canopy_ground_radius(kind)
    };
    let span = (2 * radius + 1) as u32;
    let leaf_states = all_leaf_states(palette);
    for _ in 0..150 {
        let dx = rng.next_int_bounded_java31(span) as isize - radius;
        let dz = rng.next_int_bounded_java31(span) as isize - radius;
        let x = lx + dx;
        let z = lz + dz;
        if !(0..16).contains(&x) || !(0..16).contains(&z) || (dx == 0 && dz == 0) {
            continue;
        }
        // Scan down from one block above the trunk base for the ground top.
        // Air and leaves are transparent to the search (a short oak's lowest
        // canopy layer sits at the trunk base level over its own footprint);
        // any other block stops it. The search is bounded to a few blocks
        // below the base, matching the decorator's small height window.
        let mut ground: Option<i32> = None;
        let mut y = base_y + 1;
        while y >= (base_y - 3).max(MIN_WORLD_Y) {
            let block = col.get_block(x as usize, y, z as usize);
            if block == palette.grass_block || block == palette.dirt {
                ground = Some(y);
                break;
            }
            if block != palette.air && !leaf_states.contains(&block) {
                break;
            }
            y -= 1;
        }
        let Some(ground_y) = ground else { continue };
        if col.get_block(x as usize, ground_y + 1, z as usize) == palette.air {
            col.set_block(x as usize, ground_y + 1, z as usize, palette.leaf_litter);
        }
    }
}

/// Plants one tree, returning `false` when the site is unsuitable or the trunk
/// would leave the chunk.
///
/// The whole trunk (and mangrove root cluster) must lie inside the chunk: a
/// trunk is never clipped, so no isolated border logs are produced. The canopy
/// may be clipped by the chunk edge and skips solid cells instead of failing
/// (see [`place_canopy`]). A tree also fails when its trunk would pass through
/// an occupied cell, which is part of the survival filtering that thins dense
/// forest planting towards the measured density. When `leaf_litter` is set,
/// the leaf-litter ground decorator runs after a successful planting.
#[allow(clippy::too_many_arguments)]
fn place_tree(
    col: &mut ChunkColumn,
    lx: isize,
    base_y: i32,
    lz: isize,
    kind: TreeKind,
    leaf_litter: bool,
    palette: &FeaturePalette,
    rng: &mut Xoroshiro128PlusPlus,
) -> bool {
    let (log, leaves) = tree_blocks(kind, palette);
    let height = tree_height(kind, rng);
    let cells = trunk_cells(kind, height);

    // Chunk-border safety: the entire trunk must be inside this chunk.
    for &(dx, dy, dz) in &cells {
        let x = lx + dx;
        let z = lz + dz;
        let y = base_y + dy;
        if !(0..16).contains(&x)
            || !(0..16).contains(&z)
            || !(MIN_WORLD_Y..MAX_FEATURE_Y).contains(&y)
        {
            return false;
        }
    }

    // Saplings only grow on dirt or grass; every base cell needs soil below.
    for &(dx, _, dz) in cells.iter().filter(|cell| cell.1 == 0) {
        let below = col.get_block((lx + dx) as usize, base_y - 1, (lz + dz) as usize);
        if below != palette.dirt && below != palette.grass_block {
            return false;
        }
    }

    let top_x = lx + trunk_lean(kind, height - 1, height);
    let top_y = base_y + height - 1;

    // Occupancy / survival: trunk cells must be empty. Canopy cells that hit
    // a solid block are skipped by the foliage placer instead of failing
    // the tree (see place_canopy).
    for &(dx, dy, dz) in &cells {
        let block = col.get_block((lx + dx) as usize, base_y + dy, (lz + dz) as usize);
        if block != palette.air {
            return false;
        }
    }

    place_canopy(col, kind, top_x, top_y, lz, height, leaves, palette);
    for &(dx, dy, dz) in &cells {
        set_if_in_chunk(col, lx + dx, base_y + dy, lz + dz, log);
    }
    if leaf_litter {
        place_leaf_litter(col, lx, base_y, lz, kind, palette, rng);
    }
    true
}

/// Plants one huge mushroom at `(lx, base_y, lz)`, returning `false` when the
/// site is unsuitable.
///
/// Geometry measured black-box on the seed-42 dark forest: stems are 4..6
/// blocks of mushroom stem on grass/dirt; the brown cap is a single
/// corner-trimmed radius-3 disc on top of the stem, the red cap a dome of
/// corner-trimmed radius-2/radius-2/radius-1 discs plus the centre cell.
fn place_giant_mushroom(
    col: &mut ChunkColumn,
    lx: isize,
    base_y: i32,
    lz: isize,
    palette: &FeaturePalette,
    rng: &mut Xoroshiro128PlusPlus,
) -> bool {
    if palette.mushroom_stem == palette.air {
        return false;
    }
    let brown = rng.next_float() < 0.5;
    let cap_block = if brown {
        palette.brown_mushroom_block
    } else {
        palette.red_mushroom_block
    };
    if cap_block == palette.air {
        return false;
    }
    let below = col.get_block(lx as usize, base_y - 1, lz as usize);
    if below != palette.grass_block && below != palette.dirt {
        return false;
    }
    let stem_h = 4 + rng.next_int_bounded_java31(3) as i32;
    for dy in 0..stem_h {
        let block = col.get_block(lx as usize, base_y + dy, lz as usize);
        if block != palette.air {
            return false;
        }
    }
    let cap_y = base_y + stem_h;
    let layers: &[(i32, isize)] = if brown {
        &[(0, 3)]
    } else {
        &[(0, 2), (1, 2), (2, 1), (3, 0)]
    };
    let leaf_states = all_leaf_states(palette);
    for &(dy, radius) in layers {
        let y = cap_y + dy;
        if !(MIN_WORLD_Y..MAX_FEATURE_Y).contains(&y) {
            return false;
        }
        for dx in -radius..=radius {
            for dz in -radius..=radius {
                if dx.abs() == radius && dz.abs() == radius && radius > 0 {
                    continue;
                }
                let (x, z) = (lx + dx, lz + dz);
                if !(0..16).contains(&x) || !(0..16).contains(&z) {
                    continue;
                }
                let block = col.get_block(x as usize, y, z as usize);
                if block != palette.air && !leaf_states.contains(&block) {
                    return false;
                }
            }
        }
    }
    for dy in 0..stem_h {
        set_if_in_chunk(col, lx, base_y + dy, lz, palette.mushroom_stem);
    }
    for &(dy, radius) in layers {
        let y = cap_y + dy;
        for dx in -radius..=radius {
            for dz in -radius..=radius {
                if dx.abs() == radius && dz.abs() == radius && radius > 0 {
                    continue;
                }
                set_if_in_chunk(col, lx + dx, y, lz + dz, cap_block);
            }
        }
    }
    true
}

/// Replaces one cell when it is inside the chunk and the world bounds.
fn set_stone_family(
    col: &mut ChunkColumn,
    lx: isize,
    y: i32,
    lz: isize,
    block: u16,
    palette: &FeaturePalette,
) -> bool {
    if !(0..16).contains(&lx)
        || !(0..16).contains(&lz)
        || !(MIN_WORLD_Y..MAX_FEATURE_Y).contains(&y)
    {
        return false;
    }
    let cur = col.get_block(lx as usize, y, lz as usize);
    if !is_stone_family(palette, cur) {
        return false;
    }
    col.set_block(lx as usize, y, lz as usize, block);
    true
}

/// Stone-family blocks the statistical geode/lake/spring placers may
/// overwrite or attach to (the full vanilla tag lists also include
/// granite/diorite/andesite/tuff, which this palette does not carry).
fn is_stone_family(palette: &FeaturePalette, block: u16) -> bool {
    block != palette.air
        && (block == palette.stone
            || block == palette.deepslate
            || block == palette.dirt
            || block == palette.grass_block
            || block == palette.calcite
            || block == palette.smooth_basalt)
}

fn is_solid_block(palette: &FeaturePalette, block: u16) -> bool {
    block != palette.air && block != palette.water && block != palette.lava
}

/// Lava lakes: surface rarity 1/200 at the surface heightmap, underground
/// rarity 1/9 scanned down to a solid at most surface-5 deep (datapack
/// `lake_lava_surface` / `lake_lava_underground`; deep_dark has neither).
/// Discs replace stone-family blocks with lava over a stone barrier layer.
fn place_lakes(
    col: &mut ChunkColumn,
    surface_ys: &[i32; 256],
    biome_names: &[&str; 256],
    palette: &FeaturePalette,
    rng: &mut Xoroshiro128PlusPlus,
) {
    if palette.lava == palette.air {
        return;
    }
    // Underground lake (rarity 1/9).
    if rng.next_float() < 1.0 / 9.0 {
        let lx = rng.next_int_bounded_java31(16) as i32;
        let lz = rng.next_int_bounded_java31(16) as i32;
        if biome_names[(lx as usize) * 16 + lz as usize] != "minecraft:deep_dark" {
            let start_y = MIN_WORLD_Y + rng.next_int_bounded_java31(384) as i32;
            let mut y = start_y;
            for _ in 0..32 {
                if !(MIN_WORLD_Y..MAX_FEATURE_Y).contains(&y) {
                    break;
                }
                let block = col.get_block(lx as usize, y, lz as usize);
                if is_stone_family(palette, block) {
                    if y <= surface_ys[(lx as usize) * 16 + lz as usize] - 5 {
                        place_lava_disc(col, lx, y, lz, palette, rng);
                    }
                    break;
                }
                y -= 1;
            }
        }
    }
    // Surface lake (rarity 1/200).
    if rng.next_float() < 1.0 / 200.0 {
        let lx = rng.next_int_bounded_java31(16) as i32;
        let lz = rng.next_int_bounded_java31(16) as i32;
        let idx = (lx as usize) * 16 + lz as usize;
        let sy = surface_ys[idx];
        if biome_names[idx] != "minecraft:deep_dark" && sy > super::SEA_LEVEL {
            place_lava_disc(col, lx, sy, lz, palette, rng);
        }
    }
}

fn place_lava_disc(
    col: &mut ChunkColumn,
    cx: i32,
    y: i32,
    cz: i32,
    palette: &FeaturePalette,
    rng: &mut Xoroshiro128PlusPlus,
) {
    let rx = 2 + rng.next_int_bounded_java31(4) as i32;
    let rz = 2 + rng.next_int_bounded_java31(4) as i32;
    for dx in -rx..=rx {
        for dz in -rz..=rz {
            let t = (dx as f32 / rx as f32).powi(2) + (dz as f32 / rz as f32).powi(2);
            if t > 1.0 {
                continue;
            }
            set_stone_family(
                col,
                (cx + dx) as isize,
                y,
                (cz + dz) as isize,
                palette.lava,
                palette,
            );
            set_stone_family(
                col,
                (cx + dx) as isize,
                y - 1,
                (cz + dz) as isize,
                palette.stone,
                palette,
            );
        }
    }
}

/// Amethyst geodes (rarity 1/24, y in -58..30): ellipsoid shells of smooth
/// basalt / calcite / amethyst (budding with chance 0.083) around an air
/// hollow, a crack carved with chance 0.95, and bud/cluster placements on
/// the inner wall. Measured vanilla geodes are ~13-14 blocks per axis.
fn place_geodes(col: &mut ChunkColumn, palette: &FeaturePalette, rng: &mut Xoroshiro128PlusPlus) {
    if palette.smooth_basalt == palette.air
        || palette.amethyst_block == palette.air
        || palette.calcite == palette.air
    {
        return;
    }
    let budding = if palette.budding_amethyst == palette.air {
        palette.amethyst_block
    } else {
        palette.budding_amethyst
    };
    if rng.next_float() >= 1.0 / 24.0 {
        return;
    }
    let lx = rng.next_int_bounded_java31(16) as i32;
    let lz = rng.next_int_bounded_java31(16) as i32;
    let cy = -58 + rng.next_int_bounded_java31(89) as i32;
    let centre = col.get_block(lx as usize, cy, lz as usize);
    if !is_stone_family(palette, centre) {
        return;
    }
    let wall = 4 + rng.next_int_bounded_java31(3) as i32;
    let rx = wall + 2 + rng.next_int_bounded_java31(2) as i32;
    let ry = wall + 2 + rng.next_int_bounded_java31(2) as i32;
    let rz = wall + 2 + rng.next_int_bounded_java31(2) as i32;
    for dx in -rx..=rx {
        for dy in -ry..=ry {
            for dz in -rz..=rz {
                let t = (dx as f32 / rx as f32).powi(2)
                    + (dy as f32 / ry as f32).powi(2)
                    + (dz as f32 / rz as f32).powi(2);
                if t > 1.0 {
                    continue;
                }
                let (x, y, z) = ((lx + dx) as isize, cy + dy, (lz + dz) as isize);
                if t <= 0.36 {
                    set_stone_family(col, x, y, z, palette.air, palette);
                } else if t <= 0.52 {
                    let block = if rng.next_float() < 0.083 {
                        budding
                    } else {
                        palette.amethyst_block
                    };
                    set_stone_family(col, x, y, z, block, palette);
                } else if t <= 0.72 {
                    set_stone_family(col, x, y, z, palette.calcite, palette);
                } else {
                    set_stone_family(col, x, y, z, palette.smooth_basalt, palette);
                }
            }
        }
    }
    // Crack: carve a one-block tunnel from the centre through the shell.
    if rng.next_float() < 0.95 {
        let dir = loop {
            let d = [
                rng.next_int_bounded_java31(3) as i32 - 1,
                rng.next_int_bounded_java31(3) as i32 - 1,
                rng.next_int_bounded_java31(3) as i32 - 1,
            ];
            if d != [0, 0, 0] {
                break d;
            }
        };
        for step in 1..=(rx.max(ry).max(rz) + 2) {
            let (x, y, z) = (
                (lx + dir[0] * step) as isize,
                cy + dir[1] * step,
                (lz + dir[2] * step) as isize,
            );
            // Carve directly: shell blocks (including amethyst layers that
            // is_stone_family rejects) become air along the whole tunnel.
            if (0..16).contains(&x)
                && (0..16).contains(&z)
                && (MIN_WORLD_Y..MAX_FEATURE_Y).contains(&y)
            {
                let cur = col.get_block(x as usize, y, z as usize);
                if cur == palette.smooth_basalt
                    || cur == palette.calcite
                    || cur == palette.amethyst_block
                    || cur == budding
                {
                    col.set_block(x as usize, y, z as usize, palette.air);
                }
            }
        }
    }
    // Inner-wall bud/cluster placements.
    for dx in -rx..=rx {
        for dy in -ry..=ry {
            for dz in -rz..=rz {
                let t = (dx as f32 / rx as f32).powi(2)
                    + (dy as f32 / ry as f32).powi(2)
                    + (dz as f32 / rz as f32).powi(2);
                if !(0.36..=0.52).contains(&t) {
                    continue;
                }
                let (x, y, z) = (lx + dx, cy + dy, lz + dz);
                if !(0..16).contains(&x) || !(0..16).contains(&z) {
                    continue;
                }
                if col.get_block(x as usize, y, z as usize) != palette.amethyst_block {
                    continue;
                }
                let touches_air = [
                    (1, 0, 0),
                    (-1, 0, 0),
                    (0, 1, 0),
                    (0, -1, 0),
                    (0, 0, 1),
                    (0, 0, -1),
                ]
                .iter()
                .any(|&(ox, oy, oz)| {
                    let (nx, ny, nz) = (x + ox, y + oy, z + oz);
                    (0..16).contains(&nx)
                        && (0..16).contains(&nz)
                        && (MIN_WORLD_Y..MAX_FEATURE_Y).contains(&ny)
                        && col.get_block(nx as usize, ny, nz as usize) == palette.air
                });
                if !touches_air || rng.next_float() >= 0.05 {
                    continue;
                }
                let roll = rng.next_float();
                let block = if roll < 0.35 {
                    palette.amethyst_bud_small
                } else if roll < 0.65 {
                    palette.amethyst_bud_medium
                } else if roll < 0.9 {
                    palette.amethyst_bud_large
                } else {
                    palette.amethyst_cluster
                };
                if block != palette.air {
                    col.set_block(x as usize, y, z as usize, block);
                }
            }
        }
    }
}

/// Fluid springs: water (count 25, y -64..192) and lava (count 20, biased
/// to the bottom) attempts; a spring takes hold in cave air under a valid
/// stone-family block and spills one block sideways/downward.
fn place_springs(
    col: &mut ChunkColumn,
    biome_names: &[&str; 256],
    palette: &FeaturePalette,
    rng: &mut Xoroshiro128PlusPlus,
) {
    if palette.water != palette.air {
        for _ in 0..25 {
            let lx = rng.next_int_bounded_java31(16) as i32;
            let lz = rng.next_int_bounded_java31(16) as i32;
            if biome_names[(lx as usize) * 16 + lz as usize] == "minecraft:deep_dark" {
                continue;
            }
            let y = -64 + rng.next_int_bounded_java31(257) as i32;
            place_spring_cell(col, lx, y, lz, palette.water, palette);
        }
    }
    if palette.lava != palette.air {
        for _ in 0..20 {
            let lx = rng.next_int_bounded_java31(16) as i32;
            let lz = rng.next_int_bounded_java31(16) as i32;
            if biome_names[(lx as usize) * 16 + lz as usize] == "minecraft:deep_dark" {
                continue;
            }
            let r = rng.next_double();
            let y = (-64.0 + r * r * 376.0) as i32;
            place_spring_cell(col, lx, y.clamp(-64, 312), lz, palette.lava, palette);
        }
    }
}

fn place_spring_cell(
    col: &mut ChunkColumn,
    lx: i32,
    y: i32,
    lz: i32,
    fluid: u16,
    palette: &FeaturePalette,
) {
    if !(MIN_WORLD_Y + 1..MAX_FEATURE_Y - 1).contains(&y) {
        return;
    }
    if col.get_block(lx as usize, y, lz as usize) != palette.air {
        return;
    }
    let above = col.get_block(lx as usize, y + 1, lz as usize);
    if !is_stone_family(palette, above) {
        return;
    }
    col.set_block(lx as usize, y, lz as usize, fluid);
    for (ox, oz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
        let (nx, nz) = (lx + ox, lz + oz);
        if (0..16).contains(&nx)
            && (0..16).contains(&nz)
            && col.get_block(nx as usize, y, nz as usize) == palette.air
        {
            col.set_block(nx as usize, y, nz as usize, fluid);
        }
    }
    if col.get_block(lx as usize, y - 1, lz as usize) == palette.air {
        col.set_block(lx as usize, y - 1, lz as usize, fluid);
    }
}

/// Finds the cave void containing `y` in column `(lx, lz)`: the highest
/// solid at or below `y` (floor top) and the lowest solid at or above `y`
/// (ceiling bottom), searching at most `search` blocks each way.
fn cave_void_at(
    col: &ChunkColumn,
    lx: i32,
    lz: i32,
    y: i32,
    search: i32,
    palette: &FeaturePalette,
) -> Option<(i32, i32)> {
    if !(MIN_WORLD_Y..MAX_FEATURE_Y).contains(&y) {
        return None;
    }
    if is_solid_block(palette, col.get_block(lx as usize, y, lz as usize)) {
        return None;
    }
    let mut floor = None;
    let mut yy = y;
    while yy >= (y - search).max(MIN_WORLD_Y) {
        if is_solid_block(palette, col.get_block(lx as usize, yy, lz as usize)) {
            floor = Some(yy);
            break;
        }
        yy -= 1;
    }
    let mut ceiling = None;
    let mut yy = y;
    while yy <= (y + search).min(MAX_FEATURE_Y - 1) {
        if is_solid_block(palette, col.get_block(lx as usize, yy, lz as usize)) {
            ceiling = Some(yy);
            break;
        }
        yy += 1;
    }
    match (floor, ceiling) {
        (Some(f), Some(c)) if c - f > 1 => Some((f, c)),
        _ => None,
    }
}

/// Writes `block` at `(lx, y, lz)` only when the cell is inside the chunk
/// and currently air, so speleothem growth can never overwrite rock or
/// punch through the opposite cave wall.
fn set_if_air(
    col: &mut ChunkColumn,
    lx: i32,
    y: i32,
    lz: i32,
    block: u16,
    palette: &FeaturePalette,
) {
    if !(0..16).contains(&lx)
        || !(0..16).contains(&lz)
        || !(MIN_WORLD_Y..MAX_FEATURE_Y).contains(&y)
    {
        return;
    }
    if col.get_block(lx as usize, y, lz as usize) == palette.air {
        col.set_block(lx as usize, y, lz as usize, block);
    }
}

/// Effective pointed-dripstone state with air fallback to the opposing
/// palette entry (a missing property variant must not write air).
fn pointed_or(palette_state: u16, fallback: u16, palette: &FeaturePalette) -> u16 {
    if palette_state != palette.air {
        palette_state
    } else {
        fallback
    }
}

/// One tapered pointed-dripstone column standing on `floor` (solid y):
/// pointed base (or dripstone block with `core`) at the attachment,
/// frustum/core middle cells, tip at the free end. Cells are only written
/// into air; `len` counts cells from the attachment upward.
fn place_stalagmite(
    col: &mut ChunkColumn,
    lx: i32,
    floor_y: i32,
    lz: i32,
    len: i32,
    core: bool,
    palette: &FeaturePalette,
) {
    if len <= 0 || palette.dripstone_block == palette.air {
        return;
    }
    let base_state = pointed_or(palette.pointed_up_base, palette.dripstone_block, palette);
    let frustum = pointed_or(palette.pointed_up_frustum, palette.dripstone_block, palette);
    let tip = pointed_or(palette.pointed_up_tip, palette.dripstone_block, palette);
    let base_y = floor_y + 1;
    if len == 1 {
        set_if_air(col, lx, base_y, lz, tip, palette);
        return;
    }
    set_if_air(col, lx, base_y, lz, base_state, palette);
    for i in 1..len {
        let y = base_y + i;
        let block = if i == len - 1 {
            tip
        } else if core {
            palette.dripstone_block
        } else {
            frustum
        };
        set_if_air(col, lx, y, lz, block, palette);
    }
}

/// Mirror of [`place_stalagmite`] hanging from `ceiling` (solid y).
fn place_stalactite(
    col: &mut ChunkColumn,
    lx: i32,
    ceiling_y: i32,
    lz: i32,
    len: i32,
    core: bool,
    palette: &FeaturePalette,
) {
    if len <= 0 || palette.dripstone_block == palette.air {
        return;
    }
    let base_state = pointed_or(palette.pointed_down_base, palette.dripstone_block, palette);
    let frustum = pointed_or(
        palette.pointed_down_frustum,
        palette.dripstone_block,
        palette,
    );
    let tip = pointed_or(palette.pointed_down_tip, palette.dripstone_block, palette);
    let base_y = ceiling_y - 1;
    if len == 1 {
        set_if_air(col, lx, base_y, lz, tip, palette);
        return;
    }
    set_if_air(col, lx, base_y, lz, base_state, palette);
    for i in 1..len {
        let y = base_y - i;
        let block = if i == len - 1 {
            tip
        } else if core {
            palette.dripstone_block
        } else {
            frustum
        };
        set_if_air(col, lx, y, lz, block, palette);
    }
}

/// Large dripstone columns (dripstone_caves only, count 10..48): stalactite
/// and stalagmite growing into the cave void from ceiling/floor, lengths
/// scaled by the configured bluntness ranges.
fn place_large_dripstones(
    col: &mut ChunkColumn,
    biome_names: &[&str; 256],
    palette: &FeaturePalette,
    rng: &mut Xoroshiro128PlusPlus,
) {
    if palette.dripstone_block == palette.air {
        return;
    }
    let attempts = 10 + rng.next_int_bounded_java31(39);
    for _ in 0..attempts {
        let lx = rng.next_int_bounded_java31(16) as i32;
        let lz = rng.next_int_bounded_java31(16) as i32;
        if biome_names[(lx as usize) * 16 + lz as usize] != "minecraft:dripstone_caves" {
            continue;
        }
        let y = -64 + rng.next_int_bounded_java31(321) as i32;
        let Some((floor, ceiling)) = cave_void_at(col, lx, lz, y, 64, palette) else {
            continue;
        };
        // Skip columns already occupied by speleothems from this pass.
        let void_h = ceiling - floor - 1;
        let blunt_t = 0.3 + 0.6 * rng.next_double() as f32;
        let blunt_m = 0.4 + 0.6 * rng.next_double() as f32;
        let mut len_t = (void_h as f32 * blunt_t).round().max(1.0) as i32;
        let mut len_m = (void_h as f32 * blunt_m).round().max(1.0) as i32;
        if len_t + len_m > void_h {
            let total = blunt_t + blunt_m;
            len_t = ((void_h as f32 * blunt_t / total).round() as i32).max(1);
            len_m = (void_h - len_t).max(1);
            if len_t + len_m > void_h {
                len_m = (void_h - len_t).max(0);
            }
        }
        place_stalactite(col, lx, ceiling, lz, len_t, true, palette);
        place_stalagmite(col, lx, floor, lz, len_m, true, palette);
    }
}

/// Speleothem clusters (dripstone_caves only, count 48..96): paired
/// stalagmite/stalactite tufts over a disc, heights falling off from the
/// centre and differing by at most one block.
fn place_dripstone_clusters(
    col: &mut ChunkColumn,
    biome_names: &[&str; 256],
    palette: &FeaturePalette,
    rng: &mut Xoroshiro128PlusPlus,
) {
    if palette.dripstone_block == palette.air {
        return;
    }
    let attempts = 48 + rng.next_int_bounded_java31(49);
    for _ in 0..attempts {
        let lx = rng.next_int_bounded_java31(16) as i32;
        let lz = rng.next_int_bounded_java31(16) as i32;
        if biome_names[(lx as usize) * 16 + lz as usize] != "minecraft:dripstone_caves" {
            continue;
        }
        let cy = -64 + rng.next_int_bounded_java31(321) as i32;
        let Some((floor0, ceiling0)) = cave_void_at(col, lx, lz, cy, 12, palette) else {
            continue;
        };
        let _ = (floor0, ceiling0);
        let radius = 2 + rng.next_int_bounded_java31(7) as i32;
        let density = 0.3 + 0.4 * rng.next_double() as f32;
        let height_param = 3 + rng.next_int_bounded_java31(4) as i32;
        for dx in -radius..=radius {
            for dz in -radius..=radius {
                let dist = ((dx * dx + dz * dz) as f32).sqrt();
                if dist > radius as f32 {
                    continue;
                }
                let falloff = 1.0 - dist / radius as f32;
                if rng.next_double() as f32 >= density * (0.3 + 0.7 * falloff) {
                    continue;
                }
                let (x, z) = (lx + dx, lz + dz);
                let Some((floor, ceiling)) = cave_void_at(col, x, z, cy, 12, palette) else {
                    continue;
                };
                let base_len =
                    ((height_param as f32 * (0.4 + 0.6 * falloff)).round() as i32).max(1);
                let len_m = base_len.min(ceiling - floor - 1).max(1);
                let delta = rng.next_int_bounded_java31(3) as i32 - 1;
                let len_t = (len_m + delta).clamp(1, (ceiling - floor - 1 - len_m).max(1));
                place_stalagmite(col, x, floor, z, len_m, false, palette);
                place_stalactite(col, x, ceiling, z, len_t, false, palette);
            }
        }
    }
}

/// Pointed dripstone speleothems (dripstone_caves only, count 192..256
/// clusters of 1..5): scan up or down through air/water to a solid within
/// 12 steps and grow a short tapered column from it.
fn place_pointed_dripstone(
    col: &mut ChunkColumn,
    biome_names: &[&str; 256],
    palette: &FeaturePalette,
    rng: &mut Xoroshiro128PlusPlus,
) {
    if palette.dripstone_block == palette.air {
        return;
    }
    let attempts = 192 + rng.next_int_bounded_java31(65);
    for _ in 0..attempts {
        let sub = 1 + rng.next_int_bounded_java31(5);
        for _ in 0..sub {
            let lx = rng.next_int_bounded_java31(16) as i32;
            let lz = rng.next_int_bounded_java31(16) as i32;
            if biome_names[(lx as usize) * 16 + lz as usize] != "minecraft:dripstone_caves" {
                continue;
            }
            let y = -64 + rng.next_int_bounded_java31(321) as i32;
            let len = 1 + rng.next_int_bounded_java31(6) as i32;
            // The scan must start in cave air/water: a solid origin is not a
            // floor/ceiling to grow from, and growth is clamped to the air
            // run so columns never overwrite rock or pierce the far wall.
            let origin = col.get_block(lx as usize, y, lz as usize);
            if origin != palette.air && origin != palette.water {
                continue;
            }
            let passable = |block: u16| block == palette.air || block == palette.water;
            if rng.next_float() < 0.5 {
                // Scan down to a floor, grow a stalagmite.
                let mut yy = y;
                let mut found = None;
                while yy >= (y - 12).max(MIN_WORLD_Y) {
                    let block = col.get_block(lx as usize, yy, lz as usize);
                    if is_solid_block(palette, block) {
                        found = Some(yy);
                        break;
                    }
                    if !passable(block) {
                        break;
                    }
                    yy -= 1;
                }
                if let Some(floor) = found {
                    let mut run = 0;
                    let mut ry = floor + 1;
                    while ry < MAX_FEATURE_Y
                        && col.get_block(lx as usize, ry, lz as usize) == palette.air
                    {
                        run += 1;
                        ry += 1;
                    }
                    let eff_len = len.min(run);
                    if eff_len >= 1 {
                        place_stalagmite(col, lx, floor, lz, eff_len, false, palette);
                    }
                }
            } else {
                // Scan up to a ceiling, grow a stalactite.
                let mut yy = y;
                let mut found = None;
                while yy <= (y + 12).min(MAX_FEATURE_Y - 1) {
                    let block = col.get_block(lx as usize, yy, lz as usize);
                    if is_solid_block(palette, block) {
                        found = Some(yy);
                        break;
                    }
                    if !passable(block) {
                        break;
                    }
                    yy += 1;
                }
                if let Some(ceiling) = found {
                    let mut run = 0;
                    let mut ry = ceiling - 1;
                    while ry >= MIN_WORLD_Y
                        && col.get_block(lx as usize, ry, lz as usize) == palette.air
                    {
                        run += 1;
                        ry -= 1;
                    }
                    let eff_len = len.min(run);
                    if eff_len >= 1 {
                        place_stalactite(col, lx, ceiling, lz, eff_len, false, palette);
                    }
                }
            }
        }
    }
}

/// Monster rooms (dungeons), step 3: shallow count 10 at any height plus
/// deep count 4 below y=0. A room is a cobble/mossy-cobble box (5-7 wide,
/// 3 interior blocks high) hollowed out of solid stone-family rock with a
/// spawner at its centre, 1-2 chests and a hole punched in one wall.
fn place_monster_rooms(
    col: &mut ChunkColumn,
    biome_names: &[&str; 256],
    palette: &FeaturePalette,
    rng: &mut Xoroshiro128PlusPlus,
) {
    if palette.cobblestone == palette.air || palette.spawner == palette.air {
        return;
    }
    let mossy = if palette.mossy_cobblestone != palette.air {
        palette.mossy_cobblestone
    } else {
        palette.cobblestone
    };
    let pick_wall = |rng: &mut Xoroshiro128PlusPlus| {
        if rng.next_float() < 0.5 {
            mossy
        } else {
            palette.cobblestone
        }
    };
    for (attempts, y_min, y_span) in [(10, 0, 320), (4, -58, 58)] {
        for _ in 0..attempts {
            let lx = rng.next_int_bounded_java31(16) as i32;
            let lz = rng.next_int_bounded_java31(16) as i32;
            let bare = biome_names[(lx as usize) * 16 + lz as usize]
                .strip_prefix("minecraft:")
                .unwrap_or(biome_names[(lx as usize) * 16 + lz as usize]);
            if bare.contains("ocean") || bare == "deep_dark" || bare == "river" {
                continue;
            }
            let base_y = y_min + rng.next_int_bounded_java31(y_span) as i32;
            let w = 5 + rng.next_int_bounded_java31(3) as i32;
            let d = 5 + rng.next_int_bounded_java31(3) as i32;
            if lx + w > 16 || lz + d > 16 || base_y + 4 >= MAX_FEATURE_Y {
                continue;
            }
            let mut solid = true;
            for dx in 0..w {
                for dz in 0..d {
                    for dy in 0..5 {
                        let block =
                            col.get_block((lx + dx) as usize, base_y + dy, (lz + dz) as usize);
                        if !is_stone_family(palette, block) {
                            solid = false;
                            break;
                        }
                    }
                }
            }
            if !solid {
                continue;
            }
            // Calibrated acceptance: measured vanilla frequency is ~1 room
            // per 25-40 chunks (2 spawners in each of three baseline worlds
            // of 49-81 chunks), while our terrain under-carves cave voids,
            // so the all-solid validity check passes far more often here
            // than in vanilla. The 0.03 roll brings the placed rate back to
            // the measured black-box frequency.
            if rng.next_float() >= 0.03 {
                continue;
            }
            for dx in 0..w {
                for dz in 0..d {
                    for dy in 0..5 {
                        let (x, y, z) = (lx + dx, base_y + dy, lz + dz);
                        let wall =
                            dx == 0 || dz == 0 || dx == w - 1 || dz == d - 1 || dy == 0 || dy == 4;
                        let block = if wall { pick_wall(rng) } else { palette.air };
                        col.set_block(x as usize, y, z as usize, block);
                    }
                }
            }
            // Entrance hole in a random wall.
            let side = rng.next_int_bounded_java31(4);
            let along = rng.next_int_bounded_java31(3) as i32 + 1;
            let (hx, hz) = match side {
                0 => (lx + along, lz),
                1 => (lx + along, lz + d - 1),
                2 => (lx, lz + along),
                _ => (lx + w - 1, lz + along),
            };
            col.set_block(hx as usize, base_y + 2, hz as usize, palette.air);
            // Spawner at the centre, chests against the walls.
            col.set_block(
                (lx + w / 2) as usize,
                base_y + 1,
                (lz + d / 2) as usize,
                palette.spawner,
            );
            if palette.chest != palette.air {
                let chests = 1 + rng.next_int_bounded_java31(2);
                for _ in 0..chests {
                    let cx = lx + 1 + rng.next_int_bounded_java31((w - 2).max(1) as u32) as i32;
                    let cz = if rng.next_float() < 0.5 {
                        lz + 1
                    } else {
                        lz + d - 2
                    };
                    col.set_block(cx as usize, base_y + 1, cz as usize, palette.chest);
                }
            }
        }
    }
}

/// Decorates `col` using the real biome resource name per column for tree
/// species and ground cover.
///
/// `surface_ys`, `biomes`, and `biome_names` are all indexed by `lx * 16 + lz`.
/// `biomes` is kept for API compatibility; `biome_names` is the authoritative
/// per-column biome (the coarse wrapper fills it from `biomes`).
#[allow(clippy::too_many_arguments)]
pub fn decorate_chunk_named(
    seed: i64,
    cx: i32,
    cz: i32,
    col: &mut ChunkColumn,
    surface_ys: &[i32; 256],
    _biomes: &[VanillaBiome; 256],
    biome_names: &[&str; 256],
    palette: &FeaturePalette,
) {
    let deco_seed = set_decoration_seed(seed, cx, cz);
    let mut tree_rng = set_feature_seed(deco_seed, 0, 9);
    let mut flora_rng = set_feature_seed(deco_seed, 1, 9);

    // Vanilla steps 1/2/7/8 (lakes, geodes + large dripstone, dripstone
    // decoration, springs) on their own deco-seeded streams, before the
    // vegetal pass (step 9) below.
    let mut lake_rng = set_feature_seed(deco_seed, 0, 1);
    let mut local_rng = set_feature_seed(deco_seed, 0, 2);
    let mut under_rng = set_feature_seed(deco_seed, 0, 7);
    let mut spring_rng = set_feature_seed(deco_seed, 0, 8);
    place_lakes(col, surface_ys, biome_names, palette, &mut lake_rng);
    place_geodes(col, palette, &mut local_rng);
    place_large_dripstones(col, biome_names, palette, &mut local_rng);
    place_dripstone_clusters(col, biome_names, palette, &mut under_rng);
    place_pointed_dripstone(col, biome_names, palette, &mut under_rng);
    place_springs(col, biome_names, palette, &mut spring_rng);
    let mut room_rng = set_feature_seed(deco_seed, 0, 3);
    place_monster_rooms(col, biome_names, palette, &mut room_rng);

    // Trees: TREE_ATTEMPTS passes; each picks one random column and plants
    // one tree there with probability (biome trees)/TREE_ATTEMPTS, giving the
    // area-weighted vanilla attempt count per chunk at any density.
    for _ in 0..TREE_ATTEMPTS {
        // tree_rng is deco-seeded (set_feature_seed above): Java-31 draws.
        let lx = tree_rng.next_int_bounded_java31(16) as usize;
        let lz = tree_rng.next_int_bounded_java31(16) as usize;
        let idx = lx * 16 + lz;
        let sy = surface_ys[idx];
        if sy <= super::SEA_LEVEL || sy >= 260 {
            continue;
        }
        let name = biome_names[idx];
        let chance = (decoration_for_biome(name).trees / TREE_ATTEMPTS as f32).min(1.0);
        if tree_rng.next_float() >= chance {
            continue;
        }
        let Some(kind) = tree_kind_for_biome(name, &mut tree_rng) else {
            continue;
        };
        // Only the leaf-litter forest features carry the ground-litter
        // decorator; other biomes plant bare trees. Measurement on the
        // seed-42 dark forest shows 92% of leaf litter sits under dark oaks,
        // so dark forest carries the decorator too. The calibrated
        // border/survival filter below was tuned on oak/birch forest and
        // does not apply to dark forest (its radius-3 border rejection
        // alone would discard most dark oak attempts).
        let bare = name.strip_prefix("minecraft:").unwrap_or(name);
        let leaf_litter = matches!(
            bare,
            "forest" | "flower_forest" | "dappled_forest" | "dark_forest"
        );
        let calibrated = matches!(bare, "forest" | "flower_forest" | "dappled_forest");
        if calibrated {
            // Column-local generation cannot spill a canopy into the
            // neighbouring chunk, so border trunks whose canopy would be
            // clipped are rejected instead of planted half-size. This
            // also acts as a survival filter on the forest attempts.
            let radius = canopy_ground_radius(kind);
            let (fx, fz) = (lx as isize, lz as isize);
            if fx < radius || fx >= 16 - radius || fz < radius || fz >= 16 - radius {
                continue;
            }
            // Residual calibrated survival: ~10 attempts per chunk yield
            // ~2.2 planted trees in measured vanilla seed-5 forest
            // (55 tree components over 25 chunks) once the water-depth,
            // soil and occupancy filters above have run. This factor is
            // the measured conditional pass rate of those filters. Birch
            // gets a lower factor because its small canopy and narrow
            // border margin otherwise over-survive: measured vanilla
            // birch trees are only ~17% of forest trees (51 of 292 logs)
            // despite the selector's 0.20 birch chance.
            let survival = if kind == TreeKind::Birch { 0.36 } else { 0.69 };
            if tree_rng.next_float() >= survival {
                continue;
            }
        }
        place_tree(
            col,
            lx as isize,
            sy + 1,
            lz as isize,
            kind,
            leaf_litter,
            palette,
            &mut tree_rng,
        );
    }

    // Giant mushrooms (dark forest): measured ~4 systems per 25 chunks.
    if tree_rng.next_float() < 0.16 {
        for _ in 0..8 {
            let lx = tree_rng.next_int_bounded_java31(16) as usize;
            let lz = tree_rng.next_int_bounded_java31(16) as usize;
            let idx = lx * 16 + lz;
            let sy = surface_ys[idx];
            if sy <= super::SEA_LEVEL || sy >= 260 {
                continue;
            }
            let bare = biome_names[idx]
                .strip_prefix("minecraft:")
                .unwrap_or(biome_names[idx]);
            if bare == "dark_forest"
                && place_giant_mushroom(
                    col,
                    lx as isize,
                    sy + 1,
                    lz as isize,
                    palette,
                    &mut tree_rng,
                )
            {
                break;
            }
        }
    }

    // Ground cover, per column, only on the correct surface block.
    for lx in 0..16 {
        for lz in 0..16 {
            let idx = lx * 16 + lz;
            let sy = surface_ys[idx];
            if sy <= super::SEA_LEVEL || sy >= 300 {
                continue;
            }
            let cover = decoration_for_biome(biome_names[idx]);
            let surface = col.get_block(lx, sy, lz);
            let soil = surface == palette.grass_block || surface == palette.dirt;
            let sandy = surface == palette.sand || surface == palette.red_sand;
            if !soil && !sandy {
                continue;
            }
            let air_at = |col: &ChunkColumn, dy: i32| col.get_block(lx, sy + dy, lz) == palette.air;
            if soil {
                // Patch blocks first: short grass would otherwise occupy
                // the cell above the surface at near-100% rates in dense
                // biomes (bamboo jungle grass expectation is 255/chunk)
                // and starve bamboo/pumpkin/melon placement entirely.
                if palette.is_resolved(palette.bamboo)
                    && roll(&mut flora_rng, cover.bamboo)
                    && air_at(col, 1)
                {
                    let height = 3 + flora_rng.next_int_bounded_java31(5) as i32;
                    for dy in 1..=height {
                        if !air_at(col, dy) {
                            break;
                        }
                        set_if_in_chunk(col, lx as isize, sy + dy, lz as isize, palette.bamboo);
                    }
                }
                if palette.is_resolved(palette.pumpkin)
                    && roll(&mut flora_rng, cover.pumpkin)
                    && air_at(col, 1)
                {
                    set_if_in_chunk(col, lx as isize, sy + 1, lz as isize, palette.pumpkin);
                }
                if palette.is_resolved(palette.melon)
                    && roll(&mut flora_rng, cover.melon)
                    && air_at(col, 1)
                {
                    set_if_in_chunk(col, lx as isize, sy + 1, lz as isize, palette.melon);
                }
                if roll(&mut flora_rng, cover.short_grass) && air_at(col, 1) {
                    let block = if flora_rng.next_float() < cover.fern_fraction {
                        palette.fern
                    } else {
                        palette.short_grass
                    };
                    set_if_in_chunk(col, lx as isize, sy + 1, lz as isize, block);
                }
                if roll(&mut flora_rng, cover.tall_grass) && air_at(col, 1) && air_at(col, 2) {
                    set_if_in_chunk(
                        col,
                        lx as isize,
                        sy + 1,
                        lz as isize,
                        palette.tall_grass_lower,
                    );
                    set_if_in_chunk(
                        col,
                        lx as isize,
                        sy + 2,
                        lz as isize,
                        palette.tall_grass_upper,
                    );
                }
                if roll(&mut flora_rng, cover.flowers) && air_at(col, 1) {
                    let flower = flower_state_for_biome(biome_names[idx], palette, &mut flora_rng);
                    set_if_in_chunk(col, lx as isize, sy + 1, lz as isize, flower);
                }
                if roll(&mut flora_rng, cover.mushrooms) && air_at(col, 1) {
                    let mushroom = if flora_rng.next_int_bounded_java31(2) == 0 {
                        palette.brown_mushroom
                    } else {
                        palette.red_mushroom
                    };
                    set_if_in_chunk(col, lx as isize, sy + 1, lz as isize, mushroom);
                }
            }
            if sandy {
                if roll(&mut flora_rng, cover.dead_bush) && air_at(col, 1) {
                    set_if_in_chunk(col, lx as isize, sy + 1, lz as isize, palette.dead_bush);
                }
                if roll(&mut flora_rng, cover.cactus) && air_at(col, 1) && air_at(col, 2) {
                    let height = 1 + flora_rng.next_int_bounded_java31(2) as i32;
                    for dy in 1..=height {
                        set_if_in_chunk(col, lx as isize, sy + dy, lz as isize, palette.cactus);
                    }
                }
            }
            if roll(&mut flora_rng, cover.sugar_cane)
                && water_adjacent(col, lx, sy, lz, palette.water)
            {
                let height = 1 + flora_rng.next_int_bounded_java31(3) as i32;
                for dy in 1..=height {
                    if !air_at(col, dy) {
                        break;
                    }
                    set_if_in_chunk(col, lx as isize, sy + dy, lz as isize, palette.sugar_cane);
                }
            }
        }
    }

    // Underwater floor decoration (kelp/seagrass/pickles/coral), lily pads
    // on still water, glow lichen on cave floors, vines on tree logs and
    // packed-ice spikes. Each pass uses its own deco-seeded stream so the
    // tree/flora streams above keep their existing draw order, and each is
    // bounded (one roll per column at most, fixed attempt caps).
    place_underwater_decoration(
        col,
        surface_ys,
        biome_names,
        palette,
        &mut set_feature_seed(deco_seed, 2, 9),
    );
    place_vines_on_logs(
        col,
        surface_ys,
        biome_names,
        palette,
        &mut set_feature_seed(deco_seed, 3, 9),
    );
    place_ice_spikes(
        col,
        surface_ys,
        biome_names,
        palette,
        &mut set_feature_seed(deco_seed, 4, 9),
    );

    // Top layer: snow cover in freezing biomes (vanilla `freeze_top_layer`).
    for lx in 0..16 {
        for lz in 0..16 {
            let idx = lx * 16 + lz;
            let cover = decoration_for_biome(biome_names[idx]);
            if !cover.snow {
                continue;
            }
            let sy = surface_ys[idx];
            if sy <= super::SEA_LEVEL - 8 || sy >= 300 {
                continue;
            }
            let surface = col.get_block(lx, sy, lz);
            if surface == palette.air || surface == palette.water {
                continue;
            }
            // The snow layer sits on the first free block above the surface,
            // which can be above a plant just like vanilla's heightmap.
            let mut y = sy + 1;
            while y <= sy + 4 && col.get_block(lx, y, lz) != palette.air {
                y += 1;
            }
            if y <= sy + 4 {
                set_if_in_chunk(col, lx as isize, y, lz as isize, palette.snow_layer);
            }
        }
    }
}

/// Per-biome flower species pick.
///
/// Uses the provider-resolved species states when the biome has a known
/// flower palette and at least one is resolved; otherwise falls back to the
/// historical poppy/dandelion split (1/3 dandelion), which is also what
/// happens on the `from_worldgen` path until
/// [`FeaturePalette::resolve_provider_blocks`] is wired.
fn flower_state_for_biome(
    name: &str,
    palette: &FeaturePalette,
    rng: &mut Xoroshiro128PlusPlus,
) -> u16 {
    let bare = name.strip_prefix("minecraft:").unwrap_or(name);
    let species: &[u16] = match bare {
        "meadow" => &[palette.oxeye_daisy, palette.cornflower, palette.azure_bluet],
        "flower_forest" => &[
            palette.pink_tulip,
            palette.azure_bluet,
            palette.allium,
            palette.oxeye_daisy,
        ],
        "swamp" => &[palette.blue_orchid],
        "forest" | "dappled_forest" => &[palette.azure_bluet, palette.oxeye_daisy],
        "taiga" | "snowy_taiga" | "old_growth_pine_taiga" | "old_growth_spruce_taiga" => {
            &[palette.oxeye_daisy, palette.azure_bluet]
        }
        "cherry_grove" => &[palette.pink_tulip],
        _ => &[],
    };
    let resolved: Vec<u16> = species
        .iter()
        .copied()
        .filter(|state| palette.is_resolved(*state))
        .collect();
    if !resolved.is_empty() {
        return resolved[rng.next_int_bounded_java31(resolved.len() as u32) as usize];
    }
    if rng.next_int_bounded_java31(3) == 0 {
        palette.dandelion
    } else {
        palette.flower
    }
}

/// Underwater floor decoration, lily pads and cave-floor glow lichen.
///
/// One bounded roll per column per feature (expected/chunk via [`roll`]):
/// seagrass and kelp stalks (height capped at 4, only through water cells)
/// on ocean/river floors, sea pickles on sand/gravel, coral blocks/fans in
/// the warm-ocean profiles only, lily pads on still water surfaces, and
/// glow lichen on stone cave floors in lush/dripstone caves. Every block
/// requires water (or, for lichen, an air cell over stone) at its target,
/// so placement stays valid regardless of the surface rule above.
fn place_underwater_decoration(
    col: &mut ChunkColumn,
    surface_ys: &[i32; 256],
    biome_names: &[&str; 256],
    palette: &FeaturePalette,
    rng: &mut Xoroshiro128PlusPlus,
) {
    const MAX_KELP_HEIGHT: i32 = 4;
    for lx in 0..16usize {
        for lz in 0..16usize {
            let idx = lx * 16 + lz;
            let sy = surface_ys[idx];
            if !(MIN_WORLD_Y..300).contains(&sy) {
                continue;
            }
            let cover = decoration_for_biome(biome_names[idx]);
            let floor = col.get_block(lx, sy, lz);
            let underwater_floor = matches!(
                floor,
                x if x == palette.sand
                    || x == palette.red_sand
                    || x == palette.gravel
                    || x == palette.dirt
                    || x == palette.stone
                    || x == palette.deepslate
                    || x == palette.grass_block
            );
            let above = col.get_block(lx, sy + 1, lz);
            if underwater_floor && above == palette.water {
                if palette.is_resolved(palette.seagrass) && roll(rng, cover.seagrass) {
                    set_if_in_chunk(col, lx as isize, sy + 1, lz as isize, palette.seagrass);
                } else if palette.is_resolved(palette.sea_pickle)
                    && (floor == palette.sand || floor == palette.gravel)
                    && roll(rng, cover.sea_pickle)
                {
                    set_if_in_chunk(col, lx as isize, sy + 1, lz as isize, palette.sea_pickle);
                } else if cover.coral > 0.0 && roll(rng, cover.coral) {
                    // Warm/lukewarm only: the profiles gate this (coral == 0
                    // everywhere else, and `roll` draws nothing at 0).
                    let block = if palette.is_resolved(palette.coral_fan)
                        && rng.next_int_bounded_java31(2) == 0
                    {
                        palette.coral_fan
                    } else if palette.is_resolved(palette.coral_block) {
                        palette.coral_block
                    } else if palette.is_resolved(palette.coral_fan) {
                        palette.coral_fan
                    } else {
                        palette.air
                    };
                    if palette.is_resolved(block) {
                        set_if_in_chunk(col, lx as isize, sy + 1, lz as isize, block);
                    }
                }
                // Kelp grows through the water column above the floor,
                // replacing water cells only; capped so a deep column
                // costs at most MAX_KELP_HEIGHT writes.
                if roll(rng, cover.kelp) {
                    let height = 1 + rng.next_int_bounded_java31(MAX_KELP_HEIGHT as u32) as i32;
                    for dy in 1..=height {
                        if col.get_block(lx, sy + dy, lz) != palette.water {
                            break;
                        }
                        set_if_in_chunk(col, lx as isize, sy + dy, lz as isize, palette.kelp);
                    }
                }
            }
            // Lily pads float on the still water surface (sea level).
            if palette.is_resolved(palette.lily_pad)
                && roll(rng, cover.lily_pad)
                && sy < super::SEA_LEVEL
                && col.get_block(lx, super::SEA_LEVEL, lz) == palette.water
                && col.get_block(lx, super::SEA_LEVEL + 1, lz) == palette.air
            {
                set_if_in_chunk(
                    col,
                    lx as isize,
                    super::SEA_LEVEL + 1,
                    lz as isize,
                    palette.lily_pad,
                );
            }
            // Glow lichen on cave floors: stone surface with air above.
            if palette.is_resolved(palette.glow_lichen)
                && roll(rng, cover.glow_lichen)
                && (floor == palette.stone || floor == palette.deepslate)
                && above == palette.air
            {
                set_if_in_chunk(col, lx as isize, sy + 1, lz as isize, palette.glow_lichen);
            }
        }
    }
}

/// Vines climbing tree logs in jungle/dark-forest biomes.
///
/// Per column at most one roll and a scan of the six cells above the
/// surface for a log with a free horizontal neighbour in-chunk.
fn place_vines_on_logs(
    col: &mut ChunkColumn,
    surface_ys: &[i32; 256],
    biome_names: &[&str; 256],
    palette: &FeaturePalette,
    rng: &mut Xoroshiro128PlusPlus,
) {
    if !palette.is_resolved(palette.vine) {
        return;
    }
    let logs = [
        palette.oak_log,
        palette.birch_log,
        palette.spruce_log,
        palette.jungle_log,
        palette.acacia_log,
        palette.dark_oak_log,
        palette.cherry_log,
        palette.mangrove_log,
        palette.pale_oak_log,
    ];
    for lx in 0..16usize {
        for lz in 0..16usize {
            let idx = lx * 16 + lz;
            let cover = decoration_for_biome(biome_names[idx]);
            if !roll(rng, cover.vines) {
                continue;
            }
            let sy = surface_ys[idx];
            for dy in 1..=6_i32 {
                let y = sy + dy;
                if y >= MAX_FEATURE_Y {
                    break;
                }
                if !logs.contains(&col.get_block(lx, y, lz)) {
                    continue;
                }
                // First free horizontal neighbour (fixed order) takes the
                // vine; keep scanning higher logs when every neighbour of
                // this one is occupied (e.g. short grass at the trunk base).
                let mut placed = false;
                for (dx, dz) in [(1isize, 0isize), (-1, 0), (0, 1), (0, -1)] {
                    let (nx, nz) = (lx as isize + dx, lz as isize + dz);
                    if (0..16).contains(&nx)
                        && (0..16).contains(&nz)
                        && col.get_block(nx as usize, y, nz as usize) == palette.air
                    {
                        set_if_in_chunk(col, nx, y, nz, palette.vine);
                        placed = true;
                        break;
                    }
                }
                if placed {
                    break;
                }
            }
        }
    }
}

/// Packed-ice spikes (ice_spikes biome) and iceberg cones (frozen oceans).
///
/// Bounded: at most [`ICE_SPIKE_ATTEMPTS`] column picks per chunk, each
/// accepted with probability `profile.ice_spikes / attempts`, building a
/// single-column cone (optional 3x3 base) of packed ice up to 9 blocks.
fn place_ice_spikes(
    col: &mut ChunkColumn,
    surface_ys: &[i32; 256],
    biome_names: &[&str; 256],
    palette: &FeaturePalette,
    rng: &mut Xoroshiro128PlusPlus,
) {
    const ICE_SPIKE_ATTEMPTS: u32 = 4;
    if !palette.is_resolved(palette.packed_ice) {
        return;
    }
    for _ in 0..ICE_SPIKE_ATTEMPTS {
        let lx = rng.next_int_bounded_java31(16) as usize;
        let lz = rng.next_int_bounded_java31(16) as usize;
        let idx = lx * 16 + lz;
        let cover = decoration_for_biome(biome_names[idx]);
        if rng.next_float() >= (cover.ice_spikes / ICE_SPIKE_ATTEMPTS as f32).min(1.0) {
            continue;
        }
        let sy = surface_ys[idx];
        if !(MIN_WORLD_Y..300).contains(&sy) {
            continue;
        }
        let floor = col.get_block(lx, sy, lz);
        if floor == palette.air || floor == palette.water {
            continue;
        }
        let height = 3 + rng.next_int_bounded_java31(7) as i32;
        let wide_base = rng.next_int_bounded_java31(2) == 0;
        for level in 0..height {
            let y = sy + 1 + level;
            set_if_in_chunk(col, lx as isize, y, lz as isize, palette.packed_ice);
            if wide_base && level == 0 {
                for (dx, dz) in [(1isize, 0isize), (-1, 0), (0, 1), (0, -1)] {
                    set_if_in_chunk(
                        col,
                        lx as isize + dx,
                        y,
                        lz as isize + dz,
                        palette.packed_ice,
                    );
                }
            }
        }
    }
}

/// Rolls a per-column chance for `expected` blocks per chunk (256 columns).
fn roll(rng: &mut Xoroshiro128PlusPlus, expected: f32) -> bool {
    if expected <= 0.0 {
        return false;
    }
    rng.next_float() < (expected / 256.0).min(1.0)
}

/// Whether a water block touches `(lx, lz)` at the surface height or one below.
fn water_adjacent(col: &ChunkColumn, lx: usize, sy: i32, lz: usize, water: u16) -> bool {
    [(1isize, 0isize), (-1, 0), (0, 1), (0, -1)]
        .iter()
        .any(|&(dx, dz)| {
            let x = lx as isize + dx;
            let z = lz as isize + dz;
            (0..16).contains(&x)
                && (0..16).contains(&z)
                && [sy, sy - 1]
                    .iter()
                    .any(|&y| col.get_block(x as usize, y, z as usize) == water)
        })
}

/// Decorates `col` using the coarse [`VanillaBiome`] categories.
///
/// Thin wrapper over [`decorate_chunk_named`] that derives the per-column biome
/// resource names from the coarse biome array.
pub fn decorate_chunk(
    seed: i64,
    cx: i32,
    cz: i32,
    col: &mut ChunkColumn,
    surface_ys: &[i32; 256],
    biomes: &[VanillaBiome; 256],
    palette: &FeaturePalette,
) {
    let biome_names: [&str; 256] = std::array::from_fn(|idx| biomes[idx].biome_name());
    decorate_chunk_named(seed, cx, cz, col, surface_ys, biomes, &biome_names, palette);
}

/// A block-state predicate used by an ore target (`target` of `minecraft:ore`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockPredicate {
    /// Matches states belonging to a block tag (`minecraft:tag_match`).
    TagMatch {
        /// Tag resource name.
        tag: String,
        /// Sorted block state IDs resolved from the tag.
        states: Vec<u16>,
    },
    /// Matches an inclusive Y range (`minecraft:height_match`).
    HeightMatch {
        /// Inclusive minimum Y.
        min_inclusive: i32,
        /// Inclusive maximum Y.
        max_inclusive: i32,
    },
    /// Matches every state of a named block (`minecraft:block_match`).
    BlockMatch {
        /// Block resource name.
        block: String,
        /// Sorted block state IDs resolved from the block.
        states: Vec<u16>,
    },
    /// Matches when every child matches (`minecraft:all_of`).
    AllOf(Vec<Self>),
    /// Matches when any child matches (`minecraft:any_of`).
    AnyOf(Vec<Self>),
    /// Inverts the child (`minecraft:not`).
    Not(Box<Self>),
}

impl BlockPredicate {
    /// Evaluates the predicate against block state `state` at height `y`.
    #[must_use]
    pub fn matches(&self, state: u16, y: i32) -> bool {
        match self {
            Self::TagMatch { states, .. } | Self::BlockMatch { states, .. } => {
                states.binary_search(&state).is_ok()
            }
            Self::HeightMatch {
                min_inclusive,
                max_inclusive,
            } => (*min_inclusive..=*max_inclusive).contains(&y),
            Self::AllOf(children) => children.iter().all(|child| child.matches(state, y)),
            Self::AnyOf(children) => children.iter().any(|child| child.matches(state, y)),
            Self::Not(child) => !child.matches(state, y),
        }
    }
}

/// One `targets` entry of a `minecraft:ore` configured feature.
#[derive(Debug, Clone, PartialEq)]
pub struct OreTarget {
    /// Replacement block state ID.
    pub state: u16,
    /// Predicate tested against the block being replaced.
    pub predicate: BlockPredicate,
}

/// A resolved `minecraft:ore` or `minecraft:scattered_ore` configured feature.
#[derive(Debug, Clone, PartialEq)]
pub struct OreFeature {
    /// Number of blocks of the ore blob (`size`).
    pub size: i32,
    /// Chance to discard a block exposed to air (`discard_chance_on_air_exposure`).
    pub discard_chance_on_air_exposure: f32,
    /// Ordered replacement rules (`targets`).
    pub targets: Vec<OreTarget>,
    /// `true` for `minecraft:scattered_ore` (thin spread) instead of a
    /// filled `minecraft:ore` blob.
    pub scattered: bool,
}

impl OreFeature {
    /// First target state whose predicate matches `state` at `y`.
    fn target_state(&self, state: u16, y: i32) -> Option<u16> {
        self.targets
            .iter()
            .find(|target| target.predicate.matches(state, y))
            .map(|target| target.state)
    }
}

/// A constant or uniform integer provider (`count` and similar modifiers).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntProvider {
    /// Always yields the same value.
    Constant(i32),
    /// Uniform inclusive range.
    Uniform {
        /// Inclusive minimum.
        min_inclusive: i32,
        /// Inclusive maximum.
        max_inclusive: i32,
    },
}

impl IntProvider {
    /// Samples a value from `rng` using the Lemire bounded draw.
    #[must_use]
    pub fn sample(&self, rng: &mut Xoroshiro128PlusPlus) -> i32 {
        self.sample_inner(rng, false)
    }

    /// Samples a value from a deco-seeded feature-placement stream.
    ///
    /// Identical to [`Self::sample`] except bounded draws use
    /// [`Xoroshiro128PlusPlus::next_int_bounded_java31`], the variant proven
    /// for streams seeded via `set_feature_seed`. The ore placement chain in
    /// `run_placement` is the only production caller.
    #[must_use]
    pub fn sample_java31(&self, rng: &mut Xoroshiro128PlusPlus) -> i32 {
        self.sample_inner(rng, true)
    }

    fn sample_inner(&self, rng: &mut Xoroshiro128PlusPlus, java31: bool) -> i32 {
        match *self {
            Self::Constant(value) => value,
            Self::Uniform {
                min_inclusive,
                max_inclusive,
            } => {
                if max_inclusive <= min_inclusive {
                    min_inclusive
                } else {
                    let span = (max_inclusive - min_inclusive) as u32;
                    let bound = span.saturating_add(1);
                    let draw = if java31 {
                        rng.next_int_bounded_java31(bound)
                    } else {
                        rng.next_int_bounded(bound)
                    };
                    min_inclusive + draw as i32
                }
            }
        }
    }
}

/// A Y anchor resolved against the world height (`absolute`, `above_bottom`, `below_top`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerticalAnchor {
    /// Absolute world Y.
    Absolute(i32),
    /// Offset from the world bottom (`MIN_WORLD_Y`).
    AboveBottom(i32),
    /// Offset below the top block of the world (`0` is the topmost block).
    BelowTop(i32),
}

impl VerticalAnchor {
    /// Resolves the anchor to an absolute Y in the 384-block Overworld column.
    #[must_use]
    pub fn resolve(self) -> i32 {
        match self {
            Self::Absolute(y) => y,
            Self::AboveBottom(offset) => MIN_WORLD_Y + offset,
            Self::BelowTop(offset) => MAX_FEATURE_Y - 1 - offset,
        }
    }
}

/// Height distribution of a `height_range` placement modifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeightProvider {
    /// Uniform between two anchors.
    Uniform {
        /// Inclusive minimum anchor.
        min_inclusive: VerticalAnchor,
        /// Inclusive maximum anchor.
        max_inclusive: VerticalAnchor,
    },
    /// Trapezoid between two anchors.
    ///
    /// The distribution is approximated by the mean of two uniform draws
    /// (triangular); exact vanilla trapezoid parity is a later refinement.
    Trapezoid {
        /// Inclusive minimum anchor.
        min_inclusive: VerticalAnchor,
        /// Inclusive maximum anchor.
        max_inclusive: VerticalAnchor,
        /// Parsed `plateau` width (not modelled by the approximation).
        plateau: Option<i32>,
    },
    /// A single anchor (`minecraft:constant`).
    Constant(VerticalAnchor),
}

impl HeightProvider {
    /// Samples a Y from `rng` using the Lemire bounded draw.
    #[must_use]
    pub fn sample(&self, rng: &mut Xoroshiro128PlusPlus) -> i32 {
        self.sample_inner(rng, false)
    }

    /// Samples a Y from a deco-seeded feature-placement stream.
    ///
    /// Identical to [`Self::sample`] except bounded draws (uniform and the
    /// two trapezoid draws) use
    /// [`Xoroshiro128PlusPlus::next_int_bounded_java31`], the variant proven
    /// for streams seeded via `set_feature_seed`. The ore placement chain in
    /// `run_placement` is the only production caller.
    #[must_use]
    pub fn sample_java31(&self, rng: &mut Xoroshiro128PlusPlus) -> i32 {
        self.sample_inner(rng, true)
    }

    fn sample_inner(&self, rng: &mut Xoroshiro128PlusPlus, java31: bool) -> i32 {
        let (min, max) = match *self {
            Self::Constant(anchor) => return anchor.resolve(),
            Self::Uniform {
                min_inclusive,
                max_inclusive,
            }
            | Self::Trapezoid {
                min_inclusive,
                max_inclusive,
                ..
            } => (min_inclusive.resolve(), max_inclusive.resolve()),
        };
        if max <= min {
            return min;
        }
        let span = (max - min) as u32;
        let bound = span.saturating_add(1);
        let draw = |rng: &mut Xoroshiro128PlusPlus| {
            (if java31 {
                rng.next_int_bounded_java31(bound)
            } else {
                rng.next_int_bounded(bound)
            }) as i32
        };
        match self {
            Self::Trapezoid { .. } => {
                let a = draw(rng);
                let b = draw(rng);
                min + (a + b) / 2
            }
            _ => min + draw(rng),
        }
    }
}

/// Heightmap sampled by a `minecraft:heightmap` placement modifier.
///
/// The names match the vanilla JSON values (`WORLD_SURFACE_WG`, ...). The `_WG`
/// variants are the world-generation snapshots; the others are the
/// post-generation heightmaps, which this pipeline samples from the current
/// chunk column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeightmapKind {
    /// `WORLD_SURFACE_WG`: first air above the highest non-air block.
    WorldSurfaceWg,
    /// `OCEAN_FLOOR_WG`: first air above the highest non-air, non-fluid block.
    OceanFloorWg,
    /// `MOTION_BLOCKING`: not modelled; needs the `blocks_motion_in_heightmap` tag.
    MotionBlocking,
    /// `MOTION_BLOCKING_NO_LEAVES`: not modelled; needs the motion-blocking tag minus leaves.
    MotionBlockingNoLeaves,
    /// `WORLD_SURFACE`: same predicate as [`Self::WorldSurfaceWg`].
    WorldSurface,
    /// `OCEAN_FLOOR`: same predicate as [`Self::OceanFloorWg`].
    OceanFloor,
}

impl HeightmapKind {
    /// Parses a vanilla `heightmap` value.
    ///
    /// Returns `None` for names that are not vanilla heightmaps; the enclosing
    /// feature is then skipped like any unknown placement modifier.
    fn parse(name: &str) -> Option<Self> {
        match name {
            "WORLD_SURFACE_WG" => Some(Self::WorldSurfaceWg),
            "OCEAN_FLOOR_WG" => Some(Self::OceanFloorWg),
            "MOTION_BLOCKING" => Some(Self::MotionBlocking),
            "MOTION_BLOCKING_NO_LEAVES" => Some(Self::MotionBlockingNoLeaves),
            "WORLD_SURFACE" => Some(Self::WorldSurface),
            "OCEAN_FLOOR" => Some(Self::OceanFloor),
            _ => None,
        }
    }

    /// Whether the heightmap can be computed from a [`ChunkColumn`].
    ///
    /// The motion-blocking variants need block tags (which blocks motion, which
    /// blocks count as leaves) that this pipeline does not resolve, so they are
    /// documented skips: the feature is not placed.
    fn is_supported(self) -> bool {
        matches!(
            self,
            Self::WorldSurfaceWg | Self::OceanFloorWg | Self::WorldSurface | Self::OceanFloor
        )
    }

    /// Whether block `state` belongs to this heightmap's surface.
    ///
    /// `fluids` lists the block states treated as fluids by the ocean-floor
    /// variants.
    fn matches(self, state: u16, fluids: &[u16]) -> bool {
        // Block state 0 is `minecraft:air` in the resolved registry.
        let solid = state != 0;
        match self {
            Self::WorldSurfaceWg | Self::WorldSurface => solid,
            Self::OceanFloorWg | Self::OceanFloor => solid && !fluids.contains(&state),
            Self::MotionBlocking | Self::MotionBlockingNoLeaves => false,
        }
    }
}

/// One resolved placement modifier of a placed ore feature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlacementModifier {
    /// Emits `count` copies of each position.
    Count(IntProvider),
    /// Offsets each position by a random `0..16` X/Z inside the chunk.
    InSquare,
    /// Sets the Y of each position from a height distribution.
    HeightRange(HeightProvider),
    /// Biome filter marker; ore placement already runs per biome, so it is a no-op.
    Biome,
    /// Keeps each position with probability `1 / chance`.
    RarityFilter(u32),
    /// Keeps positions whose block satisfies the predicate.
    BlockPredicateFilter(BlockPredicate),
    /// Sets the Y of each position to the first available block above the
    /// heightmap surface at its `(x, z)`.
    Heightmap {
        /// Heightmap to sample.
        kind: HeightmapKind,
        /// Block states treated as fluids by the ocean-floor variants.
        fluids: Vec<u16>,
    },
}

/// A placed ore feature resolved to block state IDs.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedOreFeature {
    /// Configured ore feature.
    pub feature: OreFeature,
    /// Ordered placement modifiers.
    pub placement: Vec<PlacementModifier>,
}

/// Data-driven placed ore features resolved per biome.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VanillaFeatureSet {
    /// Ordered resolved ore features keyed by `minecraft:<biome>` name.
    pub by_biome: BTreeMap<String, Vec<ResolvedOreFeature>>,
    /// Placed-feature references left to the heuristic path, keyed by
    /// `minecraft:<biome>`. Quarantined explicitly (W6): a reference is
    /// either resolved as an ore or listed here, never silently skipped.
    pub quarantined_by_biome: BTreeMap<String, Vec<String>>,
    /// Total biome feature references examined by [`Self::resolve`].
    pub total_references: usize,
}

impl VanillaFeatureSet {
    /// Resolves the biome feature lists of `pack` against `provider`.
    ///
    /// Only `minecraft:ore` and `minecraft:scattered_ore` configured features
    /// are resolved for now; every other placed feature is recorded in
    /// [`Self::quarantined_by_biome`] so the heuristic path's coverage is
    /// explicit. Block tags come from
    /// the provider when it exposes any, otherwise from the datapack's
    /// `tags/block` JSON. When no tags or no biome feature lists exist the
    /// resolved set stays empty and the heuristic ore decoration stays active.
    #[must_use]
    pub fn resolve(pack: &VanillaDatapack, provider: &dyn RegistryProvider) -> Self {
        let provider_tags: BTreeMap<String, Vec<String>> = provider
            .block_tags()
            .map(|tags| {
                tags.into_iter()
                    .map(|tag| (tag.name, tag.members))
                    .collect()
            })
            .unwrap_or_default();
        let raw_tags = if provider_tags.is_empty() {
            pack.block_tags.clone()
        } else {
            provider_tags
        };
        let tags = if raw_tags.is_empty() {
            BTreeMap::new()
        } else {
            resolve_block_tags(&raw_tags, provider)
        };
        let mut by_biome = BTreeMap::new();
        let mut quarantined_by_biome = BTreeMap::new();
        let mut total_references = 0usize;
        for (name, biome) in &pack.biomes {
            let mut resolved = Vec::new();
            let mut quarantined = Vec::new();
            for step in &biome.features {
                for reference in step {
                    total_references += 1;
                    let Some(placed) = lookup_placed_feature(pack, reference) else {
                        quarantined.push(format!("{reference} (missing placed feature)"));
                        continue;
                    };
                    if let Some(feature) = resolve_placed_feature(pack, placed, &tags, provider) {
                        resolved.push(feature);
                    } else {
                        quarantined.push(reference.clone());
                    }
                }
            }
            if !resolved.is_empty() {
                by_biome.insert(resource_name(name), resolved);
            }
            if !quarantined.is_empty() {
                quarantined_by_biome.insert(resource_name(name), quarantined);
            }
        }
        Self {
            by_biome,
            quarantined_by_biome,
            total_references,
        }
    }

    /// Whether no biome has a resolved ore feature.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_biome.is_empty()
    }

    /// Whether `biome` (a `minecraft:<name>` resource name) has at least one
    /// resolved ore feature.
    ///
    /// The generator keeps the heuristic ore pass for columns whose biome is
    /// not covered, so a partially resolved feature set never suppresses ores
    /// everywhere.
    #[must_use]
    pub fn covers_biome(&self, biome: &str) -> bool {
        self.by_biome.contains_key(biome)
    }

    /// Number of biomes with at least one resolved ore feature.
    #[must_use]
    pub fn len(&self) -> usize {
        self.by_biome.len()
    }

    /// Number of biome placed-feature references quarantined on the
    /// heuristic path.
    #[must_use]
    pub fn quarantined_len(&self) -> usize {
        self.quarantined_by_biome.values().map(Vec::len).sum()
    }

    /// Sorted, deduplicated placed-feature references that are quarantined.
    #[must_use]
    pub fn quarantined_feature_ids(&self) -> std::collections::BTreeSet<String> {
        self.quarantined_by_biome
            .values()
            .flatten()
            .cloned()
            .collect()
    }

    /// Whether every examined biome reference is either a resolved ore or
    /// explicitly quarantined (the W6 "no silent skip" invariant).
    #[must_use]
    pub fn accounts_for_every_reference(&self) -> bool {
        let resolved: usize = self.by_biome.values().map(Vec::len).sum();
        resolved + self.quarantined_len() == self.total_references
    }
}

/// Returns `name` with a `minecraft:` namespace added when it has none.
fn resource_name(name: &str) -> String {
    if name.contains(':') {
        name.to_owned()
    } else {
        format!("minecraft:{name}")
    }
}

/// Strips a `minecraft:` namespace prefix, if present.
fn bare_name(name: &str) -> &str {
    name.strip_prefix("minecraft:").unwrap_or(name)
}

/// Looks up a placed feature by `minecraft:<path>` reference.
fn lookup_placed_feature<'a>(
    pack: &'a VanillaDatapack,
    reference: &str,
) -> Option<&'a PlacedFeatureDef> {
    let bare = bare_name(reference);
    pack.placed_features
        .get(bare)
        .or_else(|| pack.placed_features.get(reference))
}

/// Maximum nesting depth followed through `#tag` references.
const MAX_TAG_DEPTH: usize = 64;

/// Recursively resolves one block tag (`name -> members`, `#` references allowed)
/// to sorted, deduplicated block state IDs.
///
/// Results are memoized in `cache`. A tag already on the current resolution
/// stack, or a chain deeper than [`MAX_TAG_DEPTH`], resolves to nothing so
/// cyclic or malformed tag data cannot loop.
fn resolve_tag_states(
    name: &str,
    raw: &BTreeMap<String, Vec<String>>,
    provider: &dyn RegistryProvider,
    cache: &mut BTreeMap<String, Vec<u16>>,
    visiting: &mut Vec<String>,
) -> Vec<u16> {
    if let Some(states) = cache.get(name) {
        return states.clone();
    }
    if visiting.len() >= MAX_TAG_DEPTH || visiting.iter().any(|entry| entry == name) {
        return Vec::new();
    }
    let Some(members) = raw.get(name) else {
        return Vec::new();
    };
    visiting.push(name.to_owned());
    let mut states = Vec::new();
    for member in members {
        if let Some(reference) = member.strip_prefix('#') {
            states.extend(resolve_tag_states(
                reference, raw, provider, cache, visiting,
            ));
        } else if let Some(entry) = provider.block_by_name(member) {
            states.extend(entry.min_state..=entry.max_state);
        }
    }
    visiting.pop();
    states.sort_unstable();
    states.dedup();
    cache.insert(name.to_owned(), states.clone());
    states
}

/// Resolves a raw block tag map to sorted, deduplicated block state IDs per tag.
fn resolve_block_tags(
    raw: &BTreeMap<String, Vec<String>>,
    provider: &dyn RegistryProvider,
) -> BTreeMap<String, Vec<u16>> {
    let mut cache = BTreeMap::new();
    let names: Vec<String> = raw.keys().cloned().collect();
    for name in &names {
        let mut visiting = Vec::new();
        resolve_tag_states(name, raw, provider, &mut cache, &mut visiting);
    }
    cache
}

/// Resolves one placed feature into an [`ResolvedOreFeature`], skipping non-ore features.
fn resolve_placed_feature(
    pack: &VanillaDatapack,
    placed: &PlacedFeatureDef,
    tags: &BTreeMap<String, Vec<u16>>,
    provider: &dyn RegistryProvider,
) -> Option<ResolvedOreFeature> {
    let feature_json = match &placed.feature {
        Value::String(reference) => pack.features.get(&resource_name(reference))?,
        Value::Object(_) => &placed.feature,
        _ => return None,
    };
    let feature = parse_ore_feature(feature_json, tags, provider)?;
    let mut placement = Vec::with_capacity(placed.placement.len());
    for modifier in &placed.placement {
        placement.push(parse_placement_modifier(modifier, tags, provider)?);
    }
    Some(ResolvedOreFeature { feature, placement })
}

/// Parses a `minecraft:ore` or `minecraft:scattered_ore` configured feature JSON.
///
/// Both types share the same config shape (`size`,
/// `discard_chance_on_air_exposure`, `targets`); `scattered_ore` only spreads
/// its blocks instead of growing one dense blob, which the approximate blob
/// walk covers closely enough. Resolving it keeps large copper/diamond ores on
/// the data-driven path instead of silently dropping them.
fn parse_ore_feature(
    json: &Value,
    tags: &BTreeMap<String, Vec<u16>>,
    provider: &dyn RegistryProvider,
) -> Option<OreFeature> {
    let scattered = match bare_name(json.get("type")?.as_str()?) {
        "ore" => false,
        "scattered_ore" => true,
        _ => return None,
    };
    let size = json
        .get("size")
        .and_then(Value::as_i64)
        .and_then(|size| i32::try_from(size).ok())
        .unwrap_or(1);
    let discard_chance_on_air_exposure = json
        .get("discard_chance_on_air_exposure")
        .and_then(Value::as_f64)
        .unwrap_or(0.0) as f32;
    let mut targets = Vec::new();
    for target in json.get("targets")?.as_array()? {
        let Ok(state_ref) = serde_json::from_value::<BlockStateRef>(target.get("state")?.clone())
        else {
            continue;
        };
        let Some(entry) = provider.block_by_name(&state_ref.name) else {
            continue;
        };
        let Some(predicate) = parse_block_predicate(target.get("target")?, tags, provider) else {
            continue;
        };
        targets.push(OreTarget {
            state: entry.default_state,
            predicate,
        });
    }
    if targets.is_empty() {
        return None;
    }
    Some(OreFeature {
        size,
        discard_chance_on_air_exposure,
        targets,
        scattered,
    })
}

/// Parses a block predicate JSON used by ore targets and `block_predicate_filter`.
fn parse_block_predicate(
    json: &Value,
    tags: &BTreeMap<String, Vec<u16>>,
    provider: &dyn RegistryProvider,
) -> Option<BlockPredicate> {
    let kind = json.get("predicate_type")?.as_str()?;
    match bare_name(kind) {
        "tag_match" => {
            let tag = json.get("tag")?.as_str()?.to_owned();
            let states = tags.get(&tag)?.clone();
            if states.is_empty() {
                return None;
            }
            Some(BlockPredicate::TagMatch { tag, states })
        }
        "height_match" => Some(BlockPredicate::HeightMatch {
            min_inclusive: i32::try_from(json.get("min_inclusive")?.as_i64()?).ok()?,
            max_inclusive: i32::try_from(json.get("max_inclusive")?.as_i64()?).ok()?,
        }),
        "block_match" => {
            let block = json.get("block")?.as_str()?.to_owned();
            let entry = provider.block_by_name(&block)?;
            let states: Vec<u16> = (entry.min_state..=entry.max_state).collect();
            Some(BlockPredicate::BlockMatch { block, states })
        }
        "all_of" => Some(BlockPredicate::AllOf(parse_predicate_list(
            json, tags, provider,
        )?)),
        "any_of" => Some(BlockPredicate::AnyOf(parse_predicate_list(
            json, tags, provider,
        )?)),
        "not" => Some(BlockPredicate::Not(Box::new(parse_block_predicate(
            json.get("rule")?,
            tags,
            provider,
        )?))),
        _ => None,
    }
}

/// Parses the `rules` list of an `all_of`/`any_of` predicate.
fn parse_predicate_list(
    json: &Value,
    tags: &BTreeMap<String, Vec<u16>>,
    provider: &dyn RegistryProvider,
) -> Option<Vec<BlockPredicate>> {
    let mut rules = Vec::new();
    for rule in json.get("rules")?.as_array()? {
        rules.push(parse_block_predicate(rule, tags, provider)?);
    }
    if rules.is_empty() { None } else { Some(rules) }
}

/// Parses an integer provider (`count`).
fn parse_int_provider(json: &Value) -> Option<IntProvider> {
    match json {
        Value::Number(number) => Some(IntProvider::Constant(i32::try_from(number.as_i64()?).ok()?)),
        Value::Object(map) => match bare_name(map.get("type")?.as_str()?) {
            "constant" => Some(IntProvider::Constant(
                i32::try_from(map.get("value")?.as_i64()?).ok()?,
            )),
            "uniform" => Some(IntProvider::Uniform {
                min_inclusive: i32::try_from(map.get("min_inclusive")?.as_i64()?).ok()?,
                max_inclusive: i32::try_from(map.get("max_inclusive")?.as_i64()?).ok()?,
            }),
            _ => None,
        },
        _ => None,
    }
}

/// Parses a vertical anchor (`absolute`, `above_bottom`, `below_top` or a plain number).
fn parse_vertical_anchor(value: &Value) -> Option<VerticalAnchor> {
    match value {
        Value::Number(number) => Some(VerticalAnchor::Absolute(
            i32::try_from(number.as_i64()?).ok()?,
        )),
        Value::Object(map) => {
            let offset = |key: &str| -> Option<i32> { i32::try_from(map.get(key)?.as_i64()?).ok() };
            if let Some(offset) = offset("absolute") {
                Some(VerticalAnchor::Absolute(offset))
            } else if let Some(offset) = offset("above_bottom") {
                Some(VerticalAnchor::AboveBottom(offset))
            } else {
                offset("below_top").map(VerticalAnchor::BelowTop)
            }
        }
        _ => None,
    }
}

/// Parses a `height_range` height provider.
fn parse_height_provider(json: &Value) -> Option<HeightProvider> {
    match bare_name(json.get("type")?.as_str()?) {
        "constant" => Some(HeightProvider::Constant(parse_vertical_anchor(
            json.get("value")?,
        )?)),
        "uniform" => Some(HeightProvider::Uniform {
            min_inclusive: parse_vertical_anchor(json.get("min_inclusive")?)?,
            max_inclusive: parse_vertical_anchor(json.get("max_inclusive")?)?,
        }),
        "trapezoid" => Some(HeightProvider::Trapezoid {
            min_inclusive: parse_vertical_anchor(json.get("min_inclusive")?)?,
            max_inclusive: parse_vertical_anchor(json.get("max_inclusive")?)?,
            plateau: json
                .get("plateau")
                .and_then(Value::as_i64)
                .and_then(|plateau| i32::try_from(plateau).ok()),
        }),
        _ => None,
    }
}

/// Parses one placement modifier; unknown modifiers make the feature skip.
fn parse_placement_modifier(
    json: &Value,
    tags: &BTreeMap<String, Vec<u16>>,
    provider: &dyn RegistryProvider,
) -> Option<PlacementModifier> {
    match bare_name(json.get("type")?.as_str()?) {
        "count" => Some(PlacementModifier::Count(parse_int_provider(
            json.get("count")?,
        )?)),
        "in_square" => Some(PlacementModifier::InSquare),
        "height_range" => Some(PlacementModifier::HeightRange(parse_height_provider(
            json.get("height")?,
        )?)),
        "biome" => Some(PlacementModifier::Biome),
        "rarity_filter" => Some(PlacementModifier::RarityFilter(
            u32::try_from(json.get("chance")?.as_i64()?).ok()?,
        )),
        "block_predicate_filter" => Some(PlacementModifier::BlockPredicateFilter(
            parse_block_predicate(json.get("predicate")?, tags, provider)?,
        )),
        "heightmap" => Some(PlacementModifier::Heightmap {
            kind: HeightmapKind::parse(json.get("heightmap")?.as_str()?)?,
            fluids: resolve_fluid_states(provider),
        }),
        _ => None,
    }
}

/// Block states that the ocean-floor heightmaps treat as fluids.
///
/// Resolved from the `minecraft:water` and `minecraft:lava` block entries. Fluid
/// states carried by other blocks (for example waterlogged blocks) are not
/// modelled, which is acceptable for the placement modifiers used here.
fn resolve_fluid_states(provider: &dyn RegistryProvider) -> Vec<u16> {
    let mut states = Vec::new();
    for name in ["minecraft:water", "minecraft:lava"] {
        if let Some(entry) = provider.block_by_name(name) {
            states.extend(entry.min_state..=entry.max_state);
        }
    }
    states.sort_unstable();
    states.dedup();
    states
}

/// Places the data-driven ore features of the biomes present in a chunk.
///
/// RNG chain: the chunk decoration seed is [`set_decoration_seed`]; each
/// resolved feature consumes one [`set_feature_seed`] stream keyed by its
/// running ordinal and the `underground_ores` step (6). Every placement
/// modifier and the ore blob itself draw from that single stream in JSON
/// order, so the result is deterministic for a given seed and chunk.
///
/// The per-chunk feature union is deduplicated by resolved value and applied in
/// sorted biome-name order, then datapack list order. The `biome` placement
/// modifier is a no-op because features are already selected per biome.
pub fn place_ore_features(
    seed: i64,
    cx: i32,
    cz: i32,
    col: &mut ChunkColumn,
    biome_names: &[&str; 256],
    set: &VanillaFeatureSet,
) {
    if set.by_biome.is_empty() {
        return;
    }
    let deco_seed = set_decoration_seed(seed, cx, cz);
    let mut biomes: Vec<&str> = biome_names.to_vec();
    biomes.sort_unstable();
    biomes.dedup();
    let mut attempted: Vec<&ResolvedOreFeature> = Vec::new();
    let mut ordinal = 0_u32;
    for biome_name in biomes {
        let Some(features) = set.by_biome.get(biome_name) else {
            continue;
        };
        for resolved in features {
            let index = ordinal;
            ordinal = ordinal.wrapping_add(1);
            if attempted.contains(&resolved) {
                continue;
            }
            attempted.push(resolved);
            let mut rng = set_feature_seed(deco_seed, index, ORE_STEP);
            place_resolved_ore(col, &mut rng, resolved);
        }
    }
}

/// Runs the placement modifier chain of one resolved feature and places each surviving ore blob.
fn place_resolved_ore(
    col: &mut ChunkColumn,
    rng: &mut Xoroshiro128PlusPlus,
    resolved: &ResolvedOreFeature,
) {
    let positions = run_placement(col, rng, &resolved.placement);
    for (x, y, z) in positions {
        place_ore_blob(col, rng, &resolved.feature, x, y, z);
    }
}

/// Applies `placement` in order to a single position at the chunk origin and
/// returns the surviving positions.
///
/// Positions start at `(0, 0, 0)` and are transformed in place, drawing from
/// `rng` in JSON order. The chain stops early once no position survives.
fn run_placement(
    col: &ChunkColumn,
    rng: &mut Xoroshiro128PlusPlus,
    placement: &[PlacementModifier],
) -> Vec<(i32, i32, i32)> {
    let mut positions = vec![(0_i32, 0_i32, 0_i32)];
    for modifier in placement {
        match modifier {
            PlacementModifier::Count(count) => {
                // `rng` here is the deco-seeded stream from
                // `place_ore_features` (set_feature_seed), so placement draws
                // use the Java-31 bounded variant.
                let total = count.sample_java31(rng).max(0) as usize;
                // Perf bound (spec §5): a hostile datapack `count` must not
                // explode the per-chunk position list; vanilla counts are
                // far below this cap.
                let total = total.min(MAX_ORE_POSITIONS_PER_FEATURE / positions.len().max(1));
                let mut expanded = Vec::with_capacity(positions.len().saturating_mul(total));
                for _ in 0..total {
                    expanded.extend_from_slice(&positions);
                }
                positions = expanded;
            }
            PlacementModifier::InSquare => {
                for position in &mut positions {
                    position.0 += rng.next_int_bounded_java31(16) as i32;
                    position.2 += rng.next_int_bounded_java31(16) as i32;
                }
            }
            PlacementModifier::HeightRange(height) => {
                for position in &mut positions {
                    position.1 = height.sample_java31(rng);
                }
            }
            PlacementModifier::Biome => {}
            PlacementModifier::RarityFilter(chance) => {
                let chance = *chance;
                positions.retain(|_| {
                    let roll = rng.next_float();
                    chance > 0 && roll < 1.0 / chance as f32
                });
            }
            PlacementModifier::BlockPredicateFilter(predicate) => {
                positions.retain(|&(x, y, z)| {
                    let (Ok(x), Ok(z)) = (usize::try_from(x), usize::try_from(z)) else {
                        return false;
                    };
                    if x >= 16 || z >= 16 {
                        return false;
                    }
                    // Vegetation-style filters check the block above the floor;
                    // accept either the position itself or the position above.
                    predicate.matches(col.get_block(x, y, z), y)
                        || predicate.matches(col.get_block(x, y + 1, z), y + 1)
                });
            }
            PlacementModifier::Heightmap { kind, fluids } => {
                let mut kept = Vec::with_capacity(positions.len());
                for (x, _, z) in positions {
                    let (Ok(ux), Ok(uz)) = (usize::try_from(x), usize::try_from(z)) else {
                        continue;
                    };
                    if ux >= 16 || uz >= 16 {
                        continue;
                    }
                    if let Some(y) = heightmap_y(col, ux, uz, *kind, fluids) {
                        kept.push((x, y, z));
                    }
                }
                positions = kept;
            }
        }
        if positions.is_empty() {
            break;
        }
    }
    positions
}

/// First available Y above the heightmap surface of column `(x, z)`.
///
/// Offset convention: like vanilla heightmaps, the returned value is one above
/// the highest matching block, i.e. the Y of the first block *above* the
/// surface (where a feature is placed). A column without a matching block
/// yields [`MIN_WORLD_Y`].
///
/// `fluids` lists the block states treated as fluids by the ocean-floor
/// variants. Returns `None` for heightmap kinds this pipeline does not model.
fn heightmap_y(
    col: &ChunkColumn,
    x: usize,
    z: usize,
    kind: HeightmapKind,
    fluids: &[u16],
) -> Option<i32> {
    if !kind.is_supported() {
        return None;
    }
    Some(
        (MIN_WORLD_Y..MAX_WORLD_Y)
            .rev()
            .find(|&y| kind.matches(col.get_block(x, y, z), fluids))
            .map_or(MIN_WORLD_Y, |y| y + 1),
    )
}

/// Cross-section radius coefficient of the filled ore ellipsoid
/// (`radius = profile * COEFF * sqrt(size)`), calibrated against the
/// black-box seed-5 counts: vanilla `size: 64` granite/diorite blobs place
/// ~170 blocks each (~8_400 over 25 chunks) with cross-section radius ~2.8,
/// and isolated `size: 33` dirt blobs occupy roughly `10 x 5 x 4` bounding
/// boxes at ~110 blocks with radius ~2.0. A radius linear in `size` overfills
/// the large blobs by ~2.7x, while `sqrt(size)` fits both calibration points
/// (and keeps small veins at a handful of blocks).
const ORE_BLOB_RADIUS_COEFF: f32 = 0.31;

/// Places one `minecraft:ore` blob at `(ox, oy, oz)` chunk-local coordinates.
///
/// The blob is an ellipsoid walk: the centre lerps between two random
/// endpoints `size` times and each step fills the sphere of the
/// size-dependent radius around the centre, matching the filled-vein volumes
/// measured in the vanilla baseline (a `size: 64` blob places well over a
/// hundred blocks, not `size` single blocks). `scattered_ore` features keep
/// the thin one-cell-per-step spread instead. Air exposure is detected
/// against block state `0` (`minecraft:air` in the resolved registry) and
/// spends `discard_chance_on_air_exposure`.
fn place_ore_blob(
    col: &mut ChunkColumn,
    rng: &mut Xoroshiro128PlusPlus,
    ore: &OreFeature,
    ox: i32,
    oy: i32,
    oz: i32,
) {
    if ore.size <= 0 || ore.targets.is_empty() {
        return;
    }
    // Perf bound (spec §5): clamp the blob walk so a datapack `size` cannot
    // turn one feature into an unbounded per-chunk loop. Vanilla sizes are
    // <= 64ish; 256 leaves generous headroom.
    let size = ore.size.min(MAX_ORE_BLOB_SIZE);
    let angle = rng.next_float() * std::f32::consts::PI;
    let (sin, cos) = angle.sin_cos();
    let spread = size as f32 / 8.0;
    // `rng` is the same deco-seeded stream that ran the placement chain for
    // this feature (see `place_resolved_ore`), so blob offsets use Java-31.
    let start = (
        ox as f32 + sin * spread,
        oy as f32 + rng.next_int_bounded_java31(3) as f32 - 1.0,
        oz as f32 + cos * spread,
    );
    let end = (
        ox as f32 - sin * spread,
        oy as f32 + rng.next_int_bounded_java31(3) as f32 - 1.0,
        oz as f32 - cos * spread,
    );
    for step in 0..size {
        let t = (step as f32 + 0.5) / size as f32;
        let center_x = start.0 + (end.0 - start.0) * t;
        let center_y = start.1 + (end.1 - start.1) * t;
        let center_z = start.2 + (end.2 - start.2) * t;
        let radius = (0.5 + 0.5 * (std::f32::consts::PI * t).sin())
            * ORE_BLOB_RADIUS_COEFF
            * (size as f32).sqrt();
        let r = radius.ceil() as i32;
        if ore.scattered {
            // Thin spread: one jittered cell per step along the axis.
            let bound = (2 * r + 1) as u32;
            let x = center_x.round() as i32 + rng.next_int_bounded_java31(bound) as i32 - r;
            let y = center_y.round() as i32 + rng.next_int_bounded_java31(bound) as i32 - r;
            let z = center_z.round() as i32 + rng.next_int_bounded_java31(bound) as i32 - r;
            try_place_ore_cell(col, rng, ore, x, y, z);
        } else {
            // Filled ellipsoid: every cell of the step sphere whose centre is
            // within the radius.
            let (cx, cy, cz) = (
                center_x.round() as i32,
                center_y.round() as i32,
                center_z.round() as i32,
            );
            for dx in -r..=r {
                for dy in -r..=r {
                    for dz in -r..=r {
                        let dist2 = (dx * dx + dy * dy + dz * dz) as f32;
                        if dist2 > radius * radius {
                            continue;
                        }
                        try_place_ore_cell(col, rng, ore, cx + dx, cy + dy, cz + dz);
                    }
                }
            }
        }
    }
}

/// Places one ore cell when it lies in the chunk and matches a target rule.
fn try_place_ore_cell(
    col: &mut ChunkColumn,
    rng: &mut Xoroshiro128PlusPlus,
    ore: &OreFeature,
    x: i32,
    y: i32,
    z: i32,
) {
    if !(0..16).contains(&x) || !(0..16).contains(&z) || !(MIN_WORLD_Y..MAX_FEATURE_Y).contains(&y)
    {
        return;
    }
    let (ux, uz) = (x as usize, z as usize);
    let current = col.get_block(ux, y, uz);
    let Some(state) = ore.target_state(current, y) else {
        return;
    };
    if ore.discard_chance_on_air_exposure > 0.0
        && air_exposed(col, x, y, z)
        && rng.next_float() < ore.discard_chance_on_air_exposure
    {
        return;
    }
    col.set_block(ux, y, uz, state);
}

/// Whether any of the six neighbours of `(x, y, z)` is air.
///
/// Block state `0` is treated as air (the resolved registry's `minecraft:air`).
/// Positions outside the chunk horizontally are treated as solid and positions
/// outside the world vertically as air.
fn air_exposed(col: &ChunkColumn, x: i32, y: i32, z: i32) -> bool {
    let neighbours = [
        (x + 1, y, z),
        (x - 1, y, z),
        (x, y + 1, z),
        (x, y - 1, z),
        (x, y, z + 1),
        (x, y, z - 1),
    ];
    neighbours.into_iter().any(|(nx, ny, nz)| {
        if !(0..16).contains(&nx) || !(0..16).contains(&nz) {
            return false;
        }
        if !(MIN_WORLD_Y..MAX_FEATURE_Y).contains(&ny) {
            return true;
        }
        col.get_block(nx as usize, ny, nz as usize) == 0
    })
}

#[cfg(test)]
mod tests {
    use rad_core::registry_provider::{
        BlockRegistryEntry, RegistryProviderError, RegistryTagSet, TagDefinition, VersionMetadata,
    };

    use super::*;
    use crate::world_core::anvil::ChunkSection;
    use crate::world_core::worldgen::OVERWORLD_SECTIONS;
    use crate::world_core::worldgen::vanilla::datapack::BiomeDef;

    fn test_column(ground_y: i32) -> ChunkColumn {
        let palette = FeaturePalette::default();
        let mut col =
            ChunkColumn::from_sections(vec![ChunkSection::Uniform(0); OVERWORLD_SECTIONS]);
        for x in 0..16 {
            for z in 0..16 {
                col.set_block(x, ground_y, z, palette.grass_block);
            }
        }
        col
    }

    fn sand_column(ground_y: i32) -> ChunkColumn {
        let palette = FeaturePalette::default();
        let mut col =
            ChunkColumn::from_sections(vec![ChunkSection::Uniform(0); OVERWORLD_SECTIONS]);
        for x in 0..16 {
            for z in 0..16 {
                col.set_block(x, ground_y, z, palette.sand);
            }
        }
        col
    }

    fn count_states(col: &ChunkColumn, states: &[u16]) -> u64 {
        let mut count = 0;
        for x in 0..16usize {
            for z in 0..16usize {
                for y in MIN_WORLD_Y..MAX_FEATURE_Y {
                    if states.contains(&col.get_block(x, y, z)) {
                        count += 1;
                    }
                }
            }
        }
        count
    }

    #[test]
    fn biome_names_select_expected_tree_species() {
        let cases: &[(&str, &[TreeKind])] = &[
            ("minecraft:plains", OAK_ONLY),
            ("minecraft:forest", FOREST_TREES),
            ("minecraft:birch_forest", BIRCH_ONLY),
            ("minecraft:old_growth_birch_forest", BIRCH_ONLY),
            ("minecraft:taiga", SPRUCE_ONLY),
            ("minecraft:snowy_taiga", SPRUCE_ONLY),
            ("minecraft:snowy_plains", SPRUCE_ONLY),
            ("minecraft:ice_spikes", SPRUCE_ONLY),
            ("minecraft:grove", SPRUCE_ONLY),
            ("minecraft:jungle", JUNGLE_TREES),
            ("minecraft:sparse_jungle", JUNGLE_TREES),
            ("minecraft:bamboo_jungle", JUNGLE_TREES),
            ("minecraft:savanna", ACACIA_ONLY),
            ("minecraft:windswept_savanna", ACACIA_ONLY),
            ("minecraft:dark_forest", DARK_OAK_ONLY),
            ("minecraft:pale_garden", PALE_OAK_ONLY),
            ("minecraft:cherry_grove", CHERRY_ONLY),
            ("minecraft:swamp", OAK_ONLY),
            ("minecraft:mangrove_swamp", MANGROVE_ONLY),
            ("minecraft:meadow", OAK_ONLY),
            ("minecraft:windswept_hills", SPRUCE_ONLY),
        ];
        for &(name, expected) in cases {
            assert_eq!(
                tree_candidates_for_biome(name),
                expected,
                "unexpected tree candidates for {name}"
            );
        }
        assert!(tree_candidates_for_biome("minecraft:ocean").is_empty());
        assert!(tree_candidates_for_biome("minecraft:desert").is_empty());
    }

    #[test]
    fn biome_tree_rolls_stay_within_candidates() {
        let mut rng = Xoroshiro128PlusPlus::from_seed(7);
        for name in [
            "minecraft:forest",
            "minecraft:plains",
            "minecraft:jungle",
            "minecraft:birch_forest",
            "minecraft:taiga",
            "minecraft:savanna",
            "minecraft:cherry_grove",
            "minecraft:mangrove_swamp",
            "minecraft:dark_forest",
            "minecraft:pale_garden",
        ] {
            let candidates = tree_candidates_for_biome(name);
            let mut planted = 0;
            for _ in 0..128 {
                if let Some(kind) = tree_kind_for_biome(name, &mut rng) {
                    assert!(
                        candidates.contains(&kind),
                        "{name} produced unexpected {kind:?}"
                    );
                    planted += 1;
                }
            }
            assert!(planted > 0, "{name} never produced a tree");
        }
    }

    #[test]
    fn tree_densities_follow_vanilla_placed_feature_counts() {
        let trees = |name: &str| decoration_for_biome(name).trees;
        // `trees_birch_and_oak_leaf_litter` and `trees_taiga` are 10.1 per chunk.
        assert!((trees("minecraft:forest") - 10.1).abs() < 0.01);
        assert!((trees("minecraft:taiga") - 10.1).abs() < 0.01);
        // `trees_plains` is a weighted {0: 19, 1: 1} count.
        assert!(trees("minecraft:plains") <= 0.1);
        // `trees_snowy` is {0: 9, 1: 1}.
        assert!(trees("minecraft:snowy_plains") <= 0.2);
        // `trees_jungle` count is 50.
        assert!(trees("minecraft:jungle") >= 40.0);
        // Deserts and oceans have no tree feature.
        assert_eq!(trees("minecraft:desert"), 0.0);
        assert_eq!(trees("minecraft:ocean"), 0.0);
    }

    #[test]
    fn forest_decorates_more_trees_than_plains() {
        let palette = FeaturePalette::default();
        let surface_ys = [64i32; 256];
        let biomes = [VanillaBiome::Forest; 256];
        let forest_names = ["minecraft:forest"; 256];
        let plains_names = ["minecraft:plains"; 256];
        let mut forest_logs = 0;
        let mut plains_logs = 0;
        for chunk in 0..4 {
            let mut forest = test_column(64);
            decorate_chunk_named(
                11,
                chunk,
                0,
                &mut forest,
                &surface_ys,
                &biomes,
                &forest_names,
                &palette,
            );
            forest_logs += count_states(
                &forest,
                &[
                    palette.oak_log,
                    palette.birch_log,
                    palette.spruce_log,
                    palette.jungle_log,
                    palette.acacia_log,
                    palette.dark_oak_log,
                    palette.cherry_log,
                    palette.mangrove_log,
                    palette.pale_oak_log,
                ],
            );
            let mut plains = test_column(64);
            decorate_chunk_named(
                11,
                chunk,
                0,
                &mut plains,
                &surface_ys,
                &biomes,
                &plains_names,
                &palette,
            );
            plains_logs += count_states(
                &plains,
                &[
                    palette.oak_log,
                    palette.birch_log,
                    palette.spruce_log,
                    palette.jungle_log,
                    palette.acacia_log,
                    palette.dark_oak_log,
                    palette.cherry_log,
                    palette.mangrove_log,
                    palette.pale_oak_log,
                ],
            );
        }
        assert!(
            forest_logs > plains_logs * 4,
            "forest planted {forest_logs} logs, plains {plains_logs}"
        );
    }

    #[test]
    fn forest_tree_kind_roll_matches_selector_shares() {
        // Datapack selector: birch 0.20, fancy oak 0.10, default oak rest.
        let mut rng = Xoroshiro128PlusPlus::from_seed(99);
        let (mut oak, mut birch, mut fancy) = (0, 0, 0);
        for _ in 0..4000 {
            match tree_kind_for_biome("minecraft:forest", &mut rng) {
                Some(TreeKind::Oak) => oak += 1,
                Some(TreeKind::Birch) => birch += 1,
                Some(TreeKind::FancyOak) => fancy += 1,
                other => panic!("unexpected forest tree {other:?}"),
            }
        }
        let birch_share = birch as f32 / 4000.0;
        let fancy_share = fancy as f32 / 4000.0;
        assert!(
            (0.15..0.25).contains(&birch_share),
            "birch share {birch_share} (oak {oak}, fancy {fancy})"
        );
        assert!(
            (0.05..0.15).contains(&fancy_share),
            "fancy oak share {fancy_share} (oak {oak}, birch {birch})"
        );
    }

    #[test]
    fn leaf_litter_tree_scatters_litter_on_the_ground() {
        let palette = FeaturePalette::default();
        let mut rng = Xoroshiro128PlusPlus::from_seed(31);
        let mut col = test_column(64);
        assert!(place_tree(
            &mut col,
            8,
            65,
            8,
            TreeKind::Oak,
            true,
            &palette,
            &mut rng
        ));
        let mut litter = 0;
        for x in 0..16usize {
            for z in 0..16usize {
                if col.get_block(x, 65, z) == palette.leaf_litter {
                    litter += 1;
                    assert_eq!(
                        col.get_block(x, 64, z),
                        palette.grass_block,
                        "litter at ({x}, {z}) is not on grass"
                    );
                }
            }
        }
        assert!(litter >= 8, "expected a litter ring, placed {litter}");
    }

    #[test]
    fn tree_overlapping_an_existing_trunk_fails() {
        let palette = FeaturePalette::default();
        let mut rng = Xoroshiro128PlusPlus::from_seed(41);
        let mut col = test_column(64);
        assert!(place_tree(
            &mut col,
            8,
            65,
            8,
            TreeKind::Oak,
            false,
            &palette,
            &mut rng
        ));
        let mut rng2 = Xoroshiro128PlusPlus::from_seed(43);
        // The second oak's canopy (radius 2) reaches the first trunk at x=8
        // from x=10, and canopy cells may not overwrite logs.
        assert!(!place_tree(
            &mut col,
            10,
            65,
            8,
            TreeKind::Oak,
            false,
            &palette,
            &mut rng2
        ));
    }

    #[test]
    fn desert_places_cactus_and_dead_bushes_on_sand() {
        let palette = FeaturePalette::default();
        let surface_ys = [64i32; 256];
        let biomes = [VanillaBiome::Desert; 256];
        let names = ["minecraft:desert"; 256];
        let mut cactus = 0;
        let mut dead_bush = 0;
        for chunk in 0..8 {
            let mut col = sand_column(64);
            decorate_chunk_named(
                5,
                chunk,
                0,
                &mut col,
                &surface_ys,
                &biomes,
                &names,
                &palette,
            );
            for x in 0..16usize {
                for z in 0..16usize {
                    for y in 65..72 {
                        let block = col.get_block(x, y, z);
                        if block == palette.cactus {
                            cactus += 1;
                        } else if block == palette.dead_bush {
                            dead_bush += 1;
                        }
                    }
                }
            }
        }
        assert!(cactus > 0, "desert placed no cactus");
        assert!(dead_bush > 0, "desert placed no dead bush");
    }

    fn ocean_floor_column(floor_y: i32, floor: u16) -> ChunkColumn {
        let palette = FeaturePalette::default();
        let mut col =
            ChunkColumn::from_sections(vec![ChunkSection::Uniform(0); OVERWORLD_SECTIONS]);
        for x in 0..16 {
            for z in 0..16 {
                col.set_block(x, floor_y, z, floor);
                for y in floor_y + 1..=super::super::SEA_LEVEL {
                    col.set_block(x, y, z, palette.water);
                }
            }
        }
        col
    }

    #[test]
    fn warm_ocean_places_kelp_seagrass_pickles_and_coral_on_the_floor() {
        let palette = FeaturePalette::default();
        let surface_ys = [40i32; 256];
        let biomes = [VanillaBiome::Ocean; 256];
        let names = ["minecraft:warm_ocean"; 256];
        let (mut kelp, mut seagrass, mut pickles, mut coral) = (0u64, 0u64, 0u64, 0u64);
        for chunk in 0..8 {
            let mut col = ocean_floor_column(40, palette.sand);
            decorate_chunk_named(
                5,
                chunk,
                0,
                &mut col,
                &surface_ys,
                &biomes,
                &names,
                &palette,
            );
            kelp += count_states(&col, &[palette.kelp]);
            seagrass += count_states(&col, &[palette.seagrass]);
            pickles += count_states(&col, &[palette.sea_pickle]);
            coral += count_states(&col, &[palette.coral_block, palette.coral_fan]);
            // Kelp must sit in a contiguous water-born stack on the floor.
            for x in 0..16usize {
                for z in 0..16usize {
                    for y in 41..super::super::SEA_LEVEL {
                        if col.get_block(x, y, z) == palette.kelp {
                            let below = col.get_block(x, y - 1, z);
                            assert!(
                                below == palette.kelp
                                    || below == palette.sand
                                    || below == palette.seagrass,
                                "kelp at ({x},{y},{z}) floats on {below}"
                            );
                        }
                    }
                }
            }
        }
        assert!(kelp > 0, "warm ocean placed no kelp");
        assert!(seagrass > 0, "warm ocean placed no seagrass");
        assert!(pickles > 0, "warm ocean placed no sea pickles");
        assert!(coral > 0, "warm ocean placed no coral");
    }

    #[test]
    fn cold_ocean_never_places_coral_or_pickles() {
        let palette = FeaturePalette::default();
        let surface_ys = [40i32; 256];
        let biomes = [VanillaBiome::Ocean; 256];
        let names = ["minecraft:cold_ocean"; 256];
        let mut coral = 0u64;
        let mut pickles = 0u64;
        for chunk in 0..4 {
            let mut col = ocean_floor_column(40, palette.sand);
            decorate_chunk_named(
                5,
                chunk,
                0,
                &mut col,
                &surface_ys,
                &biomes,
                &names,
                &palette,
            );
            coral += count_states(&col, &[palette.coral_block, palette.coral_fan]);
            pickles += count_states(&col, &[palette.sea_pickle]);
        }
        assert_eq!(coral, 0, "cold ocean must not grow coral");
        assert_eq!(pickles, 0, "cold ocean must not grow sea pickles");
    }

    #[test]
    fn ice_spikes_biome_grows_packed_ice_cones() {
        let palette = FeaturePalette::default();
        assert!(palette.is_resolved(palette.packed_ice));
        let surface_ys = [64i32; 256];
        let biomes = [VanillaBiome::SnowyPlains; 256];
        let names = ["minecraft:ice_spikes"; 256];
        let mut ice = 0u64;
        for chunk in 0..32 {
            let mut col = test_column(64);
            decorate_chunk_named(
                3,
                chunk,
                0,
                &mut col,
                &surface_ys,
                &biomes,
                &names,
                &palette,
            );
            ice += count_states(&col, &[palette.packed_ice]);
        }
        assert!(ice > 0, "ice_spikes placed no packed ice");
    }

    #[test]
    fn jungle_bamboo_vines_and_patches_place() {
        let palette = FeaturePalette::default();
        let surface_ys = [64i32; 256];
        // Bamboo jungle: bamboo stalks on grass.
        let biomes = [VanillaBiome::Forest; 256];
        let bamboo_names = ["minecraft:bamboo_jungle"; 256];
        let mut bamboo = 0u64;
        for chunk in 0..8 {
            let mut col = test_column(64);
            decorate_chunk_named(
                9,
                chunk,
                0,
                &mut col,
                &surface_ys,
                &biomes,
                &bamboo_names,
                &palette,
            );
            bamboo += count_states(&col, &[palette.bamboo]);
        }
        assert!(bamboo > 0, "bamboo_jungle placed no bamboo");
        // Jungle with a log wall: vines climb logs; melons scatter.
        let jungle_names = ["minecraft:jungle"; 256];
        let (mut vines, mut melons) = (0u64, 0u64);
        for chunk in 0..8 {
            let mut col = test_column(64);
            // A single log wall at x=8: vines need a free horizontal
            // neighbour, so a solid log fill would leave nowhere to climb.
            for z in 0..16usize {
                for y in 65..=67 {
                    col.set_block(8, y, z, palette.jungle_log);
                }
            }
            decorate_chunk_named(
                9,
                chunk,
                0,
                &mut col,
                &surface_ys,
                &biomes,
                &jungle_names,
                &palette,
            );
            vines += count_states(&col, &[palette.vine]);
            melons += count_states(&col, &[palette.melon]);
        }
        assert!(vines > 0, "jungle placed no vines on logs");
        assert!(melons > 0, "jungle placed no melons");
        // Taiga: pumpkin patch scatter.
        let taiga_names = ["minecraft:taiga"; 256];
        let mut pumpkins = 0u64;
        for chunk in 0..16 {
            let mut col = test_column(64);
            decorate_chunk_named(
                9,
                chunk,
                0,
                &mut col,
                &surface_ys,
                &biomes,
                &taiga_names,
                &palette,
            );
            pumpkins += count_states(&col, &[palette.pumpkin]);
        }
        assert!(pumpkins > 0, "taiga placed no pumpkins");
    }

    #[test]
    fn lily_pads_float_on_river_water() {
        let palette = FeaturePalette::default();
        let surface_ys = [56i32; 256];
        let biomes = [VanillaBiome::River; 256];
        let names = ["minecraft:river"; 256];
        let mut pads = 0u64;
        for chunk in 0..16 {
            let mut col = ocean_floor_column(56, palette.dirt);
            decorate_chunk_named(
                4,
                chunk,
                0,
                &mut col,
                &surface_ys,
                &biomes,
                &names,
                &palette,
            );
            pads += count_states(&col, &[palette.lily_pad]);
            for x in 0..16usize {
                for z in 0..16usize {
                    if col.get_block(x, super::super::SEA_LEVEL + 1, z) == palette.lily_pad {
                        assert_eq!(
                            col.get_block(x, super::super::SEA_LEVEL, z),
                            palette.water,
                            "lily pad at ({x},{z}) is not floating on water"
                        );
                    }
                }
            }
        }
        assert!(pads > 0, "river placed no lily pads");
    }

    #[test]
    fn underwater_decoration_is_deterministic_per_seed_and_chunk() {
        let palette = FeaturePalette::default();
        let surface_ys = [40i32; 256];
        let biomes = [VanillaBiome::Ocean; 256];
        let names = ["minecraft:warm_ocean"; 256];
        let hash = |col: &ChunkColumn| -> u64 {
            let mut acc = 0xcbf2_9ce4_8422_2325_u64;
            for x in 0..16usize {
                for z in 0..16usize {
                    for y in MIN_WORLD_Y..MAX_FEATURE_Y {
                        acc ^= u64::from(col.get_block(x, y, z));
                        acc = acc.wrapping_mul(0x0000_0100_0000_01b3);
                    }
                }
            }
            acc
        };
        let decorate = |cx: i32| {
            let mut col = ocean_floor_column(40, palette.sand);
            decorate_chunk_named(42, cx, 3, &mut col, &surface_ys, &biomes, &names, &palette);
            hash(&col)
        };
        assert_eq!(decorate(7), decorate(7), "same seed+chunk must match");
        assert_ne!(decorate(7), decorate(8), "different chunk must differ");
    }

    #[test]
    fn provider_resolved_blocks_drive_per_biome_flower_species() {
        let mk = |name: &str, state: u16| BlockRegistryEntry {
            block_id: state,
            name: name.to_owned(),
            default_state: state,
            min_state: state,
            max_state: state,
        };
        let provider = OreTestProvider {
            blocks: vec![
                mk("minecraft:azure_bluet", 200),
                mk("minecraft:blue_orchid", 201),
                mk("minecraft:allium", 202),
                mk("minecraft:oxeye_daisy", 203),
                mk("minecraft:cornflower", 204),
                mk("minecraft:pink_tulip", 205),
                mk("minecraft:seagrass", 210),
            ],
            tags: Vec::new(),
            expose_tags: false,
        };
        let mut palette = FeaturePalette {
            air: 0,
            ..FeaturePalette::default()
        };
        palette.resolve_provider_blocks(&provider);
        assert_eq!(palette.seagrass, 210);
        assert_eq!(palette.azure_bluet, 200);
        assert_eq!(palette.pumpkin, 92, "unresolved blocks keep their state");
        let mut rng = Xoroshiro128PlusPlus::from_seed(17);
        for _ in 0..64 {
            let flower = flower_state_for_biome("minecraft:meadow", &palette, &mut rng);
            assert!(
                [200, 203, 204].contains(&flower),
                "meadow flower {flower} not in species set"
            );
            assert_eq!(
                flower_state_for_biome("minecraft:swamp", &palette, &mut rng),
                201,
                "swamp must pick blue orchid"
            );
        }
    }

    #[test]
    fn heuristic_ore_bands_stay_within_spec_y_ranges() {
        for wy in -64..=320 {
            match heuristic_ore_kind_for_y(wy, false) {
                HeuristicOreKind::Diamond => assert!(wy <= 16, "diamond at {wy}"),
                HeuristicOreKind::Redstone => assert!(wy <= -32, "redstone at {wy}"),
                HeuristicOreKind::Lapis | HeuristicOreKind::Gold => {
                    assert!((-64..=32).contains(&wy), "lapis/gold at {wy}")
                }
                HeuristicOreKind::Iron => assert!((-64..=256).contains(&wy), "iron at {wy}"),
                HeuristicOreKind::Copper => assert!((-16..=112).contains(&wy), "copper at {wy}"),
                HeuristicOreKind::Coal | HeuristicOreKind::Emerald => {}
            }
            assert_ne!(
                heuristic_ore_kind_for_y(wy, false),
                HeuristicOreKind::Emerald,
                "emerald outside mountains at {wy}"
            );
            if mountain_emerald(wy) {
                assert_eq!(
                    heuristic_ore_kind_for_y(wy, true),
                    HeuristicOreKind::Emerald
                );
            }
        }
        fn mountain_emerald(wy: i32) -> bool {
            wy < 0
        }
    }

    #[test]
    fn every_treeful_biome_has_tree_candidates_and_treeless_have_none() {
        // All Overworld biome names from `biome_ids.rs` (nether/end excluded).
        const OVERWORLD: &[&str] = &[
            "plains",
            "sunflower_plains",
            "forest",
            "flower_forest",
            "birch_forest",
            "dark_forest",
            "pale_garden",
            "old_growth_birch_forest",
            "old_growth_pine_taiga",
            "old_growth_spruce_taiga",
            "desert",
            "swamp",
            "mangrove_swamp",
            "taiga",
            "snowy_taiga",
            "snowy_plains",
            "ice_spikes",
            "savanna",
            "savanna_plateau",
            "windswept_hills",
            "windswept_gravelly_hills",
            "windswept_forest",
            "windswept_savanna",
            "jungle",
            "sparse_jungle",
            "bamboo_jungle",
            "badlands",
            "eroded_badlands",
            "wooded_badlands",
            "meadow",
            "cherry_grove",
            "grove",
            "snowy_slopes",
            "jagged_peaks",
            "beach",
            "snowy_beach",
            "stony_shore",
            "river",
            "frozen_river",
            "warm_ocean",
            "lukewarm_ocean",
            "deep_lukewarm_ocean",
            "ocean",
            "deep_ocean",
            "cold_ocean",
            "deep_cold_ocean",
            "frozen_ocean",
            "deep_frozen_ocean",
            "mushroom_fields",
            "stony_peaks",
            "frozen_peaks",
            "lush_caves",
            "dripstone_caves",
            "deep_dark",
        ];
        for bare in OVERWORLD {
            let name = format!("minecraft:{bare}");
            if decoration_for_biome(&name).trees > 0.0 {
                assert!(
                    !tree_candidates_for_biome(&name).is_empty(),
                    "{bare} has a tree density but no tree candidates"
                );
            }
        }
        for bare in [
            "desert",
            "ocean",
            "deep_ocean",
            "warm_ocean",
            "river",
            "beach",
            "mushroom_fields",
            "stony_peaks",
            "frozen_peaks",
            "jagged_peaks",
            "lush_caves",
            "dripstone_caves",
            "deep_dark",
        ] {
            assert!(
                tree_candidates_for_biome(&format!("minecraft:{bare}")).is_empty(),
                "{bare} must be treeless"
            );
        }
    }

    #[test]
    fn sugar_cane_grows_only_beside_water() {
        let palette = FeaturePalette::default();
        let surface_ys = [64i32; 256];
        let biomes = [VanillaBiome::River; 256];
        let names = ["minecraft:river"; 256];
        let mut cane = 0;
        for chunk in 0..16 {
            let mut col = test_column(64);
            for z in 0..16usize {
                col.set_block(0, 64, z, palette.water);
            }
            decorate_chunk_named(
                7,
                chunk,
                0,
                &mut col,
                &surface_ys,
                &biomes,
                &names,
                &palette,
            );
            for x in 0..16usize {
                for z in 0..16usize {
                    for y in 65..70 {
                        if col.get_block(x, y, z) == palette.sugar_cane {
                            cane += 1;
                            // Cane requires horizontally adjacent water at
                            // its base level (matching `water_adjacent`:
                            // the surface and one below). Walk down the
                            // stack to its base and check those two levels;
                            // the spring pass may legitimately add water
                            // beyond the x=0 strip, so check adjacency, not
                            // position.
                            let mut base_y = y;
                            while base_y > 65
                                && col.get_block(x, base_y - 1, z) == palette.sugar_cane
                            {
                                base_y -= 1;
                            }
                            let beside_water =
                                [(1i32, 0i32), (-1, 0), (0, 1), (0, -1)]
                                    .iter()
                                    .any(|&(ox, oz)| {
                                        let (nx, nz) = (x as i32 + ox, z as i32 + oz);
                                        (0..16).contains(&nx)
                                            && (0..16).contains(&nz)
                                            && [base_y - 1, base_y - 2].iter().any(|&wy| {
                                                col.get_block(nx as usize, wy, nz as usize)
                                                    == palette.water
                                            })
                                    });
                            assert!(
                                beside_water,
                                "sugar cane at ({x}, {y}, {z}) has no adjacent water"
                            );
                        }
                    }
                }
            }
        }
        assert!(cane > 0, "no sugar cane was placed beside the water");
    }

    #[test]
    fn geode_carves_shell_and_hollow_in_stone() {
        let palette = FeaturePalette::default();
        let mut col =
            ChunkColumn::from_sections(vec![ChunkSection::Uniform(0); OVERWORLD_SECTIONS]);
        for x in 0..16 {
            for z in 0..16 {
                for y in 0..64 {
                    col.set_block(x, y, z, palette.stone);
                }
            }
        }
        let mut placed = false;
        for seed in 0..500i64 {
            let mut rng = Xoroshiro128PlusPlus::from_seed(seed);
            let mut trial = col.clone();
            place_geodes(&mut trial, &palette, &mut rng);
            if count_states(&trial, &[palette.smooth_basalt]) > 0 {
                assert!(count_states(&trial, &[palette.amethyst_block]) > 0);
                assert!(count_states(&trial, &[palette.calcite]) > 0);
                placed = true;
                break;
            }
        }
        assert!(placed, "no seed in 0..500 produced a geode");
    }

    #[test]
    fn stalagmite_and_stalactite_taper_from_their_bases() {
        let palette = FeaturePalette::default();
        let mut col = test_column(64);
        col.set_block(8, 80, 8, palette.stone);
        place_stalagmite(&mut col, 8, 64, 8, 4, false, &palette);
        assert_eq!(col.get_block(8, 65, 8), palette.pointed_up_base);
        assert_eq!(col.get_block(8, 67, 8), palette.pointed_up_frustum);
        assert_eq!(col.get_block(8, 68, 8), palette.pointed_up_tip);
        place_stalactite(&mut col, 8, 80, 8, 3, false, &palette);
        assert_eq!(col.get_block(8, 79, 8), palette.pointed_down_base);
        assert_eq!(col.get_block(8, 77, 8), palette.pointed_down_tip);
    }

    #[test]
    fn pointed_dripstone_never_grows_inside_solid_rock() {
        let palette = FeaturePalette::default();
        let mut col =
            ChunkColumn::from_sections(vec![ChunkSection::Uniform(0); OVERWORLD_SECTIONS]);
        for x in 0..16 {
            for z in 0..16 {
                for y in MIN_WORLD_Y..MAX_FEATURE_Y {
                    col.set_block(x, y, z, palette.stone);
                }
            }
        }
        let names = ["minecraft:dripstone_caves"; 256];
        let mut rng = Xoroshiro128PlusPlus::from_seed(99);
        place_pointed_dripstone(&mut col, &names, &palette, &mut rng);
        place_large_dripstones(&mut col, &names, &palette, &mut rng);
        place_dripstone_clusters(&mut col, &names, &palette, &mut rng);
        assert_eq!(
            count_states(
                &col,
                &[
                    palette.dripstone_block,
                    palette.pointed_up_tip,
                    palette.pointed_down_tip,
                ]
            ),
            0,
            "dripstone was written into solid rock"
        );
    }

    #[test]
    fn lava_disc_replaces_stone_over_a_barrier_layer() {
        let palette = FeaturePalette::default();
        let mut col =
            ChunkColumn::from_sections(vec![ChunkSection::Uniform(0); OVERWORLD_SECTIONS]);
        for x in 0..16 {
            for z in 0..16 {
                for y in 0..64 {
                    col.set_block(x, y, z, palette.stone);
                }
            }
        }
        let mut rng = Xoroshiro128PlusPlus::from_seed(7);
        place_lava_disc(&mut col, 8, 40, 8, &palette, &mut rng);
        assert_eq!(col.get_block(8, 40, 8), palette.lava);
        assert_eq!(col.get_block(8, 39, 8), palette.stone);
        assert!(count_states(&col, &[palette.lava]) >= 9);
    }

    #[test]
    fn spring_spills_sideways_under_a_stone_ceiling() {
        let palette = FeaturePalette::default();
        let mut col = test_column(64);
        for x in 0..16 {
            for z in 0..16 {
                col.set_block(x, 70, z, palette.stone);
            }
        }
        place_spring_cell(&mut col, 8, 69, 8, palette.water, &palette);
        assert_eq!(col.get_block(8, 69, 8), palette.water);
        assert_eq!(col.get_block(9, 69, 8), palette.water);
    }

    #[test]
    fn monster_room_hollows_a_room_with_spawner_and_chest() {
        let palette = FeaturePalette::default();
        let mut col =
            ChunkColumn::from_sections(vec![ChunkSection::Uniform(0); OVERWORLD_SECTIONS]);
        for x in 0..16 {
            for z in 0..16 {
                for y in 0..100 {
                    col.set_block(x, y, z, palette.stone);
                }
            }
        }
        let names = ["minecraft:plains"; 256];
        let mut placed = false;
        for seed in 0..200i64 {
            let mut trial = col.clone();
            let mut rng = Xoroshiro128PlusPlus::from_seed(seed);
            place_monster_rooms(&mut trial, &names, &palette, &mut rng);
            if count_states(&trial, &[palette.spawner]) >= 1 {
                assert!(
                    count_states(&trial, &[palette.chest]) >= 1,
                    "no monster room chest placed"
                );
                assert!(
                    count_states(&trial, &[palette.cobblestone, palette.mossy_cobblestone]) >= 10,
                    "room walls were not built"
                );
                placed = true;
                break;
            }
        }
        assert!(placed, "no seed in 0..200 produced a monster room");
    }

    #[test]
    fn monster_room_rejected_by_biome_and_air_palette() {
        let palette = FeaturePalette::default();
        let make_stone = || {
            let mut col =
                ChunkColumn::from_sections(vec![ChunkSection::Uniform(0); OVERWORLD_SECTIONS]);
            for x in 0..16 {
                for z in 0..16 {
                    for y in 0..100 {
                        col.set_block(x, y, z, palette.stone);
                    }
                }
            }
            col
        };
        // Ocean biome: generation is gated off entirely.
        let mut ocean_col = make_stone();
        let ocean_names = ["minecraft:ocean"; 256];
        let mut rng = Xoroshiro128PlusPlus::from_seed(5);
        place_monster_rooms(&mut ocean_col, &ocean_names, &palette, &mut rng);
        assert_eq!(count_states(&ocean_col, &[palette.spawner]), 0);
        // Air spawner state (fallback palette): the pass must no-op.
        let mut air_palette = palette;
        air_palette.spawner = air_palette.air;
        let mut air_col = make_stone();
        let plains_names = ["minecraft:plains"; 256];
        place_monster_rooms(&mut air_col, &plains_names, &air_palette, &mut rng);
        assert_eq!(
            count_states(&air_col, &[palette.cobblestone, palette.mossy_cobblestone]),
            0
        );
    }

    #[test]
    fn tall_grass_is_placed_as_a_supported_double_plant() {
        let palette = FeaturePalette::default();
        let surface_ys = [64i32; 256];
        let biomes = [VanillaBiome::Plains; 256];
        let names = ["minecraft:plains"; 256];
        let mut lower = 0;
        for chunk in 0..16 {
            let mut col = test_column(64);
            decorate_chunk_named(
                21,
                chunk,
                0,
                &mut col,
                &surface_ys,
                &biomes,
                &names,
                &palette,
            );
            for x in 0..16usize {
                for z in 0..16usize {
                    for y in 65..72 {
                        if col.get_block(x, y, z) == palette.tall_grass_upper {
                            lower += 1;
                            assert_eq!(
                                col.get_block(x, y - 1, z),
                                palette.tall_grass_lower,
                                "tall grass upper half without a lower half"
                            );
                        }
                    }
                }
            }
        }
        assert!(lower > 0, "no tall grass was placed in a plains chunk");
    }

    #[test]
    fn snowy_biomes_cover_the_surface_with_snow() {
        let palette = FeaturePalette::default();
        let surface_ys = [64i32; 256];
        let biomes = [VanillaBiome::SnowyPlains; 256];
        let names = ["minecraft:snowy_plains"; 256];
        let mut col = test_column(64);
        decorate_chunk_named(9, 0, 0, &mut col, &surface_ys, &biomes, &names, &palette);
        let mut covered = 0;
        for x in 0..16usize {
            for z in 0..16usize {
                if (65..=69).any(|y| col.get_block(x, y, z) == palette.snow_layer) {
                    covered += 1;
                }
            }
        }
        assert_eq!(covered, 256, "snow did not cover the whole snowy chunk");
    }

    #[test]
    fn every_tree_kind_places_logs_and_leaves() {
        let palette = FeaturePalette::default();
        let kinds = [
            TreeKind::Oak,
            TreeKind::FancyOak,
            TreeKind::Birch,
            TreeKind::Spruce,
            TreeKind::DarkOak,
            TreeKind::Acacia,
            TreeKind::Jungle,
            TreeKind::MegaJungle,
            TreeKind::Cherry,
            TreeKind::Mangrove,
            TreeKind::PaleOak,
        ];
        for (i, kind) in kinds.into_iter().enumerate() {
            let mut rng = Xoroshiro128PlusPlus::from_seed(i as i64 + 1);
            let mut col = test_column(64);
            assert!(
                place_tree(&mut col, 8, 65, 8, kind, false, &palette, &mut rng),
                "{kind:?} was not placed"
            );
            let (log, leaves) = tree_blocks(kind, &palette);
            let (mut logs, mut leaf_count) = (0, 0);
            for x in 0..16usize {
                for z in 0..16usize {
                    for y in 64..100 {
                        let block = col.get_block(x, y, z);
                        if block == log {
                            logs += 1;
                        } else if block == leaves {
                            leaf_count += 1;
                        }
                    }
                }
            }
            assert!(logs > 0, "{kind:?} placed no logs");
            assert!(leaf_count > 0, "{kind:?} placed no leaves");
        }
    }

    #[test]
    fn oak_tree_feature_places_trunk_and_canopy_at_seed() {
        let palette = FeaturePalette::default();
        let mut rng = Xoroshiro128PlusPlus::from_seed(42);
        let mut col = test_column(64);
        assert!(place_tree(
            &mut col,
            8,
            65,
            8,
            TreeKind::Oak,
            false,
            &palette,
            &mut rng
        ));
        // Trunk: oak logs stacked directly above the grass at base Y 65.
        assert_eq!(col.get_block(8, 64, 8), palette.grass_block);
        assert_eq!(col.get_block(8, 65, 8), palette.oak_log);
        assert_eq!(col.get_block(8, 66, 8), palette.oak_log);
        // Canopy: oak leaves exist somewhere above the trunk base.
        let leaf_count = (0..16usize)
            .flat_map(|x| (0..16usize).map(move |z| (x, z)))
            .flat_map(|(x, z)| (65..100).map(move |y| (x, y, z)))
            .filter(|&(x, y, z)| col.get_block(x, y, z) == palette.oak_leaves)
            .count();
        assert!(leaf_count > 0, "oak tree placed no leaves");
    }

    #[test]
    fn tree_with_trunk_crossing_chunk_border_is_skipped() {
        let palette = FeaturePalette::default();
        let mut rng = Xoroshiro128PlusPlus::from_seed(11);
        let mut col = test_column(64);
        // Dark oak has a 2x2 trunk; at x = 15 one trunk column would leave the chunk.
        assert!(!place_tree(
            &mut col,
            15,
            65,
            8,
            TreeKind::DarkOak,
            false,
            &palette,
            &mut rng
        ));
        let (log, leaves) = tree_blocks(TreeKind::DarkOak, &palette);
        for x in 0..16usize {
            for z in 0..16usize {
                for y in 64..96 {
                    let block = col.get_block(x, y, z);
                    assert!(
                        block != log && block != leaves,
                        "partial dark oak at ({x}, {y}, {z})"
                    );
                }
            }
        }
    }

    #[test]
    fn wide_trunk_fits_inside_chunk() {
        let palette = FeaturePalette::default();
        let mut rng = Xoroshiro128PlusPlus::from_seed(13);
        let mut col = test_column(64);
        assert!(place_tree(
            &mut col,
            13,
            65,
            8,
            TreeKind::DarkOak,
            false,
            &palette,
            &mut rng
        ));
        assert_eq!(col.get_block(13, 65, 8), palette.dark_oak_log);
        assert_eq!(col.get_block(14, 65, 8), palette.dark_oak_log);
        assert_eq!(col.get_block(13, 65, 9), palette.dark_oak_log);
        assert_eq!(col.get_block(14, 65, 9), palette.dark_oak_log);
    }

    #[test]
    fn oak_trunk_is_surrounded_by_leaves() {
        let palette = FeaturePalette::default();
        let mut rng = Xoroshiro128PlusPlus::from_seed(3);
        let mut col = test_column(64);
        assert!(place_tree(
            &mut col,
            8,
            65,
            8,
            TreeKind::Oak,
            false,
            &palette,
            &mut rng
        ));

        let mut trunk = 0;
        for y in 65..90 {
            if col.get_block(8, y, 8) == palette.oak_log {
                trunk += 1;
            } else {
                break;
            }
        }
        assert!(
            (4..=6).contains(&trunk),
            "unexpected oak trunk height {trunk}"
        );

        let mut ring_leaves = 0;
        for y in 65..90 {
            for (dx, dz) in [(1isize, 0isize), (-1, 0), (0, 1), (0, -1)] {
                let x = (8 + dx) as usize;
                let z = (8 + dz) as usize;
                if col.get_block(x, y, z) == palette.oak_leaves {
                    ring_leaves += 1;
                }
            }
        }
        assert!(ring_leaves > 0, "no leaves around the oak trunk");
    }

    #[test]
    fn named_decorator_matches_coarse_wrapper() {
        let palette = FeaturePalette::default();
        let surface_ys = [64i32; 256];
        let biomes = [VanillaBiome::Forest; 256];
        let mut coarse = test_column(64);
        let mut named = test_column(64);
        decorate_chunk(42, 3, -2, &mut coarse, &surface_ys, &biomes, &palette);
        let biome_names: [&str; 256] = std::array::from_fn(|idx| biomes[idx].biome_name());
        decorate_chunk_named(
            42,
            3,
            -2,
            &mut named,
            &surface_ys,
            &biomes,
            &biome_names,
            &palette,
        );
        for x in 0..16usize {
            for z in 0..16usize {
                for y in MIN_WORLD_Y..320 {
                    assert_eq!(
                        coarse.get_block(x, y, z),
                        named.get_block(x, y, z),
                        "block mismatch at ({x}, {y}, {z})"
                    );
                }
            }
        }
    }

    /// Synthetic provider with the blocks and tags used by the ore fixtures.
    struct OreTestProvider {
        blocks: Vec<BlockRegistryEntry>,
        tags: Vec<TagDefinition>,
        expose_tags: bool,
    }

    impl OreTestProvider {
        fn new(expose_tags: bool) -> Self {
            let entries = [
                ("test:air", 0_u16),
                ("test:stone", 1),
                ("test:deepslate", 2),
                ("test:iron_ore", 3),
                ("test:deepslate_iron_ore", 4),
                ("test:granite", 5),
            ];
            Self {
                blocks: entries
                    .into_iter()
                    .map(|(name, state)| BlockRegistryEntry {
                        block_id: state,
                        name: name.to_owned(),
                        default_state: state,
                        min_state: state,
                        max_state: state,
                    })
                    .collect(),
                tags: vec![
                    TagDefinition {
                        name: "test:stone_ore_replaceables".to_owned(),
                        members: vec!["test:stone".to_owned()],
                    },
                    TagDefinition {
                        name: "test:deepslate_ore_replaceables".to_owned(),
                        members: vec!["test:deepslate".to_owned()],
                    },
                    TagDefinition {
                        name: "test:height_specific_ore_replaceables".to_owned(),
                        members: vec!["test:granite".to_owned()],
                    },
                ],
                expose_tags,
            }
        }
    }

    impl RegistryProvider for OreTestProvider {
        fn metadata(&self) -> VersionMetadata {
            VersionMetadata {
                game_version: "0.0-synthetic".to_owned(),
                protocol_version: 0,
                world_data_version: 0,
                source: "synthetic-unit-test-fixture".to_owned(),
                is_synthetic_fixture: true,
            }
        }

        fn block_by_name(&self, name: &str) -> Option<BlockRegistryEntry> {
            self.blocks.iter().find(|block| block.name == name).cloned()
        }

        fn block_by_state(&self, state: u16) -> Option<BlockRegistryEntry> {
            self.blocks
                .iter()
                .find(|block| (block.min_state..=block.max_state).contains(&state))
                .cloned()
        }

        fn item_by_name(&self, _name: &str) -> Option<i32> {
            None
        }

        fn item_name_by_id(&self, _id: i32) -> Option<&str> {
            None
        }

        fn entity_by_name(&self, _name: &str) -> Option<i32> {
            None
        }

        fn menu_by_name(&self, _name: &str) -> Option<i32> {
            None
        }

        fn block_tags(&self) -> Result<Vec<TagDefinition>, RegistryProviderError> {
            if self.expose_tags {
                Ok(self.tags.clone())
            } else {
                Err(RegistryProviderError::MissingData("no tags".to_owned()))
            }
        }

        fn item_tags(&self) -> Result<Vec<TagDefinition>, RegistryProviderError> {
            Ok(Vec::new())
        }

        fn core_registry_tags(&self) -> Result<Vec<RegistryTagSet>, RegistryProviderError> {
            Ok(Vec::new())
        }
    }

    /// Synthetic pack with one biome, one placed ore feature, and the shape of
    /// the vanilla `ore_iron` configured feature (small).
    fn ore_pack() -> VanillaDatapack {
        let mut pack = VanillaDatapack::fallback();
        pack.biomes.insert(
            "plains".to_owned(),
            BiomeDef {
                temperature: 0.8,
                downfall: 0.4,
                has_precipitation: true,
                features: vec![vec!["minecraft:ore_test_iron".to_owned()]],
                carvers: Vec::new(),
            },
        );
        pack.features.insert(
            "minecraft:ore_test_iron".to_owned(),
            serde_json::json!({
                "type": "minecraft:ore",
                "discard_chance_on_air_exposure": 0.0,
                "size": 9,
                "targets": [
                    {
                        "state": "test:iron_ore",
                        "target": {
                            "predicate_type": "minecraft:any_of",
                            "rules": [
                                {
                                    "predicate_type": "minecraft:all_of",
                                    "rules": [
                                        {
                                            "predicate_type": "minecraft:tag_match",
                                            "tag": "test:height_specific_ore_replaceables"
                                        },
                                        {
                                            "predicate_type": "minecraft:height_match",
                                            "min_inclusive": 0,
                                            "max_inclusive": 64
                                        }
                                    ]
                                },
                                {
                                    "predicate_type": "minecraft:all_of",
                                    "rules": [
                                        {
                                            "predicate_type": "minecraft:not",
                                            "rule": {
                                                "predicate_type": "minecraft:tag_match",
                                                "tag": "test:height_specific_ore_replaceables"
                                            }
                                        },
                                        {
                                            "predicate_type": "minecraft:tag_match",
                                            "tag": "test:stone_ore_replaceables"
                                        }
                                    ]
                                }
                            ]
                        }
                    },
                    {
                        "state": "test:deepslate_iron_ore",
                        "target": {
                            "predicate_type": "minecraft:any_of",
                            "rules": [
                                {
                                    "predicate_type": "minecraft:all_of",
                                    "rules": [
                                        {
                                            "predicate_type": "minecraft:tag_match",
                                            "tag": "test:height_specific_ore_replaceables"
                                        },
                                        {
                                            "predicate_type": "minecraft:height_match",
                                            "min_inclusive": -64,
                                            "max_inclusive": 8
                                        }
                                    ]
                                },
                                {
                                    "predicate_type": "minecraft:all_of",
                                    "rules": [
                                        {
                                            "predicate_type": "minecraft:not",
                                            "rule": {
                                                "predicate_type": "minecraft:tag_match",
                                                "tag": "test:height_specific_ore_replaceables"
                                            }
                                        },
                                        {
                                            "predicate_type": "minecraft:tag_match",
                                            "tag": "test:deepslate_ore_replaceables"
                                        }
                                    ]
                                }
                            ]
                        }
                    }
                ]
            }),
        );
        pack.placed_features.insert(
            "ore_test_iron".to_owned(),
            PlacedFeatureDef {
                feature: serde_json::json!("minecraft:ore_test_iron"),
                placement: vec![
                    serde_json::json!({"type": "minecraft:count", "count": 4}),
                    serde_json::json!({"type": "minecraft:in_square"}),
                    serde_json::json!({
                        "type": "minecraft:height_range",
                        "height": {
                            "type": "minecraft:trapezoid",
                            "min_inclusive": {"absolute": -32},
                            "max_inclusive": {"absolute": 32}
                        }
                    }),
                    serde_json::json!({"type": "minecraft:biome"}),
                ],
            },
        );
        pack
    }

    #[test]
    fn ore_feature_resolves_realistic_json_with_tag_predicates() {
        let provider = OreTestProvider::new(true);
        let set = VanillaFeatureSet::resolve(&ore_pack(), &provider);
        let list = set
            .by_biome
            .get("minecraft:plains")
            .expect("plains feature list");
        assert_eq!(list.len(), 1);
        let resolved = &list[0];
        assert_eq!(resolved.feature.size, 9);
        assert_eq!(resolved.feature.discard_chance_on_air_exposure, 0.0);
        assert_eq!(resolved.feature.targets.len(), 2);
        assert_eq!(resolved.feature.targets[0].state, 3);
        assert_eq!(resolved.feature.targets[1].state, 4);
        assert_eq!(resolved.placement.len(), 4);
        assert!(matches!(
            resolved.placement[0],
            PlacementModifier::Count(IntProvider::Constant(4))
        ));
        assert!(matches!(resolved.placement[1], PlacementModifier::InSquare));
        assert!(matches!(
            resolved.placement[2],
            PlacementModifier::HeightRange(HeightProvider::Trapezoid { .. })
        ));
        assert!(matches!(resolved.placement[3], PlacementModifier::Biome));

        let stone_target = &resolved.feature.targets[0];
        // Plain stone matches at any height; deepslate does not.
        assert!(stone_target.predicate.matches(1, 10));
        assert!(stone_target.predicate.matches(1, 100));
        assert!(!stone_target.predicate.matches(2, 10));
        // Height-specific blocks only match inside the height window.
        assert!(stone_target.predicate.matches(5, 10));
        assert!(!stone_target.predicate.matches(5, 100));
        let deepslate_target = &resolved.feature.targets[1];
        assert!(deepslate_target.predicate.matches(2, -40));
        assert!(!deepslate_target.predicate.matches(1, -40));
    }

    #[test]
    fn scattered_ore_feature_resolves_and_places_blocks() {
        // Large copper/diamond ores use `minecraft:scattered_ore`; dropping
        // them silently disabled the heuristic ore pass for whole chunks.
        let provider = OreTestProvider::new(true);
        let mut pack = ore_pack();
        pack.features.insert(
            "minecraft:ore_test_large".to_owned(),
            serde_json::json!({
                "type": "minecraft:scattered_ore",
                "discard_chance_on_air_exposure": 0.0,
                "size": 16,
                "targets": [
                    {
                        "state": "test:granite",
                        "target": {
                            "predicate_type": "minecraft:tag_match",
                            "tag": "test:stone_ore_replaceables"
                        }
                    }
                ]
            }),
        );
        pack.placed_features.insert(
            "ore_test_large".to_owned(),
            PlacedFeatureDef {
                feature: serde_json::json!("minecraft:ore_test_large"),
                placement: vec![
                    serde_json::json!({"type": "minecraft:count", "count": 1}),
                    serde_json::json!({"type": "minecraft:in_square"}),
                    serde_json::json!({
                        "type": "minecraft:height_range",
                        "height": {
                            "type": "minecraft:uniform",
                            "min_inclusive": {"absolute": 0},
                            "max_inclusive": {"absolute": 64}
                        }
                    }),
                    serde_json::json!({"type": "minecraft:biome"}),
                ],
            },
        );
        pack.biomes
            .get_mut("plains")
            .expect("plains biome")
            .features[0]
            .push("minecraft:ore_test_large".to_owned());

        let set = VanillaFeatureSet::resolve(&pack, &provider);
        let list = set
            .by_biome
            .get("minecraft:plains")
            .expect("plains feature list");
        assert_eq!(list.len(), 2, "scattered_ore must not be dropped");
        let scattered = &list[1];
        assert_eq!(scattered.feature.size, 16);
        assert_eq!(scattered.feature.targets.len(), 1);
        assert_eq!(scattered.feature.targets[0].state, 5);
        assert!(scattered.feature.targets[0].predicate.matches(1, 10));

        let mut col = ore_column();
        place_ore_features(3, 0, 0, &mut col, &["minecraft:plains"; 256], &set);
        let mut placed = 0;
        for x in 0..16usize {
            for z in 0..16usize {
                for y in MIN_WORLD_Y..MAX_FEATURE_Y {
                    if col.get_block(x, y, z) == 5 {
                        placed += 1;
                    }
                }
            }
        }
        assert!(placed > 0, "scattered_ore placed no blocks");
    }

    #[test]
    fn placement_modifiers_parse_uniform_height_rarity_and_filter() {
        let provider = OreTestProvider::new(true);
        let mut pack = ore_pack();
        pack.placed_features.insert(
            "ore_test_iron".to_owned(),
            PlacedFeatureDef {
                feature: serde_json::json!("minecraft:ore_test_iron"),
                placement: vec![
                    serde_json::json!({
                        "type": "minecraft:count",
                        "count": {"type": "minecraft:uniform", "min_inclusive": 2, "max_inclusive": 6}
                    }),
                    serde_json::json!({"type": "minecraft:in_square"}),
                    serde_json::json!({
                        "type": "minecraft:height_range",
                        "height": {
                            "type": "minecraft:uniform",
                            "min_inclusive": {"above_bottom": 0},
                            "max_inclusive": {"below_top": 0}
                        }
                    }),
                    serde_json::json!({"type": "minecraft:rarity_filter", "chance": 6}),
                    serde_json::json!({
                        "type": "minecraft:block_predicate_filter",
                        "predicate": {
                            "predicate_type": "minecraft:tag_match",
                            "tag": "test:stone_ore_replaceables"
                        }
                    }),
                ],
            },
        );
        let set = VanillaFeatureSet::resolve(&pack, &provider);
        let resolved = &set.by_biome["minecraft:plains"][0];
        assert_eq!(resolved.placement.len(), 5);
        assert_eq!(
            resolved.placement[0],
            PlacementModifier::Count(IntProvider::Uniform {
                min_inclusive: 2,
                max_inclusive: 6,
            })
        );
        assert_eq!(
            resolved.placement[2],
            PlacementModifier::HeightRange(HeightProvider::Uniform {
                min_inclusive: VerticalAnchor::AboveBottom(0),
                max_inclusive: VerticalAnchor::BelowTop(0),
            })
        );
        assert_eq!(resolved.placement[3], PlacementModifier::RarityFilter(6));
        assert!(matches!(
            resolved.placement[4],
            PlacementModifier::BlockPredicateFilter(_)
        ));
        assert_eq!(VerticalAnchor::AboveBottom(0).resolve(), MIN_WORLD_Y);
        assert_eq!(VerticalAnchor::BelowTop(0).resolve(), MAX_FEATURE_Y - 1);
    }

    #[test]
    fn unsupported_placement_modifier_skips_feature() {
        let provider = OreTestProvider::new(true);
        let mut pack = ore_pack();
        pack.placed_features
            .get_mut("ore_test_iron")
            .unwrap()
            .placement
            .push(serde_json::json!({"type": "minecraft:unknown_modifier"}));
        assert!(VanillaFeatureSet::resolve(&pack, &provider).is_empty());
    }

    #[test]
    fn unresolved_placed_features_are_quarantined_not_silently_skipped() {
        let provider = OreTestProvider::new(true);
        let mut pack = ore_pack();
        pack.biomes.get_mut("plains").unwrap().features.push(vec![
            "minecraft:tree_test".to_owned(),
            "minecraft:unknown_test".to_owned(),
            "minecraft:missing_test".to_owned(),
        ]);
        pack.placed_features.insert(
            "tree_test".to_owned(),
            PlacedFeatureDef {
                feature: serde_json::json!({"type": "minecraft:tree", "config": {}}),
                placement: Vec::new(),
            },
        );
        pack.placed_features.insert(
            "unknown_test".to_owned(),
            PlacedFeatureDef {
                feature: serde_json::json!({"type": "minecraft:unknown", "config": {}}),
                placement: Vec::new(),
            },
        );
        let set = VanillaFeatureSet::resolve(&pack, &provider);
        assert!(
            set.accounts_for_every_reference(),
            "every reference must be a resolved ore or explicitly quarantined"
        );
        assert_eq!(set.total_references, 4);
        assert_eq!(set.quarantined_len(), 3);
        let quarantined = set.quarantined_feature_ids();
        assert!(quarantined.contains("minecraft:tree_test"));
        assert!(quarantined.contains("minecraft:unknown_test"));
        assert!(
            quarantined
                .iter()
                .any(|id| id.contains("missing_test") && id.contains("missing placed feature"))
        );
        assert!(!set.is_empty(), "the ore in the same biome still resolves");
        // Quarantine is per biome and deterministic across resolutions.
        assert_eq!(set, VanillaFeatureSet::resolve(&pack, &provider));
    }

    #[test]
    fn feature_set_is_empty_without_block_tags_so_heuristic_ores_stay() {
        let provider = OreTestProvider::new(false);
        assert!(VanillaFeatureSet::resolve(&ore_pack(), &provider).is_empty());
    }

    #[test]
    fn covers_biome_reports_only_resolved_biomes() {
        let set = VanillaFeatureSet {
            by_biome: BTreeMap::from([("minecraft:plains".to_owned(), Vec::new())]),
            quarantined_by_biome: BTreeMap::from([(
                "minecraft:desert".to_owned(),
                vec!["minecraft:tree_test".to_owned()],
            )]),
            total_references: 2,
        };
        assert!(set.covers_biome("minecraft:plains"));
        // A biome with only quarantined references keeps the heuristic pass.
        assert!(!set.covers_biome("minecraft:desert"));
        assert!(!set.covers_biome("minecraft:ocean"));
    }

    #[test]
    fn feature_set_falls_back_to_datapack_tags_with_nested_references() {
        // The provider exposes no tags, so the datapack `tags/block` JSON is used.
        let provider = OreTestProvider::new(false);
        let mut pack = ore_pack();
        pack.block_tags.insert(
            "test:stone_ore_replaceables".to_owned(),
            vec!["#test:stone_like".to_owned(), "#test:cycle_a".to_owned()],
        );
        pack.block_tags
            .insert("test:stone_like".to_owned(), vec!["test:stone".to_owned()]);
        pack.block_tags.insert(
            "test:deepslate_ore_replaceables".to_owned(),
            vec!["test:deepslate".to_owned()],
        );
        pack.block_tags.insert(
            "test:height_specific_ore_replaceables".to_owned(),
            vec!["test:granite".to_owned()],
        );
        // A reference cycle must terminate instead of recursing forever.
        pack.block_tags
            .insert("test:cycle_a".to_owned(), vec!["#test:cycle_b".to_owned()]);
        pack.block_tags
            .insert("test:cycle_b".to_owned(), vec!["#test:cycle_a".to_owned()]);

        let set = VanillaFeatureSet::resolve(&pack, &provider);
        let resolved = &set.by_biome["minecraft:plains"][0];
        let stone_target = &resolved.feature.targets[0];
        assert!(stone_target.predicate.matches(1, 10));
        assert!(!stone_target.predicate.matches(2, 10));
    }

    #[test]
    fn feature_set_is_empty_when_pack_has_no_features() {
        let provider = OreTestProvider::new(true);
        assert!(VanillaFeatureSet::resolve(&VanillaDatapack::fallback(), &provider).is_empty());
    }

    /// Column with deepslate below Y=0 and stone up to Y=64, air above.
    fn ore_column() -> ChunkColumn {
        let mut col =
            ChunkColumn::from_sections(vec![ChunkSection::Uniform(0); OVERWORLD_SECTIONS]);
        for x in 0..16usize {
            for z in 0..16usize {
                for y in MIN_WORLD_Y..0 {
                    col.set_block(x, y, z, 2);
                }
                for y in 0..64 {
                    col.set_block(x, y, z, 1);
                }
            }
        }
        col
    }

    #[test]
    fn place_ore_features_is_deterministic_and_respects_ore_predicates() {
        let provider = OreTestProvider::new(true);
        let set = VanillaFeatureSet::resolve(&ore_pack(), &provider);
        assert!(!set.is_empty());
        let biome_names = ["minecraft:plains"; 256];
        let mut first = ore_column();
        let mut second = ore_column();
        place_ore_features(42, 1, -2, &mut first, &biome_names, &set);
        place_ore_features(42, 1, -2, &mut second, &biome_names, &set);
        let mut placed = 0;
        for x in 0..16usize {
            for z in 0..16usize {
                for y in MIN_WORLD_Y..MAX_FEATURE_Y {
                    let state = first.get_block(x, y, z);
                    assert_eq!(
                        state,
                        second.get_block(x, y, z),
                        "non-deterministic at ({x}, {y}, {z})"
                    );
                    match state {
                        3 => {
                            assert!(
                                (0..=64).contains(&y),
                                "iron ore outside the stone layer at Y={y}"
                            );
                            placed += 1;
                        }
                        4 => {
                            assert!(y < 0, "deepslate iron ore above the deepslate layer");
                            placed += 1;
                        }
                        _ => {}
                    }
                }
            }
        }
        assert!(placed > 0, "no ore was placed");
    }

    #[test]
    fn filled_ore_blob_places_more_blocks_than_its_step_count() {
        // `minecraft:ore` (not scattered) fills the ellipsoid cross-section at
        // every step: a size-64 blob places well over 64 blocks when the
        // whole volume is replaceable stone. Measured vanilla size-64 blobs
        // place ~170 blocks each.
        let ore = OreFeature {
            size: 64,
            discard_chance_on_air_exposure: 0.0,
            targets: vec![OreTarget {
                state: 3,
                predicate: BlockPredicate::TagMatch {
                    tag: "test:stone".to_owned(),
                    states: vec![1],
                },
            }],
            scattered: false,
        };
        let mut col = ore_column();
        let mut rng = Xoroshiro128PlusPlus::from_seed(5);
        place_ore_blob(&mut col, &mut rng, &ore, 8, 10, 8);
        let placed = count_states(&col, &[3]);
        assert!(
            placed > 64,
            "filled size-64 blob placed only {placed} blocks"
        );
        assert!(
            placed < 400,
            "filled size-64 blob overfilled at {placed} blocks"
        );
    }

    #[test]
    fn place_ore_features_skips_blocks_that_match_no_target() {
        let provider = OreTestProvider::new(true);
        let set = VanillaFeatureSet::resolve(&ore_pack(), &provider);
        let mut col =
            ChunkColumn::from_sections(vec![ChunkSection::Uniform(0); OVERWORLD_SECTIONS]);
        place_ore_features(7, 0, 0, &mut col, &["minecraft:plains"; 256], &set);
        for x in 0..16usize {
            for z in 0..16usize {
                for y in MIN_WORLD_Y..MAX_FEATURE_Y {
                    assert_eq!(
                        col.get_block(x, y, z),
                        0,
                        "air was replaced at ({x}, {y}, {z})"
                    );
                }
            }
        }
    }

    #[test]
    fn place_ore_features_with_empty_set_leaves_column_unchanged() {
        let mut col = ore_column();
        place_ore_features(
            1,
            0,
            0,
            &mut col,
            &["minecraft:plains"; 256],
            &VanillaFeatureSet::default(),
        );
        for x in 0..16usize {
            for z in 0..16usize {
                for y in MIN_WORLD_Y..64 {
                    let expected = if y < 0 { 2 } else { 1 };
                    assert_eq!(col.get_block(x, y, z), expected);
                }
            }
        }
    }

    /// Column with grass at Y=64 and three water blocks above it.
    fn water_column() -> ChunkColumn {
        let palette = FeaturePalette::default();
        let mut col = test_column(64);
        for x in 0..16 {
            for z in 0..16 {
                for y in 65..=67 {
                    col.set_block(x, y, z, palette.water);
                }
            }
        }
        col
    }

    #[test]
    fn heightmap_placement_distinguishes_world_surface_from_ocean_floor() {
        let palette = FeaturePalette::default();
        let col = water_column();
        let fluids = vec![palette.water];
        let mut rng = Xoroshiro128PlusPlus::from_seed(1);
        let surface = run_placement(
            &col,
            &mut rng,
            &[PlacementModifier::Heightmap {
                kind: HeightmapKind::WorldSurfaceWg,
                fluids: fluids.clone(),
            }],
        );
        // The highest non-air block is the water at Y=67, so the first air is Y=68.
        assert_eq!(surface, vec![(0, 68, 0)]);
        let floor = run_placement(
            &col,
            &mut rng,
            &[PlacementModifier::Heightmap {
                kind: HeightmapKind::OceanFloorWg,
                fluids,
            }],
        );
        // Water is a fluid, so the ocean floor is one above the grass at Y=64.
        assert_eq!(floor, vec![(0, 65, 0)]);
        // Without fluid states both heightmaps agree.
        let floor_without_fluids = run_placement(
            &col,
            &mut rng,
            &[PlacementModifier::Heightmap {
                kind: HeightmapKind::OceanFloorWg,
                fluids: Vec::new(),
            }],
        );
        assert_eq!(floor_without_fluids, vec![(0, 68, 0)]);
    }

    #[test]
    fn heightmap_names_parse_and_motion_blocking_is_unsupported() {
        for name in [
            "WORLD_SURFACE_WG",
            "OCEAN_FLOOR_WG",
            "MOTION_BLOCKING",
            "MOTION_BLOCKING_NO_LEAVES",
            "WORLD_SURFACE",
            "OCEAN_FLOOR",
        ] {
            assert!(HeightmapKind::parse(name).is_some(), "{name} did not parse");
        }
        assert!(HeightmapKind::parse("SUPERFLAT").is_none());
        assert!(HeightmapKind::WorldSurfaceWg.is_supported());
        assert!(HeightmapKind::OceanFloorWg.is_supported());
        assert!(!HeightmapKind::MotionBlocking.is_supported());
        assert!(!HeightmapKind::MotionBlockingNoLeaves.is_supported());
    }

    #[test]
    fn heightmap_modifier_resolves_kind_and_fluids() {
        let provider = OreTestProvider::new(true);
        let mut pack = ore_pack();
        pack.placed_features
            .get_mut("ore_test_iron")
            .expect("ore placed feature")
            .placement
            .push(serde_json::json!({
                "type": "minecraft:heightmap",
                "heightmap": "OCEAN_FLOOR_WG"
            }));
        let set = VanillaFeatureSet::resolve(&pack, &provider);
        let resolved = &set.by_biome["minecraft:plains"][0];
        assert!(matches!(
            resolved.placement.last(),
            Some(PlacementModifier::Heightmap {
                kind: HeightmapKind::OceanFloorWg,
                ..
            })
        ));
    }

    #[test]
    fn unsupported_heightmap_type_places_nothing() {
        let provider = OreTestProvider::new(true);
        let mut pack = ore_pack();
        pack.placed_features
            .get_mut("ore_test_iron")
            .expect("ore placed feature")
            .placement
            .push(serde_json::json!({
                "type": "minecraft:heightmap",
                "heightmap": "MOTION_BLOCKING"
            }));
        let set = VanillaFeatureSet::resolve(&pack, &provider);
        assert!(!set.is_empty(), "the feature still resolves");
        let mut col = ore_column();
        place_ore_features(5, 0, 0, &mut col, &["minecraft:plains"; 256], &set);
        for x in 0..16usize {
            for z in 0..16usize {
                for y in MIN_WORLD_Y..MAX_FEATURE_Y {
                    let state = col.get_block(x, y, z);
                    assert!(
                        state != 3 && state != 4,
                        "unsupported heightmap still placed ore at ({x}, {y}, {z})"
                    );
                }
            }
        }
    }

    #[test]
    fn unknown_heightmap_type_skips_feature() {
        let provider = OreTestProvider::new(true);
        let mut pack = ore_pack();
        pack.placed_features
            .get_mut("ore_test_iron")
            .expect("ore placed feature")
            .placement
            .push(serde_json::json!({
                "type": "minecraft:heightmap",
                "heightmap": "SUPERFLAT"
            }));
        assert!(VanillaFeatureSet::resolve(&pack, &provider).is_empty());
    }
}
