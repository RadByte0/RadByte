//! Vanilla Nether (`minecraft:the_nether`, `Y = 0..128`) generator.

use std::collections::BTreeMap;

use rad_core::registry_provider::RegistryProvider;

use super::datapack::VanillaDatapack;
use super::density::{DensityFunction, NoiseChunk};
use super::density_json::DensityResolver;
use super::noise::NormalNoise;
use super::random::Xoroshiro128PlusPlus;
use super::structures::region_structure_chunk;
use super::surface::{SurfaceRule, SurfaceRuleParser};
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

/// Datapack-resolved data for the Nether terrain path.
#[derive(Debug, Clone)]
struct NetherDatapackData {
    final_density: DensityFunction,
    surface_rule: Option<SurfaceRule>,
    surface_noises: BTreeMap<String, NormalNoise>,
    surface_depth_noise: Option<NormalNoise>,
    surface_depth_random: Xoroshiro128PlusPlus,
    preliminary_surface_level: Option<DensityFunction>,
    default_block: Option<u16>,
    default_fluid: Option<u16>,
    sea_level: i32,
    min_y: i32,
    height: i32,
}

#[derive(Debug, Clone)]
pub struct VanillaNetherGenerator {
    seed: i64,
    terrain: NormalNoise,
    temperature: NormalNoise,
    humidity: NormalNoise,
    ore_noise: NormalNoise,
    datapack: Option<NetherDatapackData>,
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
            datapack: None,
        }
    }

    /// Builds a generator whose terrain comes from the real vanilla
    /// `noise_settings/nether.json` router + material rule.
    ///
    /// Seeding caveat (documented, not hidden): the Nether sets
    /// `legacy_random_source=true`, and the exact legacy noise-seed
    /// derivation is not yet proven, so this path produces correct-shaped
    /// terrain with modern-seeded noise permutations — statistically
    /// vanilla-like, not seed-identical. A black-box fitting sweep over
    /// ~800 candidate legacy derivations (fork/sequential factories,
    /// hash-name variants, positional draws, bounded-draw flavours)
    /// against a seed-42 baseline found no terrain derivation standing
    /// out from chance (best ≈62% vs 46% modern control, far from exact),
    /// so no candidate is adopted; the remaining lead is that RadByte's
    /// `OldBlendedNoise` sampling itself may differ from vanilla in a
    /// sign-changing way, which must be re-derived before reseeding.
    /// Biome spans are likewise still the
    /// heuristic [`Self::biome_at`] thresholds (vanilla spans are hardcoded
    /// in Java, not in the datapack).
    pub fn from_datapack_checked(
        seed: i64,
        pack: &VanillaDatapack,
        provider: &dyn RegistryProvider,
    ) -> Result<Self, String> {
        let settings = pack
            .noise_settings
            .get("nether")
            .ok_or_else(|| "datapack has no 'nether' noise settings".to_string())?;
        // The sized NoiseChunk grid requires a positive height that is a
        // multiple of the 8-block cell height inside the container's
        // -64..320 window; anything else would panic or silently
        // mis-sample, so reject it and let the caller fall back.
        let (min_y, height) = (settings.noise.min_y, settings.noise.height);
        if height <= 0 || height % 8 != 0 || min_y < -64 || min_y + height > 320 {
            return Err(format!(
                "nether noise range {min_y}..{} outside supported bounds",
                min_y + height
            ));
        }
        let final_json = settings
            .noise_router
            .get("final_density")
            .ok_or_else(|| "nether noise router has no 'final_density'".to_string())?;
        let mut resolver = DensityResolver::new(&pack.noises, &pack.density_functions, seed);
        let final_density = resolver
            .resolve(final_json)
            .map_err(|e| format!("cannot resolve nether final_density: {e}"))?;
        let preliminary_surface_level = settings
            .noise_router
            .get("chunk_surface_level")
            .and_then(|json| resolver.resolve(json).ok());

        let factory = Xoroshiro128PlusPlus::from_seed(seed).fork_positional_factory();
        let surface_noises: BTreeMap<String, NormalNoise> = pack
            .noises
            .keys()
            .filter_map(|name| {
                let def = pack.noises.get(name)?;
                let mut rng = factory.fork_with_name(name);
                Some((
                    name.clone(),
                    NormalNoise::new(&mut rng, def.first_octave(), &def.amplitudes()),
                ))
            })
            .collect();

        // A present-but-unresolvable material rule is a datapack error, not
        // a silent degradation to plain netherrack: propagate it so the
        // caller falls back to the heuristic generator. An absent
        // material_rule field legitimately means no rule.
        let surface_rule = match settings.material_rule.as_ref() {
            None => None,
            Some(reference) => {
                let key = if reference.contains(':') {
                    reference.clone()
                } else {
                    format!("minecraft:{reference}")
                };
                let json = pack
                    .material_rules
                    .get(&key)
                    .ok_or_else(|| format!("nether material rule {key} missing from datapack"))?;
                let mut parser = SurfaceRuleParser::new(
                    &pack.material_rules,
                    &pack.material_conditions,
                    provider,
                )
                .with_density_resolver(&mut resolver);
                Some(
                    parser
                        .parse(json)
                        .map_err(|e| format!("cannot parse nether material rule {key}: {e}"))?,
                )
            }
        };

        let surface_depth_noise = {
            let mut rng = super::random::positional_named(seed, "minecraft:surface");
            NormalNoise::new(&mut rng, -6, &[1.0, 1.0, 1.0])
        };

        let mut generator = Self::new(seed);
        generator.datapack = Some(NetherDatapackData {
            final_density,
            surface_rule,
            surface_noises,
            surface_depth_noise: Some(surface_depth_noise),
            surface_depth_random: Xoroshiro128PlusPlus::from_seed(seed).fork_positional_factory(),
            preliminary_surface_level,
            default_block: provider
                .block_by_name(&settings.default_block.name)
                .map(|block| block.default_state),
            default_fluid: provider
                .block_by_name(&settings.default_fluid.name)
                .map(|block| block.default_state),
            sea_level: settings.sea_level,
            min_y: settings.noise.min_y,
            height: settings.noise.height,
        });
        Ok(generator)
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
        if let Some(dp) = &self.datapack {
            return self.generate_chunk_datapack(cx, cz, palette, dp);
        }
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
                    col.set_block_generated(lx, wy, lz, block);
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

    /// Datapack terrain: `final_density` over `min_y..min_y+height` with the
    /// 4x8 NoiseChunk interpolation (direct refinement near the zero
    /// crossing), solid = settings `default_block` through the material
    /// rule, fluids = settings `default_fluid` at/below sea level. No
    /// aquifer (the Nether settings have none). Surface-context fields the
    /// shipped 26.3 nether rule never reads (`steep`, `water_height`,
    /// temperature) stay at inert constants; secondary depth and the
    /// preliminary surface level are computed like the Overworld path.
    fn generate_chunk_datapack(
        &self,
        cx: i32,
        cz: i32,
        palette: &NetherBlockPalette,
        dp: &NetherDatapackData,
    ) -> ChunkColumn {
        let height = dp.height as usize;
        let noise_chunk =
            NoiseChunk::for_chunk_sized(cx, cz, &dp.final_density, dp.min_y, dp.height, 4, 8);
        let surface_random = Xoroshiro128PlusPlus::from_seed(self.seed).fork_positional_factory();
        let mut col =
            ChunkColumn::from_sections(vec![ChunkSection::Uniform(0); OVERWORLD_SECTIONS]);
        let base_x = cx * 16;
        let base_z = cz * 16;
        for lx in 0..16 {
            for lz in 0..16 {
                let wx = base_x + lx as i32;
                let wz = base_z + lz as i32;
                let biome = self.biome_at(wx, wz);
                col.set_biome_column(lx, lz, palette.biomes.nether(biome));
                let biome_name = match biome {
                    NetherBiome::NetherWastes => "minecraft:nether_wastes",
                    NetherBiome::CrimsonForest => "minecraft:crimson_forest",
                    NetherBiome::WarpedForest => "minecraft:warped_forest",
                    NetherBiome::SoulSandValley => "minecraft:soul_sand_valley",
                    NetherBiome::BasaltDeltas => "minecraft:basalt_deltas",
                };

                let mut blocks = vec![palette.air; height];
                let mut solid = vec![false; height];
                for (i, wy) in (dp.min_y..dp.min_y + dp.height).enumerate() {
                    let interpolated = noise_chunk.sample_local(lx, wy, lz);
                    let density = if interpolated.abs() < 0.15 {
                        dp.final_density.compute(wx, wy, wz)
                    } else {
                        interpolated
                    };
                    let default_solid = dp.default_block.unwrap_or(palette.netherrack);
                    let default_fluid = dp.default_fluid.unwrap_or(palette.lava);
                    let (block, is_solid) = if density > 0.0 {
                        (default_solid, true)
                    } else if wy <= dp.sea_level {
                        (default_fluid, false)
                    } else {
                        (palette.air, false)
                    };
                    blocks[i] = block;
                    solid[i] = is_solid;
                }

                let mut stone_depth_above = vec![0_i32; height];
                let mut depth = 0;
                for index in (0..height).rev() {
                    stone_depth_above[index] = depth;
                    depth = if solid[index] { depth + 1 } else { 0 };
                }
                let mut stone_depth_below = vec![0_i32; height];
                depth = 0;
                for index in 0..height {
                    stone_depth_below[index] = depth;
                    depth = if solid[index] { depth + 1 } else { 0 };
                }

                let surface_depth = match &dp.surface_depth_noise {
                    Some(noise) => {
                        let value = noise.sample(f64::from(wx), 0.0, f64::from(wz));
                        let random = dp
                            .surface_depth_random
                            .clone()
                            .fork_positional(wx, 0, wz)
                            .next_float() as f64;
                        (value * 2.75 + 3.0 + random * 0.25).floor() as i32
                    }
                    None => 0,
                };

                let secondary_surface_depth = dp
                    .surface_noises
                    .get("minecraft:surface_secondary")
                    .map_or(0.0, |noise| noise.sample(f64::from(wx), 0.0, f64::from(wz)));
                let min_surface_level = dp
                    .preliminary_surface_level
                    .as_ref()
                    .map_or(0, |df| df.compute(wx, 0, wz).floor() as i32);

                for (index, wy) in (dp.min_y..dp.min_y + dp.height).enumerate() {
                    let block = if solid[index] {
                        let ctx = super::surface::SurfaceContext {
                            x: wx,
                            y: wy,
                            z: wz,
                            surface_depth,
                            stone_depth_above: stone_depth_above[index],
                            stone_depth_below: stone_depth_below[index],
                            secondary_surface_depth,
                            water_height: i32::MIN,
                            min_surface_level,
                            biome: biome_name,
                            // The 26.3 nether rule has no temperature
                            // condition; the value is inert.
                            biome_temperature: 0.5,
                            steep: false,
                            min_y: dp.min_y,
                            height: dp.height,
                            noises: &dp.surface_noises,
                            random_factory: surface_random,
                        };
                        dp.surface_rule
                            .as_ref()
                            .and_then(|rule| rule.apply(&ctx))
                            .unwrap_or_else(|| dp.default_block.unwrap_or(palette.netherrack))
                    } else {
                        blocks[index]
                    };
                    col.set_block_generated(lx, wy, lz, block);
                }
            }
        }
        col
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registries::synthetic_26_3_test_provider;
    use serde_json::json;

    /// Constant-density nether pack whose material rule paints every solid
    /// bedrock — a marker that distinguishes rule-on from the netherrack
    /// fallback.
    fn synthetic_pack() -> VanillaDatapack {
        let mut pack = VanillaDatapack::fallback();
        let settings = pack
            .noise_settings
            .get_mut("nether")
            .expect("nether settings");
        settings.noise_router.insert(
            "final_density".to_owned(),
            json!({"type": "minecraft:constant", "argument": 1.0}),
        );
        settings.material_rule = Some("minecraft:nether".to_owned());
        pack.material_rules.insert(
            "minecraft:nether".to_owned(),
            json!({"type": "minecraft:block", "result_state": "minecraft:bedrock"}),
        );
        pack
    }

    #[test]
    fn datapack_rule_marks_every_solid_bedrock() {
        let provider = synthetic_26_3_test_provider();
        let bedrock = provider
            .block_by_name("minecraft:bedrock")
            .expect("synthetic bedrock")
            .default_state;
        let generator =
            VanillaNetherGenerator::from_datapack_checked(5, &synthetic_pack(), &provider)
                .expect("resolved datapack nether generator");
        let palette = NetherBlockPalette::default();
        let col = generator.generate_chunk(0, 0, &palette);
        assert_eq!(col.get_block(0, 64, 0), bedrock);
        assert_eq!(col.get_block(8, 10, 8), bedrock);
        assert_ne!(bedrock, palette.netherrack);
    }

    #[test]
    fn datapack_grid_validation_rejects_bad_heights() {
        let provider = synthetic_26_3_test_provider();
        let mut pack = synthetic_pack();
        pack.noise_settings
            .get_mut("nether")
            .expect("nether settings")
            .noise
            .height = 4;
        assert!(VanillaNetherGenerator::from_datapack_checked(5, &pack, &provider).is_err());
    }

    #[test]
    fn missing_material_rule_file_is_an_error_not_silent_netherrack() {
        let provider = synthetic_26_3_test_provider();
        let mut pack = synthetic_pack();
        pack.material_rules.remove("minecraft:nether");
        assert!(VanillaNetherGenerator::from_datapack_checked(5, &pack, &provider).is_err());
    }
}
