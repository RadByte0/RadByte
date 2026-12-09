//! Vanilla Overworld vegetation (`PlacedFeature`), data-driven ore, and cave-biome decoration pipeline.

use std::collections::BTreeMap;

use rad_core::registry_provider::RegistryProvider;
use serde_json::Value;

use super::biome::VanillaBiome;
use super::datapack::{BlockStateRef, PlacedFeatureDef, VanillaDatapack};
use super::random::Xoroshiro128PlusPlus;
use crate::world::anvil::{ChunkColumn, MIN_WORLD_Y};

/// Exclusive upper bound for placeable feature blocks (matching the world height).
const MAX_FEATURE_Y: i32 = 320;

/// Ordinal of the `underground_ores` decoration step in vanilla generation order.
const ORE_STEP: u32 = 6;

/// Block-state palette used by the vegetation decorators.
#[derive(Debug, Clone, Copy)]
pub struct FeaturePalette {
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
    /// Generic flower state ID.
    pub flower: u16,
    /// Cactus state ID.
    pub cactus: u16,
    /// Sugar cane state ID.
    pub sugar_cane: u16,
    /// Kelp state ID.
    pub kelp: u16,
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
}

impl FeaturePalette {
    /// Builds the decoration palette from the resolved worldgen palette.
    #[must_use]
    pub fn from_worldgen(pal: &crate::world::worldgen::WorldgenPalette) -> Self {
        Self {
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
            flower: pal.poppy,
            cactus: pal.cactus,
            sugar_cane: pal.sugar_cane,
            kelp: pal.kelp,
            moss_block: pal.moss_block,
            pointed_dripstone: pal.pointed_dripstone,
            sculk: pal.sculk,
            dirt: pal.dirt,
            grass_block: pal.grass_block,
            water: pal.water,
        }
    }
}

