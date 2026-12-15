//! Vanilla End (`minecraft:the_end`, density `Y = 0..128`) generator.

use std::collections::BTreeMap;

use rad_core::registry_provider::RegistryProvider;

use super::datapack::VanillaDatapack;
use super::density::{DensityFunction, NoiseChunk};
use super::density_json::DensityResolver;
use super::noise::NormalNoise;
use super::random::Xoroshiro128PlusPlus;
use super::surface::{SurfaceRule, SurfaceRuleParser};
use crate::world_core::anvil::{ChunkColumn, ChunkSection};
use crate::world_core::worldgen::OVERWORLD_SECTIONS;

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
    /// End portal frame state ID (return-portal ring on the main island).
    pub end_portal_frame: u16,
    /// Biome registry IDs for the End dimension.
    pub biomes: super::biome_ids::BiomeIds,
}

/// World Y of the flat return-portal frame ring on the main island.
pub const END_PORTAL_FRAME_Y: i32 = 64;
/// Half-size of the return-portal frame ring: the ring is the perimeter
/// of the `(2*END_PORTAL_FRAME_HALF+1)^2` square centred on `(0, 0)`.
pub const END_PORTAL_FRAME_HALF: i32 = 2;

/// The 12 `(x, z)` cells of the return-portal frame ring centred on the
/// world origin, in scan order. Like the vanilla stronghold portal,
/// the four corners of the 5x5 square are *not* frame blocks.
#[must_use]
pub const fn end_portal_frame_cells() -> [(i32, i32); 12] {
    let mut cells = [(0, 0); 12];
    let mut i = 0;
    let mut dx = -END_PORTAL_FRAME_HALF;
    while dx <= END_PORTAL_FRAME_HALF {
        let mut dz = -END_PORTAL_FRAME_HALF;
        while dz <= END_PORTAL_FRAME_HALF {
            let on_perimeter = dx == -END_PORTAL_FRAME_HALF
                || dx == END_PORTAL_FRAME_HALF
                || dz == -END_PORTAL_FRAME_HALF
                || dz == END_PORTAL_FRAME_HALF;
            let corner = (dx == -END_PORTAL_FRAME_HALF || dx == END_PORTAL_FRAME_HALF)
                && (dz == -END_PORTAL_FRAME_HALF || dz == END_PORTAL_FRAME_HALF);
            if on_perimeter && !corner {
                cells[i] = (dx, dz);
                i += 1;
            }
            dz += 1;
        }
        dx += 1;
    }
    cells
}

/// Obsidian pillar layout shared by terrain placement and crystal
/// bookkeeping: `(x, z, top_y)` for the 10 pillars on the radius-43 ring.
#[must_use]
pub fn obsidian_pillars() -> [(i32, i32, i32); 10] {
    let mut pillars = [(0, 0, 0); 10];
    for (i, slot) in pillars.iter_mut().enumerate() {
        let angle = (i as f64 / 10.0) * std::f64::consts::TAU;
        *slot = (
            (43.0 * angle.cos()).round() as i32,
            (43.0 * angle.sin()).round() as i32,
            90,
        );
    }
    pillars
}

/// Block-only end-crystal pedestal positions: one cell above each pillar
/// whose bedrock cap carries a crystal.
///
/// Crystal *entities* cannot be spawned from chunk generation (the
/// generator returns a [`ChunkColumn`] only and entity spawning belongs
/// to the dragon/boss layer), so the bedrock cap at each pillar top is
/// the documented placeholder and this list is the deterministic
/// hand-off for whichever layer materialises the entities. Vanilla
/// puts crystals on all but the two tallest pillars; this subset marks
/// every pillar — refine when the dragon fight lands.
#[must_use]
pub fn pillar_crystal_positions() -> [(i32, i32, i32); 10] {
    let mut positions = [(0, 0, 0); 10];
    for (slot, &(x, z, top_y)) in positions.iter_mut().zip(obsidian_pillars().iter()) {
        *slot = (x, top_y + 2, z);
    }
    positions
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
            end_portal_frame: 54,
            biomes: super::biome_ids::BiomeIds::default(),
        }
    }
}

