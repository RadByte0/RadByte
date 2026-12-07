//! Vanilla End (`minecraft:the_end`, `Y = 0..256`) generator.

use super::noise::NormalNoise;
use super::random::Xoroshiro128PlusPlus;
use crate::world::OVERWORLD_SECTIONS;
use crate::world::anvil::{ChunkColumn, ChunkSection};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndBiome {
    TheEnd,
    EndHighlands,
    EndMidlands,
    EndBarrens,
    SmallEndIslands,
}

#[derive(Debug, Clone, Copy)]
pub struct EndBlockPalette {
    pub air: u16,
    pub end_stone: u16,
    pub obsidian: u16,
    pub bedrock: u16,
    pub purpur_block: u16,
    pub chorus_plant: u16,
    /// Biome registry IDs for the End dimension.
    pub biomes: super::biome_ids::BiomeIds,
}

impl Default for EndBlockPalette {
    fn default() -> Self {
        Self {
            air: 0,
            end_stone: 49,
            obsidian: 35,
            bedrock: 1,
            purpur_block: 50,
            chorus_plant: 51,
            biomes: super::biome_ids::BiomeIds::default(),
        }
    }
}

impl EndBlockPalette {
    #[must_use]
    pub fn from_worldgen(pal: &crate::world::worldgen::WorldgenPalette) -> Self {
        Self {
            air: pal.air,
            end_stone: pal.end_stone,
            obsidian: pal.obsidian,
            bedrock: pal.bedrock,
            purpur_block: pal.purpur_block,
            chorus_plant: pal.chorus_plant,
            biomes: pal.biomes,
        }
    }
}

#[derive(Debug, Clone)]
pub struct VanillaEndGenerator {
    island_noise: NormalNoise,
}

impl VanillaEndGenerator {
    #[must_use]
    pub fn new(seed: i64) -> Self {
        let rng = Xoroshiro128PlusPlus::from_seed(seed ^ 0x454E_4400);
        let fork = |name: &str| rng.fork_with_name(name);
        Self {
            island_noise: NormalNoise::new(&mut fork("minecraft:end_island"), -7, &[1.0, 1.0, 0.5]),
        }
    }

    #[must_use]
    pub fn biome_at(&self, wx: i32, wz: i32) -> EndBiome {
        let dist_sq = i64::from(wx) * i64::from(wx) + i64::from(wz) * i64::from(wz);
        if dist_sq < 1_000_000 {
            return EndBiome::TheEnd;
        }
        let n = self
            .island_noise
            .sample(f64::from(wx) * 0.02, 0.0, f64::from(wz) * 0.02);
        if n > 0.25 {
            EndBiome::EndHighlands
        } else if n > 0.0 {
            EndBiome::EndMidlands
        } else if n > -0.25 {
            EndBiome::EndBarrens
        } else {
            EndBiome::SmallEndIslands
        }
    }

    #[must_use]
    pub fn generate_chunk(&self, cx: i32, cz: i32, palette: &EndBlockPalette) -> ChunkColumn {
        let mut col =
            ChunkColumn::from_sections(vec![ChunkSection::Uniform(0); OVERWORLD_SECTIONS]);
        let base_x = cx * 16;
        let base_z = cz * 16;

        for lx in 0..16 {
            for lz in 0..16 {
                let wx = base_x + (lx as i32);
                let wz = base_z + (lz as i32);
                col.set_biome_column(lx, lz, palette.biomes.end(self.biome_at(wx, wz)));
                let dist =
                    ((f64::from(wx) * f64::from(wx)) + (f64::from(wz) * f64::from(wz))).sqrt();

                if dist < 96.0 {
                    let top = (64.0 - dist * 0.22).round() as i32;
                    let bottom = (42.0 + dist * 0.12).round() as i32;
                    for wy in bottom..=top {
                        col.set_block(lx, wy, lz, palette.end_stone);
                    }
                    if dist <= 3.0 {
                        col.set_block(lx, top, lz, palette.bedrock);
                    }
                } else if dist >= 1000.0 {
                    let n =
                        self.island_noise
                            .sample(f64::from(wx) * 0.02, 0.0, f64::from(wz) * 0.02);
                    if n > 0.0 {
                        let thickness = (n * 24.0).round() as i32;
                        for wy in 54..=(54 + thickness.min(20)) {
                            col.set_block(lx, wy, lz, palette.end_stone);
                        }
                    }
                }
            }
        }

        // Place 10 obsidian pillars in a radius-43 ring around (0, 0) when overlapping this chunk.
        for i in 0..10 {
            let angle = (f64::from(i) / 10.0) * std::f64::consts::TAU;
            let px = (43.0 * angle.cos()).round() as i32;
            let pz = (43.0 * angle.sin()).round() as i32;
            if px >= base_x && px < base_x + 16 && pz >= base_z && pz < base_z + 16 {
                let lx = (px - base_x) as usize;
                let lz = (pz - base_z) as usize;
                for wy in 60..90 {
                    col.set_block(lx, wy, lz, palette.obsidian);
                }
            }
        }

        col
    }
}
