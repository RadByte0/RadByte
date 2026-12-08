//! Vanilla Overworld vegetation (`PlacedFeature`) and cave-biome decoration pipeline.

use super::biome::VanillaBiome;
use super::random::Xoroshiro128PlusPlus;
use crate::world::anvil::{ChunkColumn, MIN_WORLD_Y};

/// Exclusive upper bound for placeable feature blocks (matching the world height).
const MAX_FEATURE_Y: i32 = 320;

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

/// Density rejection bound for a biome (`1` always plants a tree).
fn tree_density_bound(name: &str) -> u32 {
    let bare = name.strip_prefix("minecraft:").unwrap_or(name);
    match bare {
        "plains" | "sunflower_plains" | "meadow" | "swamp" => 12,
        "savanna" | "savanna_plateau" => 5,
        "windswept_hills" | "windswept_gravelly_hills" | "stony_shore" => 8,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::OVERWORLD_SECTIONS;
    use crate::world::anvil::ChunkSection;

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
}
