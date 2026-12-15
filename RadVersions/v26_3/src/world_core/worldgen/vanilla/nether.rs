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
use crate::world_core::anvil::{ChunkColumn, ChunkSection};
use crate::world_core::worldgen::OVERWORLD_SECTIONS;

pub const NETHER_LAVA_LEVEL: i32 = 31;

/// Highest Y a glowstone cluster anchor may sit at (below the bedrock
/// ceiling band, which starts at Y 123 in the heuristic path).
const GLOWSTONE_MAX_Y: i32 = 122;
/// Lowest Y a glowstone cluster anchor may sit at.
const GLOWSTONE_MIN_Y: i32 = 86;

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
    /// Glowstone state ID (ceiling clusters placed by the decoration pass).
    pub glowstone: u16,
    /// Gravel state ID (nether-wastes surface patches).
    pub gravel: u16,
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
            glowstone: 52,
            gravel: 53,
            biomes: super::biome_ids::BiomeIds::default(),
        }
    }
}

impl NetherBlockPalette {
    #[must_use]
    pub fn from_worldgen(pal: &crate::world_core::worldgen::WorldgenPalette) -> Self {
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
            glowstone: pal.glowstone,
            gravel: pal.gravel,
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
                                // Bulk fill is plain netherrack; the
                                // biome surface pass
                                // (`decorate_biome_surfaces`) paints the
                                // top blocks (nylium / soul sand / basalt
                                // & blackstone) like vanilla surface rules.
                                palette.netherrack
                            }
                        }
                    };
                    col.set_block_generated(lx, wy, lz, block);
                }
            }
        }

        ensure_lava_baseline(&mut col, self.seed, cx, cz, palette);
        place_nether_ore_veins(&mut col, self.seed, cx, cz, palette);
        self.decorate_biome_surfaces(&mut col, cx, cz, palette);
        place_glowstone_clusters(&mut col, self.seed, cx, cz, palette);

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

    /// Heuristic-path surface pass: paints the top solid block of every
    /// column (and a few blocks below it) with the biome surface block —
    /// nylium in the forests, soul sand in the valley, basalt/blackstone
    /// in the deltas, occasional gravel patches in the wastes — and grows
    /// short basalt columns in basalt deltas. Deterministic per seed:
    /// every choice comes from a chunk-positional stream.
    fn decorate_biome_surfaces(
        &self,
        col: &mut ChunkColumn,
        cx: i32,
        cz: i32,
        palette: &NetherBlockPalette,
    ) {
        let base_x = cx * 16;
        let base_z = cz * 16;
        let mut rng = Xoroshiro128PlusPlus::from_seed(self.seed).fork_positional(cx, 7919, cz);
        for lx in 0..16usize {
            for lz in 0..16usize {
                let wx = base_x + lx as i32;
                let wz = base_z + lz as i32;
                let Some(surface_y) = surface_y_of(col, lx, lz, palette) else {
                    continue;
                };
                // Only paint truly exposed ground (air above), never cave
                // floors under lava lakes or the underside of ceilings.
                if col.get_block(lx, surface_y + 1, lz) != palette.air {
                    continue;
                }
                let biome = self.biome_at(wx, wz);
                let paint = |col: &mut ChunkColumn, y: i32, block: u16| {
                    if y > 4 {
                        col.set_block_generated(lx, y, lz, block);
                    }
                };
                match biome {
                    NetherBiome::CrimsonForest => paint(col, surface_y, palette.crimson_nylium),
                    NetherBiome::WarpedForest => paint(col, surface_y, palette.warped_nylium),
                    NetherBiome::SoulSandValley => {
                        paint(col, surface_y, palette.soul_sand);
                        paint(col, surface_y - 1, palette.soul_sand);
                        paint(col, surface_y - 2, palette.soul_sand);
                    }
                    NetherBiome::BasaltDeltas => {
                        paint(col, surface_y, palette.basalt);
                        paint(col, surface_y - 1, palette.blackstone);
                        paint(col, surface_y - 2, palette.basalt);
                        // Basalt columns rising from the delta floor
                        // (vanilla `basalt_columns` flavour, 1x1 subset).
                        if rng.next_int_bounded(96) == 0 {
                            let height = 3 + rng.next_int_bounded(5) as i32;
                            for dy in 1..=height {
                                let block = if dy % 2 == 0 {
                                    palette.blackstone
                                } else {
                                    palette.basalt
                                };
                                paint(col, surface_y + dy, block);
                            }
                        }
                    }
                    NetherBiome::NetherWastes => {
                        if rng.next_int_bounded(24) == 0 {
                            paint(col, surface_y, palette.gravel);
                        }
                    }
                }
            }
        }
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
        // Glowstone clusters embed into the ceiling rock on both paths;
        // the replaceable-set guard leaves bedrock/ores (and synthetic
        // all-bedrock datapack fixtures) untouched.
        place_glowstone_clusters(&mut col, self.seed, cx, cz, palette);
        place_nether_ore_veins(&mut col, self.seed, cx, cz, palette);
        col
    }
}

