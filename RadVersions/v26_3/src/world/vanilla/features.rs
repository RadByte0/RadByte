//! Vanilla Overworld vegetation (`PlacedFeature`) and cave-biome decoration pipeline.

use super::biome::VanillaBiome;
use super::random::Xoroshiro128PlusPlus;
use crate::world::anvil::{ChunkColumn, MIN_WORLD_Y};

#[derive(Debug, Clone, Copy)]
pub struct FeaturePalette {
    pub oak_log: u16,
    pub oak_leaves: u16,
    pub birch_log: u16,
    pub birch_leaves: u16,
    pub spruce_log: u16,
    pub spruce_leaves: u16,
    pub short_grass: u16,
    pub flower: u16,
    pub cactus: u16,
    pub sugar_cane: u16,
    pub kelp: u16,
    pub moss_block: u16,
    pub pointed_dripstone: u16,
    pub sculk: u16,
    pub dirt: u16,
    pub grass_block: u16,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeKind {
    Oak,
    FancyOak,
    Birch,
    Spruce,
    DarkOak,
    Acacia,
    Jungle,
    MegaJungle,
    Cherry,
    Mangrove,
    PaleOak,
}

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

fn tree_for_biome(biome: VanillaBiome, rng: &mut Xoroshiro128PlusPlus) -> Option<TreeKind> {
    match biome {
        VanillaBiome::Plains => (rng.next_int_bounded(12) == 0).then_some(TreeKind::Oak),
        VanillaBiome::Forest => Some(if rng.next_int_bounded(3) == 0 {
            TreeKind::Birch
        } else if rng.next_int_bounded(8) == 0 {
            TreeKind::FancyOak
        } else {
            TreeKind::Oak
        }),
        VanillaBiome::Taiga | VanillaBiome::SnowyPlains => Some(TreeKind::Spruce),
        _ => None,
    }
}

fn set_if_in_chunk(col: &mut ChunkColumn, lx: isize, wy: i32, lz: isize, block: u16) {
    if (0..16).contains(&lx) && (0..16).contains(&lz) && (MIN_WORLD_Y..320).contains(&wy) {
        col.set_block(lx as usize, wy, lz as usize, block);
    }
}

fn place_tree(
    col: &mut ChunkColumn,
    lx: usize,
    base_y: i32,
    lz: usize,
    kind: TreeKind,
    palette: &FeaturePalette,
) {
    let below_block = col.get_block(lx, base_y.saturating_sub(1), lz);
    // Underwater sapling validation: saplings only grow on dirt/grass at or below sea level
    // (OCEAN_FLOOR_WG == WORLD_SURFACE_WG). If placed underwater (base_y < SEA_LEVEL),
    // require dirt beneath; if placed above sea level, require dirt beneath as well.
    let surface_y = base_y.saturating_sub(1);
    let below_is_soil = below_block == palette.dirt || below_block == palette.grass_block;
    let is_underwater = surface_y < super::SEA_LEVEL;
    if !below_is_soil && is_underwater {
        // Don't place saplings on stone underwater - they'd float.
        return;
    }
    if !below_is_soil && surface_y >= super::SEA_LEVEL {
        // Don't place saplings on non-soil above sea level.
        return;
    }
    let (log, leaves, height) = match kind {
        TreeKind::Birch => (palette.birch_log, palette.birch_leaves, 5),
        TreeKind::Spruce => (palette.spruce_log, palette.spruce_leaves, 6),
        TreeKind::FancyOak | TreeKind::DarkOak | TreeKind::MegaJungle | TreeKind::PaleOak => {
            (palette.oak_log, palette.oak_leaves, 6)
        }
        _ => (palette.oak_log, palette.oak_leaves, 4),
    };
    for dy in 0..height {
        set_if_in_chunk(col, lx as isize, base_y + dy, lz as isize, log);
    }
    let top = base_y + height;
    for dx in -2_isize..=2 {
        for dz in -2_isize..=2 {
            for dy in -1_i32..=1 {
                if dx.abs() + dz.abs() <= 3 {
                    set_if_in_chunk(col, lx as isize + dx, top + dy, lz as isize + dz, leaves);
                }
            }
        }
    }
}

pub fn decorate_chunk(
    seed: i64,
    cx: i32,
    cz: i32,
    col: &mut ChunkColumn,
    surface_ys: &[i32; 256],
    biomes: &[VanillaBiome; 256],
    palette: &FeaturePalette,
) {
    let deco_seed = set_decoration_seed(seed, cx, cz);
    let mut tree_rng = set_feature_seed(deco_seed, 0, 9);
    let mut flora_rng = set_feature_seed(deco_seed, 1, 9);

    for attempt in 0..3 {
        let lx = 2 + tree_rng.next_int_bounded(12) as usize;
        let lz = 2 + tree_rng.next_int_bounded(12) as usize;
        let idx = lx * 16 + lz;
        let sy = surface_ys[idx];
        if sy > super::SEA_LEVEL
            && sy < 260
            && let Some(kind) = tree_for_biome(biomes[idx], &mut tree_rng)
        {
            place_tree(col, lx, sy + 1, lz, kind, palette);
        }
        let _ = attempt;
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
