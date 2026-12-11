//! Vanilla End (`minecraft:the_end`, density `Y = 0..128`) generator.

use std::collections::BTreeMap;

use rad_core::registry_provider::RegistryProvider;

use super::datapack::VanillaDatapack;
use super::density::{DensityFunction, NoiseChunk};
use super::density_json::DensityResolver;
use super::noise::NormalNoise;
use super::random::Xoroshiro128PlusPlus;
use super::surface::{SurfaceRule, SurfaceRuleParser};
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

/// Datapack-resolved data for the End terrain path.
#[derive(Debug, Clone)]
struct EndDatapackData {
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
pub struct VanillaEndGenerator {
    seed: i64,
    island_noise: NormalNoise,
    datapack: Option<EndDatapackData>,
}

impl VanillaEndGenerator {
    #[must_use]
    pub fn new(seed: i64) -> Self {
        let rng = Xoroshiro128PlusPlus::from_seed(seed ^ 0x454E_4400);
        let fork = |name: &str| rng.fork_with_name(name);
        Self {
            seed,
            island_noise: NormalNoise::new(&mut fork("minecraft:end_island"), -7, &[1.0, 1.0, 0.5]),
            datapack: None,
        }
    }

    /// Builds a generator whose terrain comes from the real vanilla
    /// `noise_settings/end.json` router + material rule (8x4 cells).
    ///
    /// Caveats (documented, not hidden): `legacy_random_source=true` means
    /// noise permutations are modern-seeded until the legacy derivation is
    /// proven (shape-correct, not seed-identical); `end_outer_islands` is a
    /// stub constant, so only the main island generates; biome assignment
    /// stays the heuristic [`Self::biome_at`] (`TheEndBiomeSource` spans are
    /// hardcoded in Java, not in the datapack).
    pub fn from_datapack_checked(
        seed: i64,
        pack: &VanillaDatapack,
        provider: &dyn RegistryProvider,
    ) -> Result<Self, String> {
        let settings = pack
            .noise_settings
            .get("end")
            .ok_or_else(|| "datapack has no 'end' noise settings".to_string())?;
        let (min_y, height) = (settings.noise.min_y, settings.noise.height);
        if height <= 0 || height % 4 != 0 || min_y < -64 || min_y + height > 320 {
            return Err(format!(
                "end noise range {min_y}..{} outside supported bounds",
                min_y + height
            ));
        }
        let final_json = settings
            .noise_router
            .get("final_density")
            .ok_or_else(|| "end noise router has no 'final_density'".to_string())?;
        let mut resolver = DensityResolver::new(&pack.noises, &pack.density_functions, seed);
        let final_density = resolver
            .resolve(final_json)
            .map_err(|e| format!("cannot resolve end final_density: {e}"))?;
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
                    .ok_or_else(|| format!("end material rule {key} missing from datapack"))?;
                let mut parser = SurfaceRuleParser::new(
                    &pack.material_rules,
                    &pack.material_conditions,
                    provider,
                )
                .with_density_resolver(&mut resolver);
                Some(
                    parser
                        .parse(json)
                        .map_err(|e| format!("cannot parse end material rule {key}: {e}"))?,
                )
            }
        };

        let surface_depth_noise = {
            let mut rng = super::random::positional_named(seed, "minecraft:surface");
            NormalNoise::new(&mut rng, -6, &[1.0, 1.0, 1.0])
        };

        let mut generator = Self::new(seed);
        generator.datapack = Some(EndDatapackData {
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
            min_y,
            height,
        });
        Ok(generator)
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

        place_obsidian_pillars(&mut col, cx, cz, palette);