impl Default for FeaturePalette {
    fn default() -> Self {
        Self {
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
            flower: 26,
            cactus: 27,
            sugar_cane: 28,
            kelp: 29,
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
        "forest" | "flower_forest" => FOREST_TREES,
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
        _ => &[],
    }
}

/// Density rejection bound for a biome: one in every `bound` attempts plants a
/// tree (`1` always plants). [`decorate_chunk_named`] makes three attempts per
/// chunk, so `bound` divided by three is the expected tree count per chunk.
fn tree_density_bound(name: &str) -> u32 {
    let bare = name.strip_prefix("minecraft:").unwrap_or(name);
    match bare {
        "plains" | "sunflower_plains" | "meadow" | "swamp" => 12,
        "savanna" | "savanna_plateau" => 5,
        "windswept_hills" | "windswept_gravelly_hills" | "stony_shore" => 8,
        // Vanilla `trees_snowy` is a weighted count of {0: 9, 1: 1}, i.e. ~0.1
        // trees per chunk: 3 attempts / 30 = 0.1.
        "snowy_plains" | "ice_spikes" => 30,
        _ => 1,
    }
}

/// Picks a tree species for the biome resource `name`, honouring per-biome density.
fn tree_for_biome_name(name: &str, rng: &mut Xoroshiro128PlusPlus) -> Option<TreeKind> {
    let candidates = tree_candidates_for_biome(name);
    if candidates.is_empty() {
        return None;
    }
    if rng.next_int_bounded(tree_density_bound(name)) != 0 {
        return None;
    }
    Some(candidates[rng.next_int_bounded(candidates.len() as u32) as usize])
}

fn set_if_in_chunk(col: &mut ChunkColumn, lx: isize, wy: i32, lz: isize, block: u16) {
    if (0..16).contains(&lx) && (0..16).contains(&lz) && (MIN_WORLD_Y..MAX_FEATURE_Y).contains(&wy)
    {
        col.set_block(lx as usize, wy, lz as usize, block);
    }
}

/// Places one rounded leaf layer, trimming the corners of the square.
fn place_leaf_disc(
    col: &mut ChunkColumn,
    cx: isize,
    y: i32,
    cz: isize,
    radius: isize,
    leaves: u16,
) {
    for dx in -radius..=radius {
        for dz in -radius..=radius {
            if dx.abs() == radius && dz.abs() == radius {
                continue;
            }
            set_if_in_chunk(col, cx + dx, y, cz + dz, leaves);
        }
    }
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
fn tree_height(kind: TreeKind, rng: &mut Xoroshiro128PlusPlus) -> i32 {
    match kind {
        TreeKind::Oak => 4 + rng.next_int_bounded(3) as i32,
        TreeKind::FancyOak => 6 + rng.next_int_bounded(3) as i32,
        TreeKind::Birch => 5 + rng.next_int_bounded(3) as i32,
        TreeKind::Spruce => 6 + rng.next_int_bounded(4) as i32,
        TreeKind::DarkOak => 5 + rng.next_int_bounded(3) as i32,
        TreeKind::Acacia => 5 + rng.next_int_bounded(3) as i32,
        TreeKind::Jungle => 8 + rng.next_int_bounded(5) as i32,
        TreeKind::MegaJungle => 10 + rng.next_int_bounded(5) as i32,
        TreeKind::Cherry => 6 + rng.next_int_bounded(3) as i32,
        TreeKind::Mangrove => 5 + rng.next_int_bounded(3) as i32,
        TreeKind::PaleOak => 6 + rng.next_int_bounded(3) as i32,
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

/// Places the species-specific canopy around the top of the trunk.
fn place_canopy(
    col: &mut ChunkColumn,
    kind: TreeKind,
    top_x: isize,
    top_y: i32,
    top_z: isize,
    height: i32,
    leaves: u16,
) {
    match kind {
        TreeKind::Oak => {
            place_leaf_disc(col, top_x, top_y - 2, top_z, 2, leaves);
            place_leaf_disc(col, top_x, top_y - 1, top_z, 2, leaves);
            place_leaf_disc(col, top_x, top_y, top_z, 1, leaves);
            set_if_in_chunk(col, top_x, top_y + 1, top_z, leaves);
        }
        TreeKind::FancyOak => {
            place_leaf_disc(col, top_x, top_y - 3, top_z, 1, leaves);
            place_leaf_disc(col, top_x, top_y - 2, top_z, 2, leaves);
            place_leaf_disc(col, top_x, top_y - 1, top_z, 3, leaves);
            place_leaf_disc(col, top_x, top_y, top_z, 2, leaves);
            place_leaf_disc(col, top_x, top_y + 1, top_z, 1, leaves);
        }
        TreeKind::Birch => {
            place_leaf_disc(col, top_x, top_y - 2, top_z, 1, leaves);
            place_leaf_disc(col, top_x, top_y - 1, top_z, 1, leaves);
            place_leaf_disc(col, top_x, top_y, top_z, 1, leaves);
            set_if_in_chunk(col, top_x, top_y + 1, top_z, leaves);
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
                place_leaf_disc(col, top_x, base_y + dy, top_z, radius, leaves);
            }
            set_if_in_chunk(col, top_x, top_y + 1, top_z, leaves);
        }
        TreeKind::Jungle => {
            place_leaf_disc(col, top_x, top_y - 3, top_z, 1, leaves);
            place_leaf_disc(col, top_x, top_y - 2, top_z, 2, leaves);
            place_leaf_disc(col, top_x, top_y - 1, top_z, 2, leaves);
            place_leaf_disc(col, top_x, top_y, top_z, 1, leaves);
            set_if_in_chunk(col, top_x, top_y + 1, top_z, leaves);
        }
        TreeKind::MegaJungle => {
            place_leaf_disc(col, top_x, top_y - 4, top_z, 2, leaves);
            place_leaf_disc(col, top_x, top_y - 3, top_z, 3, leaves);
            place_leaf_disc(col, top_x, top_y - 2, top_z, 3, leaves);
            place_leaf_disc(col, top_x, top_y - 1, top_z, 2, leaves);
            place_leaf_disc(col, top_x, top_y, top_z, 1, leaves);
        }
        TreeKind::Acacia => {
            // Flat, wide umbrella canopy above the slanted trunk.
            place_leaf_disc(col, top_x, top_y - 1, top_z, 2, leaves);
            place_leaf_disc(col, top_x, top_y, top_z, 2, leaves);
            place_leaf_disc(col, top_x, top_y + 1, top_z, 1, leaves);
        }
        TreeKind::DarkOak => {
            place_leaf_disc(col, top_x, top_y - 2, top_z, 2, leaves);
            place_leaf_disc(col, top_x, top_y - 1, top_z, 3, leaves);
            place_leaf_disc(col, top_x, top_y, top_z, 2, leaves);
            place_leaf_disc(col, top_x, top_y + 1, top_z, 1, leaves);
        }
        TreeKind::Cherry => {
            place_leaf_disc(col, top_x, top_y - 2, top_z, 2, leaves);
            place_leaf_disc(col, top_x, top_y - 1, top_z, 3, leaves);
            place_leaf_disc(col, top_x, top_y, top_z, 2, leaves);
            place_leaf_disc(col, top_x, top_y + 1, top_z, 1, leaves);
            // Drooping edges give the cherry its rounded silhouette.
            for (dx, dz) in [(2isize, 0isize), (-2, 0), (0, 2), (0, -2)] {
                set_if_in_chunk(col, top_x + dx, top_y - 2, top_z + dz, leaves);
            }
        }
        TreeKind::Mangrove => {
            place_leaf_disc(col, top_x, top_y - 1, top_z, 2, leaves);
            place_leaf_disc(col, top_x, top_y, top_z, 2, leaves);
            place_leaf_disc(col, top_x, top_y + 1, top_z, 1, leaves);
        }
        TreeKind::PaleOak => {
            place_leaf_disc(col, top_x, top_y - 2, top_z, 2, leaves);
            place_leaf_disc(col, top_x, top_y - 1, top_z, 2, leaves);
            place_leaf_disc(col, top_x, top_y, top_z, 1, leaves);
            // Hanging pale leaves below the canopy rim.
            for (dx, dz) in [(2isize, 0isize), (-2, 0), (0, 2), (0, -2)] {
                set_if_in_chunk(col, top_x + dx, top_y - 2, top_z + dz, leaves);
                set_if_in_chunk(col, top_x + dx, top_y - 3, top_z + dz, leaves);
            }
        }
    }
}

/// Plants one tree, returning `false` when the site is unsuitable or the trunk
/// would leave the chunk.
///
/// The whole trunk (and mangrove root cluster) must lie inside the chunk: a
/// trunk is never clipped, so no isolated border logs are produced. The canopy
/// may be clipped by the chunk edge.
fn place_tree(
    col: &mut ChunkColumn,
    lx: isize,
    base_y: i32,
    lz: isize,
    kind: TreeKind,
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
    place_canopy(col, kind, top_x, top_y, lz, height, leaves);
    for &(dx, dy, dz) in &cells {
        set_if_in_chunk(col, lx + dx, base_y + dy, lz + dz, log);
    }
    true
}

/// Decorates `col` using the real biome resource name per column for tree species.
///
/// `surface_ys`, `biomes`, and `biome_names` are all indexed by `lx * 16 + lz`.
#[allow(clippy::too_many_arguments)]
pub fn decorate_chunk_named(
    seed: i64,
    cx: i32,
    cz: i32,
    col: &mut ChunkColumn,
    surface_ys: &[i32; 256],
    biomes: &[VanillaBiome; 256],
    biome_names: &[&str; 256],
    palette: &FeaturePalette,
) {
    let deco_seed = set_decoration_seed(seed, cx, cz);
    let mut tree_rng = set_feature_seed(deco_seed, 0, 9);
    let mut flora_rng = set_feature_seed(deco_seed, 1, 9);

    for _ in 0..3 {
        let lx = 2 + tree_rng.next_int_bounded(12) as usize;
        let lz = 2 + tree_rng.next_int_bounded(12) as usize;
        let idx = lx * 16 + lz;
        let sy = surface_ys[idx];
        if sy > super::SEA_LEVEL
            && sy < 260
            && let Some(kind) = tree_for_biome_name(biome_names[idx], &mut tree_rng)
        {
            place_tree(
                col,
                lx as isize,
                sy + 1,
                lz as isize,
                kind,
                palette,
                &mut tree_rng,
            );
        }
    }

    for lx in 0..16 {
        for lz in 0..16 {
            let idx = lx * 16 + lz;
            let sy = surface_ys[idx];
            if sy > super::SEA_LEVEL && sy < 300 {
                let roll = flora_rng.next_int_bounded(24);
                match biomes[idx] {
                    VanillaBiome::Desert => {
                        if roll == 0 && (lx + lz) % 3 == 0 {
                            set_if_in_chunk(col, lx as isize, sy + 1, lz as isize, palette.cactus);
                        }
                    }
                    VanillaBiome::Plains | VanillaBiome::Forest => {
                        if roll < 3 {
                            set_if_in_chunk(
                                col,
                                lx as isize,
                                sy + 1,
                                lz as isize,
                                palette.short_grass,
                            );
                        } else if roll == 4 {
                            set_if_in_chunk(col, lx as isize, sy + 1, lz as isize, palette.flower);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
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
    /// Samples a value from `rng`.
    #[must_use]
    pub fn sample(&self, rng: &mut Xoroshiro128PlusPlus) -> i32 {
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
                    min_inclusive + rng.next_int_bounded(span.saturating_add(1)) as i32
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
    /// Samples a Y from `rng`.
    #[must_use]
    pub fn sample(&self, rng: &mut Xoroshiro128PlusPlus) -> i32 {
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
        match self {
            Self::Trapezoid { .. } => {
                let a = rng.next_int_bounded(span.saturating_add(1)) as i32;
                let b = rng.next_int_bounded(span.saturating_add(1)) as i32;
                min + (a + b) / 2
            }
            _ => min + rng.next_int_bounded(span.saturating_add(1)) as i32,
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
}

impl VanillaFeatureSet {
    /// Resolves the biome feature lists of `pack` against `provider`.
    ///
    /// Only `minecraft:ore` and `minecraft:scattered_ore` configured features
    /// are resolved for now; every other placed feature stays on the heuristic
    /// path. Block tags come from
    /// the provider when it exposes any, otherwise from the datapack's
    /// `tags/block` JSON. Returns an empty set when neither source has tags or
    /// the pack has no biome feature lists, so the heuristic ore decoration
    /// stays active.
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
        if raw_tags.is_empty() {
            return Self::default();
        }
        let tags = resolve_block_tags(&raw_tags, provider);
        if tags.is_empty() {
            return Self::default();
        }
        let mut by_biome = BTreeMap::new();
        for (name, biome) in &pack.biomes {
            let mut resolved = Vec::new();
            for step in &biome.features {
                for reference in step {
                    let Some(placed) = lookup_placed_feature(pack, reference) else {
                        continue;
                    };
                    if let Some(feature) = resolve_placed_feature(pack, placed, &tags, provider) {
                        resolved.push(feature);
                    }
                }
            }
            if !resolved.is_empty() {
                by_biome.insert(resource_name(name), resolved);
            }
        }
        Self { by_biome }
    }

    /// Whether no biome has a resolved ore feature.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_biome.is_empty()
    }

    /// Number of biomes with at least one resolved ore feature.
    #[must_use]
    pub fn len(&self) -> usize {
        self.by_biome.len()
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
    if !matches!(
        bare_name(json.get("type")?.as_str()?),
        "ore" | "scattered_ore"
    ) {
        return None;
    }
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
        _ => None,
    }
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
    // Positions start at the chunk origin `(0, 0, 0)` and are transformed in place.
    let mut positions = vec![(0_i32, 0_i32, 0_i32)];
    for modifier in &resolved.placement {
        match modifier {
            PlacementModifier::Count(count) => {
                let total = count.sample(rng).max(0) as usize;
                let mut expanded = Vec::with_capacity(positions.len().saturating_mul(total));
                for _ in 0..total {
                    expanded.extend_from_slice(&positions);
                }
                positions = expanded;
            }
            PlacementModifier::InSquare => {
                for position in &mut positions {
                    position.0 += rng.next_int_bounded(16) as i32;
                    position.2 += rng.next_int_bounded(16) as i32;
                }
            }
            PlacementModifier::HeightRange(height) => {
                for position in &mut positions {
                    position.1 = height.sample(rng);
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
        }
        if positions.is_empty() {
            break;
        }
    }
    for (x, y, z) in positions {
        place_ore_blob(col, rng, &resolved.feature, x, y, z);
    }
}

/// Places one `minecraft:ore` blob at `(ox, oy, oz)` chunk-local coordinates.
///
/// The blob follows a line lerped between two random endpoints with a
/// size-dependent jitter per step, so exactly `size` blocks are attempted.
/// This approximates the vanilla ellipsoid walk; exact shape parity is a later
/// refinement. Air exposure is detected against block state `0` (`minecraft:air`
/// in the resolved registry) and spends `discard_chance_on_air_exposure`.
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
    let size = ore.size;
    let angle = rng.next_float() * std::f32::consts::PI;
    let (sin, cos) = angle.sin_cos();
    let spread = size as f32 / 8.0;
    let start = (
        ox as f32 + sin * spread,
        oy as f32 + rng.next_int_bounded(3) as f32 - 1.0,
        oz as f32 + cos * spread,
    );
    let end = (
        ox as f32 - sin * spread,
        oy as f32 + rng.next_int_bounded(3) as f32 - 1.0,
        oz as f32 - cos * spread,
    );
    for step in 0..size {
        let t = (step as f32 + 0.5) / size as f32;
        let center_x = start.0 + (end.0 - start.0) * t;
        let center_y = start.1 + (end.1 - start.1) * t;
        let center_z = start.2 + (end.2 - start.2) * t;
        let radius = ((std::f32::consts::PI * t).sin() + 1.0) * 0.5 * (size as f32 / 16.0) + 0.5;
        let r = radius.ceil() as i32;
        let bound = (2 * r + 1) as u32;
        let x = center_x.round() as i32 + rng.next_int_bounded(bound) as i32 - r;
        let y = center_y.round() as i32 + rng.next_int_bounded(bound) as i32 - r;
        let z = center_z.round() as i32 + rng.next_int_bounded(bound) as i32 - r;
        if !(0..16).contains(&x)
            || !(0..16).contains(&z)
            || !(MIN_WORLD_Y..MAX_FEATURE_Y).contains(&y)
        {
            continue;
        }
        let (ux, uz) = (x as usize, z as usize);
        let current = col.get_block(ux, y, uz);
        let Some(state) = ore.target_state(current, y) else {
            continue;
        };
        if ore.discard_chance_on_air_exposure > 0.0
            && air_exposed(col, x, y, z)
            && rng.next_float() < ore.discard_chance_on_air_exposure
        {
            continue;
        }
        col.set_block(ux, y, uz, state);
    }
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
    use crate::world::OVERWORLD_SECTIONS;
    use crate::world::anvil::ChunkSection;
    use crate::world::vanilla::datapack::BiomeDef;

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
                if let Some(kind) = tree_for_biome_name(name, &mut rng) {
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
    fn snowy_biomes_plant_about_one_tree_per_ten_chunks() {
        // `trees_snowy` is a weighted count of {0: 9, 1: 1}: the three attempts
        // per chunk must average ~0.1 planted trees, not one per attempt.
        const ATTEMPTS: u32 = 30_000;
        for name in ["minecraft:snowy_plains", "minecraft:ice_spikes"] {
            let mut rng = Xoroshiro128PlusPlus::from_seed(29);
            let mut planted = 0_u32;
            for _ in 0..ATTEMPTS {
                if tree_for_biome_name(name, &mut rng).is_some() {
                    planted += 1;
                }
            }
            let expected = ATTEMPTS / tree_density_bound(name);
            // Generous (several sigma) band around the binomial mean; it still
            // rejects the previous one-tree-per-attempt behaviour by far.
            let tolerance = expected / 5 + 90;
            assert!(
                planted.abs_diff(expected) <= tolerance,
                "{name} planted {planted} trees in {ATTEMPTS} attempts, expected ~{expected}"
            );
        }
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
                place_tree(&mut col, 8, 65, 8, kind, &palette, &mut rng),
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
    fn feature_set_is_empty_without_block_tags_so_heuristic_ores_stay() {
        let provider = OreTestProvider::new(false);
        assert!(VanillaFeatureSet::resolve(&ore_pack(), &provider).is_empty());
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
}