/// Highest exposed terrain block in a column: the topmost non-air,
/// non-lava, non-bedrock block with air directly above it, searching
/// below the ceiling band. `None` for lava-lake / void columns.
fn surface_y_of(
    col: &ChunkColumn,
    lx: usize,
    lz: usize,
    palette: &NetherBlockPalette,
) -> Option<i32> {
    (5..=117).rev().find(|&y| {
        let block = col.get_block(lx, y, lz);
        block != palette.air
            && block != palette.lava
            && block != palette.bedrock
            && col.get_block(lx, y + 1, lz) == palette.air
    })
}

/// Guarantees the lava-ocean baseline: the density field only opens
/// below [`NETHER_LAVA_LEVEL`] in some regions, so a chunk with no
/// lava at/below that level deterministically gains a small 3x3 lake
/// (floor at Y 28, surface at Y 31) at a chunk-seeded position.
/// Chunks that already have lava are untouched.
fn ensure_lava_baseline(
    col: &mut ChunkColumn,
    seed: i64,
    cx: i32,
    cz: i32,
    palette: &NetherBlockPalette,
) {
    if palette.lava == palette.air {
        return;
    }
    let has_lava = (6..=NETHER_LAVA_LEVEL).any(|y| {
        (0..16usize)
            .flat_map(|z| (0..16usize).map(move |x| (x, z)))
            .any(|(x, z)| col.get_block(x, y, z) == palette.lava)
    });
    if has_lava {
        return;
    }
    let mut rng = Xoroshiro128PlusPlus::from_seed(seed).fork_positional(cx, 31_317, cz);
    let center_lx = 4 + rng.next_int_bounded(8) as i32;
    let center_lz = 4 + rng.next_int_bounded(8) as i32;
    for dx in -1..=1i32 {
        for dz in -1..=1i32 {
            if dx != 0 && dz != 0 && rng.next_int_bounded(2) == 0 {
                continue;
            }
            let (lx, lz) = ((center_lx + dx) as usize, (center_lz + dz) as usize);
            if col.get_block(lx, 28, lz) != palette.bedrock {
                col.set_block_generated(lx, 28, lz, palette.netherrack);
            }
            for y in 29..=NETHER_LAVA_LEVEL {
                if col.get_block(lx, y, lz) != palette.bedrock {
                    col.set_block_generated(lx, y, lz, palette.lava);
                }
            }
        }
    }
}

/// Scatters deterministic nether ore veins (quartz, gold, ancient
/// debris) through existing netherrack. The in-loop noise thresholds
/// rarely fire (the sampled range seldom reaches them), so veins are
/// placed explicitly: per chunk, a positional stream picks vein
/// anchors and short random-walk blobs, replacing netherrack only —
/// bedrock, fluids and previously placed blocks are never touched.
fn place_nether_ore_veins(
    col: &mut ChunkColumn,
    seed: i64,
    cx: i32,
    cz: i32,
    palette: &NetherBlockPalette,
) {
    let mut rng = Xoroshiro128PlusPlus::from_seed(seed).fork_positional(cx, 57_011, cz);
    // (ore block, vein count, min Y, max Y, max vein size)
    let veins: [(u16, u32, i32, i32, u32); 3] = [
        (palette.nether_quartz_ore, 12, 10, 110, 5),
        (palette.nether_gold_ore, 6, 10, 110, 4),
        (palette.ancient_debris, 2, 8, 22, 2),
    ];
    for (ore, count, min_y, max_y, max_size) in veins {
        if ore == palette.air {
            continue;
        }
        for _ in 0..count {
            let Some((mut x, mut y, mut z)) = (0..40).find_map(|_| {
                let lx = rng.next_int_bounded(16) as usize;
                let lz = rng.next_int_bounded(16) as usize;
                let wy = min_y + rng.next_int_bounded((max_y - min_y + 1) as u32) as i32;
                (col.get_block(lx, wy, lz) == palette.netherrack).then_some((lx, wy, lz))
            }) else {
                continue;
            };
            let size = 1 + rng.next_int_bounded(max_size);
            for _ in 0..size {
                if col.get_block(x, y, z) == palette.netherrack {
                    col.set_block_generated(x, y, z, ore);
                }
                // Random-walk step inside the chunk.
                match rng.next_int_bounded(6) {
                    0 if x > 0 => x -= 1,
                    1 if x < 15 => x += 1,
                    2 if y > min_y => y -= 1,
                    3 if y < max_y => y += 1,
                    4 if z > 0 => z -= 1,
                    5 if z < 15 => z += 1,
                    _ => {}
                }
            }
        }
    }
}

