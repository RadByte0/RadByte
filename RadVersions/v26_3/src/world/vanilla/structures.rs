//! Deterministic multi-chunk vanilla structures (`StructureStart` / `StructurePieces`).

use super::random::Xoroshiro128PlusPlus;
use crate::world::anvil::{ChunkColumn, MAX_WORLD_Y_MINUS_1, MIN_WORLD_Y};

#[derive(Debug, Clone, Copy)]
pub struct StructurePalette {
    pub cobblestone: u16,
    pub stone_bricks: u16,
    pub obsidian: u16,
    pub oak_planks: u16,
    pub sandstone: u16,
    pub end_portal_frame: u16,
}

impl StructurePalette {
    /// Builds the structure palette from the resolved worldgen palette.
    #[must_use]
    pub fn from_worldgen(pal: &crate::world::worldgen::WorldgenPalette) -> Self {
        Self {
            cobblestone: pal.cobblestone,
            stone_bricks: pal.stone_bricks,
            obsidian: pal.obsidian,
            oak_planks: pal.oak_planks,
            sandstone: pal.sandstone,
            end_portal_frame: pal.end_portal_frame,
        }
    }
}

impl Default for StructurePalette {
    fn default() -> Self {
        Self {
            cobblestone: 33,
            stone_bricks: 34,
            obsidian: 35,
            oak_planks: 36,
            sandstone: 37,
            end_portal_frame: 38,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StructureKind {
    RuinedPortal,
    Dungeon,
    Village,
    Mineshaft,
    DesertPyramid,
    JunglePyramid,
    PillagerOutpost,
    Stronghold,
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

#[derive(Debug, Clone)]
pub struct StructureStart {
    pub kind: StructureKind,
    pub chunk_x: i32,
    pub chunk_z: i32,
    pub bounds: BoundingBox,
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
    let region_seed = (seed as u64)
        .wrapping_add((rx as i64 as u64).wrapping_mul(34_187_312_871))
        .wrapping_add((rz as i64 as u64).wrapping_mul(132_897_987_541))
        .wrapping_add(salt);
    let mut rng = Xoroshiro128PlusPlus::from_seed(region_seed as i64);
    let range = (spacing - separation).max(1) as u32;
    let cx = rx * spacing + rng.next_int_bounded(range) as i32;
    let cz = rz * spacing + rng.next_int_bounded(range) as i32;
    (cx, cz)
}

#[must_use]
pub fn stronghold_chunks(seed: i64) -> Vec<(i32, i32)> {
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

fn fill_clipped(
    col: &mut ChunkColumn,
    chunk_x: i32,
    chunk_z: i32,
    bounds: BoundingBox,
    block: u16,
) {
    let min_wx = chunk_x * 16;
    let max_wx = min_wx + 15;
    let min_wz = chunk_z * 16;
    let max_wz = min_wz + 15;

    let x0 = bounds.min_x.max(min_wx);
    let x1 = bounds.max_x.min(max_wx);
    let z0 = bounds.min_z.max(min_wz);
    let z1 = bounds.max_z.min(max_wz);
    let y0 = bounds.min_y.max(MIN_WORLD_Y);
    let y1 = bounds.max_y.min(MAX_WORLD_Y_MINUS_1);

    for wx in x0..=x1 {
        for wz in z0..=z1 {
            for wy in y0..=y1 {
                col.set_block((wx - min_wx) as usize, wy, (wz - min_wz) as usize, block);
            }
        }
    }
}

pub fn place_structures_in_chunk(
    seed: i64,
    cx: i32,
    cz: i32,
    col: &mut ChunkColumn,
    palette: &StructurePalette,
) {
    let spacing = 16;
    let rx = cx.div_euclid(spacing);
    let rz = cz.div_euclid(spacing);
    for drx in -1..=1 {
        for drz in -1..=1 {
            let (scx, scz) = region_structure_chunk(seed, rx + drx, rz + drz, spacing, 6, 10387312);
            let wx = scx * 16 + 8;
            let wz = scz * 16 + 8;
            let portal_box = BoundingBox {
                min_x: wx - 2,
                min_y: 64,
                min_z: wz - 2,
                max_x: wx + 2,
                max_y: 68,
                max_z: wz + 2,
            };
            fill_clipped(col, cx, cz, portal_box, palette.obsidian);
        }
    }
}