        col
    }

    /// Datapack terrain: `final_density` over `min_y..min_y+height` with the
    /// End's 8x4 NoiseChunk interpolation (direct refinement near the zero
    /// crossing), solid = settings `default_block` through the material
    /// rule, fluids = settings `default_fluid` at/below sea level. The
    /// obsidian pillar ring is placed afterwards (approximate fixed
    /// heights, as in the heuristic path).
    fn generate_chunk_datapack(
        &self,
        cx: i32,
        cz: i32,
        palette: &EndBlockPalette,
        dp: &EndDatapackData,
    ) -> ChunkColumn {
        let height = dp.height as usize;
        let noise_chunk =
            NoiseChunk::for_chunk_sized(cx, cz, &dp.final_density, dp.min_y, dp.height, 8, 4);
        let surface_random = Xoroshiro128PlusPlus::from_seed(self.seed).fork_positional_factory();
        let mut col =
            ChunkColumn::from_sections(vec![ChunkSection::Uniform(0); OVERWORLD_SECTIONS]);
        let base_x = cx * 16;
        let base_z = cz * 16;
        let default_solid = dp.default_block.unwrap_or(palette.end_stone);
        let default_fluid = dp.default_fluid.unwrap_or(palette.air);
        for lx in 0..16 {
            for lz in 0..16 {
                let wx = base_x + lx as i32;
                let wz = base_z + lz as i32;
                let biome = self.biome_at(wx, wz);
                col.set_biome_column(lx, lz, palette.biomes.end(biome));
                let biome_name = match biome {
                    EndBiome::TheEnd => "minecraft:the_end",
                    EndBiome::EndHighlands => "minecraft:end_highlands",
                    EndBiome::EndMidlands => "minecraft:end_midlands",
                    EndBiome::EndBarrens => "minecraft:end_barrens",
                    EndBiome::SmallEndIslands => "minecraft:small_end_islands",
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
                            .unwrap_or(default_solid)
                    } else {
                        blocks[index]
                    };
                    col.set_block_generated(lx, wy, lz, block);
                }
            }
        }
        place_obsidian_pillars(&mut col, cx, cz, palette);
        col
    }
}

/// Places the 10 obsidian pillars in a radius-43 ring around (0, 0) where
/// they overlap this chunk. Heights are the heuristic fixed range; vanilla
/// heights vary per pillar.
fn place_obsidian_pillars(col: &mut ChunkColumn, cx: i32, cz: i32, palette: &EndBlockPalette) {
    let base_x = cx * 16;
    let base_z = cz * 16;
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registries::synthetic_26_3_test_provider;
    use serde_json::json;

    fn synthetic_pack() -> VanillaDatapack {
        let mut pack = VanillaDatapack::fallback();
        let settings = pack.noise_settings.get_mut("end").expect("end settings");
        settings.noise_router.insert(
            "final_density".to_owned(),
            json!({"type": "minecraft:constant", "argument": 1.0}),
        );
        settings.material_rule = Some("minecraft:end".to_owned());
        pack.material_rules.insert(
            "minecraft:end".to_owned(),
            json!({"type": "minecraft:block", "result_state": "minecraft:end_stone"}),
        );
        pack
    }

    #[test]
    fn datapack_rule_marks_every_solid_end_stone() {
        let provider = synthetic_26_3_test_provider();
        let end_stone = provider
            .block_by_name("minecraft:end_stone")
            .expect("synthetic end stone")
            .default_state;
        let generator = VanillaEndGenerator::from_datapack_checked(5, &synthetic_pack(), &provider)
            .expect("resolved datapack end generator");
        let palette = EndBlockPalette::default();
        let col = generator.generate_chunk(0, 0, &palette);
        assert_eq!(col.get_block(0, 64, 0), end_stone);
        assert_eq!(col.get_block(8, 10, 8), end_stone);
        assert_ne!(end_stone, palette.end_stone);
    }

    #[test]
    fn datapack_grid_validation_rejects_bad_heights() {
        let provider = synthetic_26_3_test_provider();
        let mut pack = synthetic_pack();
        pack.noise_settings
            .get_mut("end")
            .expect("end settings")
            .noise
            .height = 6;
        assert!(VanillaEndGenerator::from_datapack_checked(5, &pack, &provider).is_err());
    }

    #[test]
    fn missing_material_rule_file_is_an_error_not_silent_fallback() {
        let provider = synthetic_26_3_test_provider();
        let mut pack = synthetic_pack();
        pack.material_rules.remove("minecraft:end");
        assert!(VanillaEndGenerator::from_datapack_checked(5, &pack, &provider).is_err());
    }
}