impl EndBlockPalette {
    #[must_use]
    pub fn from_worldgen(pal: &crate::world_core::worldgen::WorldgenPalette) -> Self {
        Self {
            air: pal.air,
            end_stone: pal.end_stone,
            obsidian: pal.obsidian,
            bedrock: pal.bedrock,
            purpur_block: pal.purpur_block,
            chorus_plant: pal.chorus_plant,
            end_portal_frame: pal.end_portal_frame,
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
        place_end_portal_frame(&mut col, cx, cz, palette);
        place_chorus(&mut col, self.seed, cx, cz, palette);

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
        place_end_portal_frame(&mut col, cx, cz, palette);
        place_chorus(&mut col, self.seed, cx, cz, palette);
        col
    }
}

/// Places the 10 obsidian pillars in a radius-43 ring around (0, 0) where
/// they overlap this chunk, each capped with the bedrock crystal
/// pedestal (see [`pillar_crystal_positions`]). Heights are the
/// heuristic fixed range; vanilla heights vary per pillar.
fn place_obsidian_pillars(col: &mut ChunkColumn, cx: i32, cz: i32, palette: &EndBlockPalette) {
    let base_x = cx * 16;
    let base_z = cz * 16;
    for &(px, pz, top_y) in &obsidian_pillars() {
        if px >= base_x && px < base_x + 16 && pz >= base_z && pz < base_z + 16 {
            let lx = (px - base_x) as usize;
            let lz = (pz - base_z) as usize;
            for wy in 60..top_y {
                col.set_block(lx, wy, lz, palette.obsidian);
            }
            col.set_block(lx, top_y, lz, palette.bedrock);
        }
    }
}

/// Places the flat 5x5 return-portal frame ring centred on world
/// `(0, 0)` at [`END_PORTAL_FRAME_Y`], grounding any floating cells
/// with end stone first.
///
/// Vanilla places the filled End portal in Overworld strongholds and
/// builds the exit fountain in the End only after the dragon dies;
/// this simplified server instead worldgen-places the (inert, eyeless)
/// frame ring on the main island so the return trip has a visible
/// anchor from first generation. The interior stays island terrain —
/// stepping on frames does nothing; filling the ring with eyes via
/// `try_activate_end_portal` is the supported activation path.
fn place_end_portal_frame(col: &mut ChunkColumn, cx: i32, cz: i32, palette: &EndBlockPalette) {
    if palette.end_portal_frame == palette.air {
        return;
    }
    let base_x = cx * 16;
    let base_z = cz * 16;
    for &(wx, wz) in &end_portal_frame_cells() {
        if wx < base_x || wx >= base_x + 16 || wz < base_z || wz >= base_z + 16 {
            continue;
        }
        let lx = (wx - base_x) as usize;
        let lz = (wz - base_z) as usize;
        // Ground floating cells (datapack island tops sit below the
        // frame plane) without overwriting existing solid terrain.
        for y in (END_PORTAL_FRAME_Y - 4)..END_PORTAL_FRAME_Y {
            if col.get_block(lx, y, lz) == palette.air {
                col.set_block(lx, y, lz, palette.end_stone);
            }
        }
        col.set_block(lx, END_PORTAL_FRAME_Y, lz, palette.end_portal_frame);
    }
}

/// Scatters short chorus stalks on outer-island columns (world
/// distance ≥ 900 from origin, beyond the main-island void ring).
/// Deterministic per seed via a chunk-positional stream; only grows
/// where the block above the surface is air.
fn place_chorus(col: &mut ChunkColumn, seed: i64, cx: i32, cz: i32, palette: &EndBlockPalette) {
    if palette.chorus_plant == palette.air {
        return;
    }
    let base_x = cx * 16;
    let base_z = cz * 16;
    let mut rng = Xoroshiro128PlusPlus::from_seed(seed).fork_positional(cx, 31_007, cz);
    for lx in 0..16usize {
        for lz in 0..16usize {
            let wx = base_x + lx as i32;
            let wz = base_z + lz as i32;
            let dist_sq = i64::from(wx) * i64::from(wx) + i64::from(wz) * i64::from(wz);
            if dist_sq < 900 * 900 || rng.next_int_bounded(128) != 0 {
                continue;
            }
            let Some(surface_y) = (8..120).rev().find(|&y| {
                col.get_block(lx, y, lz) == palette.end_stone
                    && col.get_block(lx, y + 1, lz) == palette.air
            }) else {
                continue;
            };
            let height = 2 + rng.next_int_bounded(3) as i32;
            for dy in 1..=height {
                col.set_block_generated(lx, surface_y + dy, lz, palette.chorus_plant);
            }
            // One horizontal branch near the top, where it fits.
            let branch = if rng.next_int_bounded(2) == 0 { 1 } else { -1 };
            let bx = lx as i32 + branch;
            if (0..16).contains(&bx) {
                let by = surface_y + height;
                if col.get_block(bx as usize, by, lz) == palette.air {
                    col.set_block_generated(bx as usize, by, lz, palette.chorus_plant);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world_core::test_support::synthetic_26_3_test_provider;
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

    fn chunk_hash(col: &ChunkColumn) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for y in -64..320 {
            for z in 0..16usize {
                for x in 0..16usize {
                    h ^= u64::from(col.get_block(x, y, z));
                    h = h.wrapping_mul(0x0000_0100_0000_01b3);
                }
            }
        }
        h
    }

    #[test]
    fn end_generation_is_deterministic_per_seed() {
        let palette = EndBlockPalette::default();
        let a = VanillaEndGenerator::new(42).generate_chunk(70, 0, &palette);
        let b = VanillaEndGenerator::new(42).generate_chunk(70, 0, &palette);
        assert_eq!(chunk_hash(&a), chunk_hash(&b));
    }

    #[test]
    fn end_island_contains_portal_frame_at_expected_offsets() {
        let palette = EndBlockPalette::default();
        let generator = VanillaEndGenerator::new(42);
        // The 5x5 frame ring centred on (0, 0) spans chunks -1..=0 in
        // both axes; every ring cell must land at END_PORTAL_FRAME_Y.
        let mut found = 0usize;
        for &(wx, wz) in &end_portal_frame_cells() {
            let cx = wx.div_euclid(16);
            let cz = wz.div_euclid(16);
            let col = generator.generate_chunk(cx, cz, &palette);
            let lx = wx.rem_euclid(16) as usize;
            let lz = wz.rem_euclid(16) as usize;
            assert_eq!(
                col.get_block(lx, END_PORTAL_FRAME_Y, lz),
                palette.end_portal_frame,
                "missing frame block at world ({wx}, {wz})"
            );
            found += 1;
        }
        assert_eq!(found, 12);
    }

    #[test]
    fn end_pillars_have_bedrock_crystal_caps() {
        let palette = EndBlockPalette::default();
        let generator = VanillaEndGenerator::new(7);
        for &(px, pz, top_y) in &obsidian_pillars() {
            let col = generator.generate_chunk(px.div_euclid(16), pz.div_euclid(16), &palette);
            let lx = px.rem_euclid(16) as usize;
            let lz = pz.rem_euclid(16) as usize;
            assert_eq!(col.get_block(lx, top_y, lz), palette.bedrock);
            assert_eq!(col.get_block(lx, top_y - 1, lz), palette.obsidian);
        }
        // Crystal hand-off positions sit two blocks above each cap.
        for (&(x, y, z), &(_, _, top_y)) in pillar_crystal_positions()
            .iter()
            .zip(obsidian_pillars().iter())
        {
            assert_eq!(y, top_y + 2);
            assert!(x.abs() <= 43 && z.abs() <= 43);
        }
    }

    #[test]
    fn missing_material_rule_file_is_an_error_not_silent_fallback() {
        let provider = synthetic_26_3_test_provider();
        let mut pack = synthetic_pack();
        pack.material_rules.remove("minecraft:end");
        assert!(VanillaEndGenerator::from_datapack_checked(5, &pack, &provider).is_err());
    }
}
