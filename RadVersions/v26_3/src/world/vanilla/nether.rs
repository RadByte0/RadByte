//! Vanilla Nether (`minecraft:the_nether`, `Y = 0..128`) generator.

use super::noise::NormalNoise;
use super::random::Xoroshiro128PlusPlus;
use super::structures::region_structure_chunk;
use crate::world::OVERWORLD_SECTIONS;
use crate::world::anvil::{ChunkColumn, ChunkSection};

pub const NETHER_LAVA_LEVEL: i32 = 31;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetherBiome {
    NetherWastes,
    CrimsonForest,
    WarpedForest,
    SoulSandValley,
    BasaltDeltas,
}

#[derive(Debug, Clone, Copy)]
pub struct NetherBlockPalette {
    pub air: u16,
    pub bedrock: u16,
    pub netherrack: u16,
    pub lava: u16,
    pub soul_sand: u16,
    pub basalt: u16,
    pub blackstone: u16,
    pub crimson_nylium: u16,
    pub warped_nylium: u16,
    pub nether_quartz_ore: u16,
    pub nether_gold_ore: u16,
    pub ancient_debris: u16,
    pub nether_bricks: u16,
    /// Biome registry IDs for the Nether dimension.
    pub biomes: super::biome_ids::BiomeIds,
}

impl Default for NetherBlockPalette {
    fn default() -> Self {
        Self {
            air: 0,
            bedrock: 1,
            netherrack: 39,
            lava: 10,
            soul_sand: 40,
            basalt: 41,
            blackstone: 42,
            crimson_nylium: 43,
            warped_nylium: 44,
            nether_quartz_ore: 45,
            nether_gold_ore: 46,
            ancient_debris: 47,
            nether_bricks: 48,
            biomes: super::biome_ids::BiomeIds::default(),
        }
    }
}

impl NetherBlockPalette {
    #[must_use]
    pub fn from_worldgen(pal: &crate::world::worldgen::WorldgenPalette) -> Self {
        Self {
            air: pal.air,
            bedrock: pal.bedrock,
            netherrack: pal.netherrack,
            lava: pal.lava,
            soul_sand: pal.soul_sand,
            basalt: pal.basalt,
            blackstone: pal.blackstone,
            crimson_nylium: pal.crimson_nylium,
            warped_nylium: pal.warped_nylium,
            nether_quartz_ore: pal.nether_quartz_ore,
            nether_gold_ore: pal.nether_gold_ore,
            ancient_debris: pal.ancient_debris,
            nether_bricks: pal.nether_bricks,
            biomes: pal.biomes,
        }
    }
}

#[derive(Debug, Clone)]
pub struct VanillaNetherGenerator {
    seed: i64,
    terrain: NormalNoise,
    temperature: NormalNoise,
    humidity: NormalNoise,
    ore_noise: NormalNoise,
}

impl VanillaNetherGenerator {
    #[must_use]
    pub fn new(seed: i64) -> Self {
        let rng = Xoroshiro128PlusPlus::from_seed(seed ^ 0x4E45_5448);
        let fork = |name: &str| rng.fork_with_name(name);
        Self {
            seed,
            terrain: NormalNoise::new(&mut fork("minecraft:nether_terrain"), -6, &[1.0, 1.0, 0.5]),
            temperature: NormalNoise::new(
                &mut fork("minecraft:nether_temperature"),
                -8,
                &[1.0, 1.0],
            ),
            humidity: NormalNoise::new(&mut fork("minecraft:nether_humidity"), -8, &[1.0, 1.0]),
            ore_noise: NormalNoise::new(&mut fork("minecraft:nether_ore_vein_a"), -4, &[1.0, 1.0]),
        }
    }

    #[must_use]
    pub fn biome_at(&self, wx: i32, wz: i32) -> NetherBiome {
        let t = self
            .temperature
            .sample(f64::from(wx) * 0.15, 0.0, f64::from(wz) * 0.15);
        let h = self
            .humidity
            .sample(f64::from(wx) * 0.15, 0.0, f64::from(wz) * 0.15);
        if t > 0.35 && h < -0.2 {
            NetherBiome::BasaltDeltas
        } else if t > 0.25 {
            NetherBiome::CrimsonForest
        } else if h > 0.25 {
            NetherBiome::WarpedForest
        } else if t < -0.25 {
            NetherBiome::SoulSandValley
        } else {
            NetherBiome::NetherWastes
        }
    }

    #[must_use]
    pub fn generate_chunk(&self, cx: i32, cz: i32, palette: &NetherBlockPalette) -> ChunkColumn {
        let mut col =
            ChunkColumn::from_sections(vec![ChunkSection::Uniform(0); OVERWORLD_SECTIONS]);
        let base_x = cx * 16;
        let base_z = cz * 16;

        for lx in 0..16 {
            for lz in 0..16 {
                let wx = base_x + (lx as i32);
                let wz = base_z + (lz as i32);
                let biome = self.biome_at(wx, wz);
                col.set_biome_column(lx, lz, palette.biomes.nether(biome));

                for wy in 0..128 {
                    let block = if wy == 0 || wy == 127 {
                        palette.bedrock
                    } else if wy <= 4 || wy >= 123 {
                        let mut cell_rng =
                            Xoroshiro128PlusPlus::from_seed(self.seed).fork_positional(wx, wy, wz);
                        if cell_rng.next_double() < 0.5 {
                            palette.bedrock
                        } else {
                            palette.netherrack
                        }
                    } else {
                        let d = self.terrain.sample(
                            f64::from(wx) * 0.04,
                            f64::from(wy) * 0.08,
                            f64::from(wz) * 0.04,
                        );
                        if d < -0.15 {
                            if wy <= NETHER_LAVA_LEVEL {
                                palette.lava
                            } else {
                                palette.air
                            }
                        } else {
                            let ore = self.ore_noise.sample(
                                f64::from(wx) * 0.2,
                                f64::from(wy) * 0.2,
                                f64::from(wz) * 0.2,
                            );
                            if ore > 0.72 && (8..=22).contains(&wy) {
                                palette.ancient_debris
                            } else if ore > 0.66 {
                                if (wy & 1) == 0 {
                                    palette.nether_quartz_ore
                                } else {
                                    palette.nether_gold_ore
                                }
                            } else {
                                match biome {
                                    NetherBiome::SoulSandValley => palette.soul_sand,
                                    NetherBiome::BasaltDeltas => {
                                        if (wy & 1) == 0 {
                                            palette.basalt
                                        } else {
                                            palette.blackstone
                                        }
                                    }
                                    NetherBiome::CrimsonForest if wy > 32 && d < 0.0 => {
                                        palette.crimson_nylium
                                    }
                                    NetherBiome::WarpedForest if wy > 32 && d < 0.0 => {
                                        palette.warped_nylium
                                    }
                                    _ => palette.netherrack,
                                }
                            }
                        }
                    };
                    col.set_block(lx, wy, lz, block);
                }
            }
        }

        let (fcx, fcz) = region_structure_chunk(
            self.seed,
            cx.div_euclid(27),
            cz.div_euclid(27),
            27,
            4,
            30084232,
        );
        if fcx == cx && fcz == cz {
            for lx in 4..12 {
                for lz in 4..12 {
                    col.set_block(lx, 64, lz, palette.nether_bricks);
                }
            }
        }

        col
    }
}