/// Whether `block` is plain nether terrain a glowstone cluster may
/// replace (never bedrock, ores, or fluids).
fn is_cluster_replaceable(block: u16, palette: &NetherBlockPalette) -> bool {
    block == palette.netherrack
        || block == palette.basalt
        || block == palette.blackstone
        || block == palette.soul_sand
        || block == palette.crimson_nylium
        || block == palette.warped_nylium
}

/// Places 2–4 deterministic glowstone clusters per chunk, anchored on
/// ceiling rock between [`GLOWSTONE_MIN_Y`] and [`GLOWSTONE_MAX_Y`]:
/// each cluster replaces a small blob of existing terrain and always
/// protrudes one block into the air below its anchor, so clusters are
/// visible even when the ceiling is thin.
fn place_glowstone_clusters(
    col: &mut ChunkColumn,
    seed: i64,
    cx: i32,
    cz: i32,
    palette: &NetherBlockPalette,
) {
    if palette.glowstone == palette.air {
        return;
    }
    let mut rng = Xoroshiro128PlusPlus::from_seed(seed).fork_positional(cx, 104_729, cz);
    let clusters = 2 + rng.next_int_bounded(3);
    for _ in 0..clusters {
        let lx = 2 + rng.next_int_bounded(12) as usize;
        let lz = 2 + rng.next_int_bounded(12) as usize;
        let Some(anchor_y) = (GLOWSTONE_MIN_Y..=GLOWSTONE_MAX_Y)
            .rev()
            .find(|&y| is_cluster_replaceable(col.get_block(lx, y, lz), palette))
        else {
            continue;
        };
        // Blob: anchor plus orthogonal neighbours at the anchor level and
        // one block below, kept only where terrain already exists.
        let blob = [
            (0, 0, 0),
            (1, 0, 0),
            (-1, 0, 0),
            (0, 0, 1),
            (0, 0, -1),
            (0, -1, 0),
            (1, -1, 0),
            (0, -1, 1),
        ];
        for (dx, dy, dz) in blob {
            let (tx, tz) = (lx as i32 + dx, lz as i32 + dz);
            if !(0..16).contains(&tx) || !(0..16).contains(&tz) {
                continue;
            }
            let ty = anchor_y + dy;
            let current = col.get_block(tx as usize, ty, tz as usize);
            if is_cluster_replaceable(current, palette) {
                col.set_block_generated(tx as usize, ty, tz as usize, palette.glowstone);
            }
        }
        // Guaranteed protruding tip under the anchor.
        let below = col.get_block(lx, anchor_y - 1, lz);
        if below == palette.air {
            col.set_block_generated(lx, anchor_y - 1, lz, palette.glowstone);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world_core::test_support::synthetic_26_3_test_provider;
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

    fn count_block(col: &ChunkColumn, want: u16) -> usize {
        (0..128)
            .flat_map(|y| (0..16usize).flat_map(move |z| (0..16usize).map(move |x| (x, y, z))))
            .filter(|&(x, y, z)| col.get_block(x, y, z) == want)
            .count()
    }

    #[test]
    fn nether_generation_is_deterministic_per_seed() {
        let palette = NetherBlockPalette::default();
        let a = VanillaNetherGenerator::new(42).generate_chunk(3, -2, &palette);
        let b = VanillaNetherGenerator::new(42).generate_chunk(3, -2, &palette);
        let c = VanillaNetherGenerator::new(43).generate_chunk(3, -2, &palette);
        assert_eq!(chunk_hash(&a), chunk_hash(&b));
        assert_ne!(chunk_hash(&a), chunk_hash(&c));
    }

    #[test]
    fn nether_generation_has_lava_ocean_glowstone_and_ores() {
        let palette = NetherBlockPalette::default();
        let generator = VanillaNetherGenerator::new(42);
        let (mut lava, mut glow, mut quartz, mut debris) = (0, 0, 0, 0);
        for cx in -2..2 {
            for cz in -2..2 {
                let col = generator.generate_chunk(cx, cz, &palette);
                lava += count_block(&col, palette.lava);
                glow += count_block(&col, palette.glowstone);
                quartz += count_block(&col, palette.nether_quartz_ore);
                debris += count_block(&col, palette.ancient_debris);
            }
        }
        assert!(lava > 0, "no lava ocean blocks generated");
        assert!(glow > 0, "no glowstone clusters generated");
        assert!(quartz > 0, "no nether quartz ore generated");
        assert!(debris > 0, "no ancient debris generated");
    }

    #[test]
    fn missing_material_rule_file_is_an_error_not_silent_netherrack() {
        let provider = synthetic_26_3_test_provider();
        let mut pack = synthetic_pack();
        pack.material_rules.remove("minecraft:nether");
        assert!(VanillaNetherGenerator::from_datapack_checked(5, &pack, &provider).is_err());
    }
}
