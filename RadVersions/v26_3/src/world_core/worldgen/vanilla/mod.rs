//! Vanilla Minecraft 26.3 Overworld terrain, biome, cave, aquifer, surface-rule, and ore generator.

pub mod aquifer;
pub mod biome;
#[allow(missing_docs)]
pub mod biome_ids;
pub mod carver;
pub mod datapack;
pub mod density;
pub mod density_json;
pub mod end;
pub mod features;
pub mod loot_functions;
pub mod nether;
pub mod noise;
pub mod oracle;
pub mod random;
pub mod structures;
pub mod surface;

use biome::{ClimatePoint, OverworldBiomeTable, VanillaBiome, lookup_biome};
use density::{CubicSpline, DensityFunction, NoiseChunk};
use noise::{BlendedNoise, NormalNoise};
use random::Xoroshiro128PlusPlus;

use crate::world_core::anvil::{ChunkColumn, ChunkSection, MIN_WORLD_Y};
use crate::world_core::worldgen::OVERWORLD_SECTIONS;

/// Vanilla Overworld sea level for Minecraft 26.3.
pub const SEA_LEVEL: i32 = 63;

/// Number of vertical blocks in an Overworld column (`height`).
const COLUMN_HEIGHT: usize = OVERWORLD_SECTIONS * 16;

/// Horizontal lattice extent of the 3D blended-noise cache (`16 / 4 + 1`).
const BLENDED_LATTICE_XZ: usize = 5;
/// Vertical lattice extent of the 3D blended-noise cache (`384 / 8 + 1`).
const BLENDED_LATTICE_Y: usize = 49;

/// Chunk-sized lattice of the 3D blended-noise term, sampled on the same
/// `4 x 8 x 4` cell grid as [`NoiseChunk`] and trilinearly interpolated per
/// block. Grid-aligned positions reproduce the direct sample exactly.
struct BlendedLattice {
    values: Box<[f64; BLENDED_LATTICE_XZ * BLENDED_LATTICE_XZ * BLENDED_LATTICE_Y]>,
}

impl BlendedLattice {
    fn index(gx: usize, gy: usize, gz: usize) -> usize {
        (gx * BLENDED_LATTICE_XZ + gz) * BLENDED_LATTICE_Y + gy
    }

    /// Trilinearly interpolates the lattice at chunk-local `(lx, wy, lz)`.
    fn sample(&self, lx: usize, wy: i32, lz: usize) -> f64 {
        let gx = lx / 4;
        let gz = lz / 4;
        let fx = (lx % 4) as f64 / 4.0;
        let fz = (lz % 4) as f64 / 4.0;
        let dy = (wy - MIN_WORLD_Y).max(0) as usize;
        let gy = (dy / 8).min(BLENDED_LATTICE_Y - 2);
        let fy = (dy % 8) as f64 / 8.0;

        let at = |x: usize, y: usize, z: usize| self.values[Self::index(x, y, z)];
        let c000 = at(gx, gy, gz);
        let c100 = at(gx + 1, gy, gz);
        let c010 = at(gx, gy + 1, gz);
        let c110 = at(gx + 1, gy + 1, gz);
        let c001 = at(gx, gy, gz + 1);
        let c101 = at(gx + 1, gy, gz + 1);
        let c011 = at(gx, gy + 1, gz + 1);
        let c111 = at(gx + 1, gy + 1, gz + 1);

        let x00 = c000 + fx * (c100 - c000);
        let x10 = c010 + fx * (c110 - c010);
        let x01 = c001 + fx * (c101 - c001);
        let x11 = c011 + fx * (c111 - c011);

        let y0 = x00 + fy * (x10 - x00);
        let y1 = x01 + fy * (x11 - x01);
        y0 + fz * (y1 - y0)
    }
}

thread_local! {
    /// Free-list of per-chunk column-density scratch buffers (8.19), one
    /// stack per thread so rayon workers reuse their own allocation
    /// instead of zero-allocating ~768 KiB per chunk. The stack (rather
    /// than a single buffer) also keeps `generate_chunk` safe if it is
    /// ever re-entered on the same thread: a nested call pops a second
    /// buffer. Holds at most a few buffers per thread.
    static COLUMN_DENSITY_SCRATCH: std::cell::RefCell<Vec<Vec<f64>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Takes a `256 * COLUMN_HEIGHT` scratch buffer from this thread's
/// free-list, allocating one only when the list is empty.
fn take_column_density_scratch() -> Vec<f64> {
    let mut buffer = COLUMN_DENSITY_SCRATCH
        .with(|scratch| scratch.borrow_mut().pop())
        .unwrap_or_default();
    // Every element is overwritten by the columns pass before it is read;
    // `resize` only zero-fills when growing a fresh/undersized buffer.
    buffer.resize(256 * COLUMN_HEIGHT, 0.0);
    buffer
}

/// Returns a scratch buffer to this thread's free-list (capped so idle
/// workers do not retain unbounded buffers).
fn return_column_density_scratch(buffer: Vec<f64>) {
    COLUMN_DENSITY_SCRATCH.with(|scratch| {
        let mut free_list = scratch.borrow_mut();
        if free_list.len() < 4 {
            // Keep the length: the next take resizes to the same size, so
            // no re-zeroing of the reused allocation happens.
            free_list.push(buffer);
        }
    });
}

/// Evaluates a piecewise-linear spline over sorted `(x, y)` control points.
#[must_use]
pub fn piecewise_spline(x: f64, points: &[(f64, f64)]) -> f64 {
    if points.is_empty() {
        return 0.0;
    }
    if x <= points[0].0 {
        return points[0].1;
    }
    for win in points.windows(2) {
        let (x0, y0) = win[0];
        let (x1, y1) = win[1];
        if x <= x1 {
            let t = if (x1 - x0).abs() < f64::EPSILON {
                0.0
            } else {
                (x - x0) / (x1 - x0)
            };
            return y0 + (y1 - y0) * t;
        }
    }
    points[points.len() - 1].1
}

/// Computes vanilla/Pumpkin `peaks_and_valleys` from `weirdness`.
#[must_use]
pub fn peaks_and_valleys(weirdness: f64) -> f64 {
    1.0 - (3.0 * weirdness.abs() - 1.0).abs()
}

/// Block palette used by [`VanillaOverworldGenerator`].
#[derive(Debug, Clone, Copy)]
pub struct VanillaBlockPalette {
    pub air: u16,
    pub bedrock: u16,
    pub stone: u16,
    pub deepslate: u16,
    pub dirt: u16,
    pub grass_block: u16,
    pub sand: u16,
    pub terracotta: u16,
    pub snow_block: u16,
    pub water: u16,
    pub lava: u16,
    pub coal_ore: u16,
    pub copper_ore: u16,
    pub iron_ore: u16,
    pub gold_ore: u16,
    pub redstone_ore: u16,
    pub lapis_ore: u16,
    pub diamond_ore: u16,
    pub emerald_ore: u16,
    pub deepslate_coal_ore: u16,
    pub deepslate_copper_ore: u16,
    pub deepslate_iron_ore: u16,
    pub deepslate_gold_ore: u16,
    pub deepslate_redstone_ore: u16,
    pub deepslate_lapis_ore: u16,
    pub deepslate_diamond_ore: u16,
    pub deepslate_emerald_ore: u16,
    /// Decoration palette resolved from the same worldgen source.
    pub features: features::FeaturePalette,
    /// Structure palette resolved from the same worldgen source.
    pub structures: structures::StructurePalette,
    /// Biome registry IDs resolved from the same worldgen source.
    pub biomes: biome_ids::BiomeIds,
}

impl Default for VanillaBlockPalette {
    fn default() -> Self {
        Self {
            air: 0,
            bedrock: 1,
            stone: 2,
            deepslate: 3,
            dirt: 4,
            grass_block: 5,
            sand: 6,
            terracotta: 7,
            snow_block: 8,
            water: 9,
            lava: 10,
            coal_ore: 11,
            copper_ore: 12,
            iron_ore: 13,
            gold_ore: 14,
            redstone_ore: 15,
            lapis_ore: 16,
            diamond_ore: 17,
            emerald_ore: 18,
            deepslate_coal_ore: 19,
            deepslate_copper_ore: 20,
            deepslate_iron_ore: 21,
            deepslate_gold_ore: 22,
            deepslate_redstone_ore: 23,
            deepslate_lapis_ore: 24,
            deepslate_diamond_ore: 25,
            deepslate_emerald_ore: 26,
            features: features::FeaturePalette::default(),
            structures: structures::StructurePalette::default(),
            biomes: biome_ids::BiomeIds::default(),
        }
    }
}

impl VanillaBlockPalette {
    #[must_use]
    pub fn from_worldgen(pal: &crate::world_core::worldgen::WorldgenPalette) -> Self {
        Self {
            air: pal.air,
            bedrock: pal.bedrock,
            stone: pal.stone,
            deepslate: pal.deepslate,
            dirt: pal.dirt,
            grass_block: pal.grass_block,
            sand: pal.sand,
            terracotta: pal.terracotta,
            snow_block: pal.snow_block,
            water: pal.water,
            lava: pal.lava,
            coal_ore: pal.coal_ore,
            copper_ore: pal.copper_ore,
            iron_ore: pal.iron_ore,
            gold_ore: pal.gold_ore,
            redstone_ore: pal.redstone_ore,
            lapis_ore: pal.lapis_ore,
            diamond_ore: pal.diamond_ore,
            emerald_ore: pal.emerald_ore,
            deepslate_coal_ore: pal.deepslate_coal_ore,
            deepslate_copper_ore: pal.deepslate_copper_ore,
            deepslate_iron_ore: pal.deepslate_iron_ore,
            deepslate_gold_ore: pal.deepslate_gold_ore,
            deepslate_redstone_ore: pal.deepslate_redstone_ore,
            deepslate_lapis_ore: pal.deepslate_lapis_ore,
            deepslate_diamond_ore: pal.deepslate_diamond_ore,
            deepslate_emerald_ore: pal.deepslate_emerald_ore,
            features: features::FeaturePalette::from_worldgen(pal),
            structures: structures::StructurePalette::from_worldgen(pal),
            biomes: pal.biomes,
        }
    }
}

/// Resolved 6D climate density functions from `noise_settings/overworld.json`.
#[derive(Debug, Clone)]
struct ClimateRouter {
    temperature: DensityFunction,
    humidity: DensityFunction,
    continentalness: DensityFunction,
    erosion: DensityFunction,
    depth: DensityFunction,
    weirdness: DensityFunction,
}

/// Y-independent climate components of one column, sampled once and reused
/// for every Y in that column. Only `depth` depends on Y, so it stays
/// per-position.
#[derive(Clone, Copy)]
struct Climate2D {
    temperature: f64,
    humidity: f64,
    continentalness: f64,
    erosion: f64,
    weirdness: f64,
}

impl Climate2D {
    fn sample(router: &ClimateRouter, wx: i32, wy: i32, wz: i32) -> Self {
        Self {
            temperature: router.temperature.compute(wx, wy, wz),
            humidity: router.humidity.compute(wx, wy, wz),
            continentalness: router.continentalness.compute(wx, wy, wz),
            erosion: router.erosion.compute(wx, wy, wz),
            weirdness: router.weirdness.compute(wx, wy, wz),
        }
    }

    fn with_depth(self, router: &ClimateRouter, wx: i32, wy: i32, wz: i32) -> ClimatePoint {
        ClimatePoint {
            temperature: self.temperature,
            humidity: self.humidity,
            continentalness: self.continentalness,
            erosion: self.erosion,
            depth: router.depth.compute(wx, wy, wz),
            weirdness: self.weirdness,
        }
    }
}

/// Dimension-type window loaded from `worldgen/dimension_type/*.json`.
///
/// The three-variant [`DimensionId`](super::DimensionId) enum stays the
/// dispatch key for the built-in dimensions this round (WG-10 remainder:
/// dimensions are not fully data-driven yet); this type only carries the
/// vertical window the pack declares for a known dimension. Generation still
/// uses the compiled Overworld window, so a custom `height` is attached and
/// reported but not applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DimensionTypeData {
    /// Lowest block Y of the dimension.
    pub min_y: i32,
    /// Height in blocks.
    pub height: i32,
    /// Logical height used by portals and respawns.
    pub logical_height: i32,
}

impl DimensionTypeData {
    /// Built-in Overworld window.
    pub const OVERWORLD: Self = Self {
        min_y: -64,
        height: 384,
        logical_height: 384,
    };
    /// Built-in Nether window.
    pub const NETHER: Self = Self {
        min_y: 0,
        height: 256,
        logical_height: 128,
    };
    /// Built-in End window.
    pub const END: Self = Self {
        min_y: 0,
        height: 256,
        logical_height: 256,
    };

    /// Compiled fallback for `dimension`.
    #[must_use]
    pub const fn for_dimension(dimension: super::DimensionId) -> Self {
        match dimension {
            super::DimensionId::Overworld => Self::OVERWORLD,
            super::DimensionId::Nether => Self::NETHER,
            super::DimensionId::End => Self::END,
        }
    }

    /// Window declared by `pack` for `dimension`, falling back per field to
    /// the compiled value when the pack is absent or omits it.
    #[must_use]
    pub fn from_datapack(pack: &datapack::VanillaDatapack, dimension: super::DimensionId) -> Self {
        let base = Self::for_dimension(dimension);
        let Some(declared) = pack.dimension_type_for(dimension.resource_name()) else {
            return base;
        };
        Self {
            min_y: declared.min_y.unwrap_or(base.min_y),
            height: declared.height.unwrap_or(base.height),
            logical_height: declared.logical_height.unwrap_or(base.logical_height),
        }
    }
}

/// Dimension-type data for every built-in dimension, loaded once from a
/// datapack. The enum remains the key; see [`DimensionTypeData`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DimensionRegistry {
    overworld: DimensionTypeData,
    nether: DimensionTypeData,
    end: DimensionTypeData,
}

impl DimensionRegistry {
    /// Loads the window of each known dimension from `pack` (compiled
    /// fallbacks where the pack has no entry).
    #[must_use]
    pub fn from_datapack(pack: &datapack::VanillaDatapack) -> Self {
        Self {
            overworld: DimensionTypeData::from_datapack(pack, super::DimensionId::Overworld),
            nether: DimensionTypeData::from_datapack(pack, super::DimensionId::Nether),
            end: DimensionTypeData::from_datapack(pack, super::DimensionId::End),
        }
    }

    /// Window attached to `dimension`.
    #[must_use]
    pub const fn get(&self, dimension: super::DimensionId) -> DimensionTypeData {
        match dimension {
            super::DimensionId::Overworld => self.overworld,
            super::DimensionId::Nether => self.nether,
            super::DimensionId::End => self.end,
        }
    }
}

impl Default for DimensionRegistry {
    fn default() -> Self {
        Self {
            overworld: DimensionTypeData::OVERWORLD,
            nether: DimensionTypeData::NETHER,
            end: DimensionTypeData::END,
        }
    }
}

/// Datapack-derived random-spread grid for one structure kind.
///
/// Resolved from `worldgen/structure_set/*.json` (spacing, separation and
/// salt); the built-in tables in `structures.rs` remain the fallback when the
/// pack defines no set for the kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StructureGridPlacement {
    /// Grid cell size in chunks.
    pub spacing: i32,
    /// Minimum gap between neighbouring starts, in chunks.
    pub separation: i32,
    /// Per-set salt mixed into the region seed.
    pub salt: u64,
}

/// Structure kind a coverage-ledger id maps to, if it is generated here.
fn structure_kind_for_id(id: &str) -> Option<structures::StructureKind> {
    structures::STRUCTURE_COVERAGE
        .iter()
        .find_map(|(name, coverage)| {
            if *name != id {
                return None;
            }
            match coverage {
                structures::StructureCoverage::Generated(kind)
                | structures::StructureCoverage::Extension(kind, _) => Some(*kind),
                _ => None,
            }
        })
}

/// Resolves per-kind random-spread grids from the datapack's structure sets.
///
/// Only `random_spread` placements with both `spacing` and `separation` are
/// wired; concentric-ring sets (strongholds) and spacing-1 frequency sets keep
/// their dedicated built-in paths. The first set naming a kind wins (sets are
/// visited in key order, so this is deterministic).
fn structure_placement_from_datapack(
    pack: &datapack::VanillaDatapack,
) -> Vec<(structures::StructureKind, StructureGridPlacement)> {
    let mut out: Vec<(structures::StructureKind, StructureGridPlacement)> = Vec::new();
    for set in pack.structure_sets.values() {
        let placement = &set.placement;
        if !placement.kind.is_empty() && !placement.kind.ends_with("random_spread") {
            continue;
        }
        let (Some(spacing), Some(separation)) = (placement.spacing, placement.separation) else {
            continue;
        };
        if spacing <= 0 || separation < 0 || separation >= spacing {
            continue;
        }
        let grid = StructureGridPlacement {
            spacing,
            separation,
            salt: u64::from(placement.salt),
        };
        for weighted in &set.structures {
            let Some(kind) = structure_kind_for_id(&weighted.structure) else {
                continue;
            };
            if !out.iter().any(|(existing, _)| *existing == kind) {
                out.push((kind, grid));
            }
        }
    }
    out
}

/// Resolves each structure's allowed biomes from its JSON `biomes` list and
/// the `has_structure/*` biome tags (nested tag references followed with a
/// depth cap and duplicate filtering).
fn structure_biomes_from_datapack(pack: &datapack::VanillaDatapack) -> Vec<(String, Vec<String>)> {
    fn collect_tag(
        pack: &datapack::VanillaDatapack,
        tag: &str,
        depth: usize,
        out: &mut Vec<String>,
    ) {
        if depth == 0 {
            return;
        }
        let Some(values) = pack.structure_biome_tag(tag) else {
            return;
        };
        for value in values {
            if let Some(nested) = value.strip_prefix('#') {
                collect_tag(pack, nested, depth - 1, out);
            } else if !out.iter().any(|existing| existing == value) {
                out.push(value.clone());
            }
        }
    }

    let mut out = Vec::new();
    for (id, def) in &pack.structure_defs {
        let Some(biomes) = &def.biomes else {
            continue;
        };
        let mut resolved = Vec::new();
        for entry in biomes.entries() {
            if let Some(tag) = entry.strip_prefix('#') {
                collect_tag(pack, tag, 8, &mut resolved);
            } else if !resolved.iter().any(|existing| existing == entry) {
                resolved.push(entry.to_owned());
            }
        }
        if !resolved.is_empty() {
            out.push((id.clone(), resolved));
        }
    }
    out
}

/// Pure-Rust vanilla Overworld chunk generator (`Y = -64..320`, sea level `64`).
#[derive(Debug, Clone)]
pub struct VanillaOverworldGenerator {
    seed: i64,
    /// Base positional factory for the surface-depth random draw.
    surface_depth_random: Xoroshiro128PlusPlus,
    /// Surface-depth noise: `minecraft:surface` seeded but with fixed unit
    /// amplitudes (vanilla's surface system uses its own noise instance).
    surface_depth_noise: Option<NormalNoise>,
    temperature: NormalNoise,
    humidity: NormalNoise,
    continentalness: NormalNoise,
    erosion: NormalNoise,
    weirdness: NormalNoise,
    cave_cheese: NormalNoise,
    cave_spaghetti: NormalNoise,
    cave_noodle: NormalNoise,
    aquifer_barrier: NormalNoise,
    aquifer_fluid_level_floodedness: NormalNoise,
    aquifer_fluid_level_spread: NormalNoise,
    aquifer_lava: NormalNoise,
    ore_noise: NormalNoise,
    blended: BlendedNoise,
    final_density: DensityFunction,
    /// `true` when `final_density` is the resolved vanilla noise router.
    datapack_density: bool,
    /// Resolved `chunk_surface_level`/`preliminary_surface_level` density
    /// function: separates sky water from aquifers and feeds the aquifer.
    preliminary_surface_level: Option<DensityFunction>,
    /// Resolved 6D climate functions from the datapack noise router.
    climate_router: Option<ClimateRouter>,
    /// Biome parameter table (a real report when configured, hand-built otherwise).
    biome_table: OverworldBiomeTable,
    /// Resolved surface rule tree (`material_rule`), when the datapack provides it.
    surface_rule: Option<surface::SurfaceRule>,
    /// Noise fields referenced by the surface rule.
    surface_noises: std::collections::BTreeMap<String, NormalNoise>,
    /// Biome temperatures (`worldgen/biome/*.json`) keyed by biome resource
    /// name, consumed by the surface rule `temperature` condition.
    biome_temperatures: std::collections::BTreeMap<String, f32>,
    /// Structure templates resolved to block state IDs, keyed by template path.
    structure_templates: std::collections::BTreeMap<String, structures::ResolvedStructureTemplate>,
    /// Data-driven placed ore features per biome (empty without datapack support).
    feature_set: features::VanillaFeatureSet,
    /// Parsed configured carvers (`worldgen/carver/*.json`) keyed by
    /// `minecraft:<path>`, ready for the carving stage.
    configured_carvers: std::collections::BTreeMap<String, carver::ConfiguredCarver>,
    /// Whether the data-driven placed-feature ore pass replaces the heuristic
    /// ore path. Off by default: the pass has no oracle evidence of parity
    /// yet (the `oracle-worldgen` comparator needs a vanilla `.mca` world that
    /// is not checked in), so it stays opt-in through
    /// [`Self::with_data_driven_features`] until exact vanilla RNG parity is
    /// proven. When enabled, biomes without resolved ore features keep the
    /// heuristic pass, so an incomplete resolved set never suppresses ores
    /// wholesale.
    data_driven_features: bool,
    /// Provider-resolved `minecraft:leaf_litter` state, used to override the
    /// decoration palette's fallback when running from the datapack.
    leaf_litter_state: Option<u16>,
    /// Provider-resolved decoration palette (Wave 20 A3 wiring): only
    /// populated on the datapack path, where the registry provider is
    /// available at construction but not at decoration time.
    resolved_decorations: Option<features::FeaturePalette>,
    /// Whether the statistical worm carver runs. Off by default until its
    /// oracle A/B supports enabling it (the vanilla seed chain is unknown,
    /// so starts are statistically distributed but misplaced).
    statistical_carvers: bool,
    /// Dimension-type window attached from `worldgen/dimension_type`.
    dimension_type: DimensionTypeData,
    /// Per-kind random-spread grids resolved from `worldgen/structure_set`.
    ///
    /// Empty without a datapack. The reference gate consumes them; block
    /// stamping still resolves through `structures.rs`'s own placement until
    /// that module accepts external candidates (WG-09 remainder), so built-in
    /// starts are always kept as well.
    structure_placement: Vec<(structures::StructureKind, StructureGridPlacement)>,
    /// Biome bindings per structure id, resolved from structure JSON and
    /// `has_structure/*` tags.
    structure_biomes: Vec<(String, Vec<String>)>,
}

impl VanillaOverworldGenerator {
    /// Initializes all deterministic noise samplers and Overworld density functions from `seed`.
    #[must_use]
    pub fn new(seed: i64) -> Self {
        let rng = Xoroshiro128PlusPlus::from_seed(seed);
        let fork = |name: &str| rng.fork_with_name(name);
        // Noise parameters from worldgen.json (Minecraft 1.20.3 / 26.3)
        // Temperature: firstOctave=-10, 6 amplitudes
        let temperature = NormalNoise::new(
            &mut fork("minecraft:temperature"),
            -10,
            &[1.5, 0.0, 1.0, 0.0, 0.0, 0.0],
        );
        // Humidity derived from vegetation: firstOctave=-8, 6 amplitudes
        let humidity = NormalNoise::new(
            &mut fork("minecraft:humidity"),
            -8,
            &[1.0, 1.0, 0.0, 0.0, 0.0, 0.0],
        );
        // Continentalness: firstOctave=-9, 9 amplitudes
        let continentalness = NormalNoise::new(
            &mut fork("minecraft:continentalness"),
            -9,
            &[1.0, 1.0, 2.0, 2.0, 2.0, 1.0, 1.0, 1.0, 1.0],
        );
        // Erosion: firstOctave=-9, 5 amplitudes
        let erosion = NormalNoise::new(
            &mut fork("minecraft:erosion"),
            -9,
            &[1.0, 1.0, 0.0, 1.0, 1.0],
        );
        // Weirdness: firstOctave=-9, 6 amplitudes (used for biome climate and terrain peaks/valleys)
        let weirdness = NormalNoise::new(
            &mut fork("minecraft:weirdness"),
            -9,
            &[1.0, 1.0, 1.0, 1.0, 1.0, 1.0],
        );
        // Cave cheese: firstOctave=-8, 9 amplitudes
        let cave_cheese = NormalNoise::new(
            &mut fork("minecraft:cave_cheese"),
            -8,
            &[0.5, 1.0, 2.0, 1.0, 2.0, 1.0, 0.0, 2.0, 0.0],
        );
        // Cave spaghetti: firstOctave=-6, 2 amplitudes
        let cave_spaghetti =
            NormalNoise::new(&mut fork("minecraft:cave_spaghetti"), -6, &[1.0, 1.0]);
        // Cave noodle: firstOctave=-5, 2 amplitudes
        let cave_noodle = NormalNoise::new(&mut fork("minecraft:cave_noodle"), -5, &[1.0, 1.0]);
        // Aquifer barrier: firstOctave=-6, 2 amplitudes
        let aquifer_barrier =
            NormalNoise::new(&mut fork("minecraft:aquifer_barrier"), -6, &[1.0, 0.5]);
        // Aquifer fluid level floodedness: firstOctave=-6, 2 amplitudes
        let aquifer_fluid_level_floodedness = NormalNoise::new(
            &mut fork("minecraft:aquifer_fluid_level_floodedness"),
            -6,
            &[1.0, 1.0],
        );
        // Aquifer fluid level spread: firstOctave=-6, 2 amplitudes
        let aquifer_fluid_level_spread = NormalNoise::new(
            &mut fork("minecraft:aquifer_fluid_level_spread"),
            -6,
            &[1.0, 1.0],
        );
        // Aquifer lava: firstOctave=-4, 1 amplitude
        let aquifer_lava = NormalNoise::new(&mut fork("minecraft:aquifer_lava"), -4, &[1.0]);
        // Ore noise: firstOctave=-4, 2 amplitudes
        let ore_noise = NormalNoise::new(&mut fork("minecraft:ore_vein_a"), -4, &[1.0, 1.0]);
        // Blended noise for 3D terrain features
        let blended = BlendedNoise::new(&mut fork("minecraft:blended_noise"));

        let cont_df = DensityFunction::Noise(continentalness.clone(), 0.25, 0.0);
        let offset_df = DensityFunction::Spline(Box::new(cont_df), CubicSpline::overworld_offset());
        let y_grad = DensityFunction::YClampedGradient {
            from_y: -64,
            to_y: 320,
            from_value: 1.5,
            to_value: -1.5,
        };
        let final_density = DensityFunction::Interpolated(Box::new(DensityFunction::Add(
            Box::new(y_grad),
            Box::new(offset_df),
        )));

        Self {
            seed,
            surface_depth_random: Xoroshiro128PlusPlus::from_seed(seed).fork_positional_factory(),
            surface_depth_noise: None,
            temperature,
            humidity,
            continentalness,
            erosion,
            weirdness,
            cave_cheese,
            cave_spaghetti,
            cave_noodle,
            aquifer_barrier,
            aquifer_fluid_level_floodedness,
            aquifer_fluid_level_spread,
            aquifer_lava,
            ore_noise,
            blended,
            final_density,
            datapack_density: false,
            preliminary_surface_level: None,
            climate_router: None,
            biome_table: OverworldBiomeTable::overworld().clone(),
            surface_rule: None,
            surface_noises: std::collections::BTreeMap::new(),
            biome_temperatures: std::collections::BTreeMap::new(),
            structure_templates: std::collections::BTreeMap::new(),
            feature_set: features::VanillaFeatureSet::default(),
            configured_carvers: std::collections::BTreeMap::new(),
            data_driven_features: false,
            leaf_litter_state: None,
            resolved_decorations: None,
            statistical_carvers: false,
            dimension_type: DimensionTypeData::OVERWORLD,
            structure_placement: Vec::new(),
            structure_biomes: Vec::new(),
        }
    }

    /// Enables or disables the data-driven placed-feature ore pass.
    ///
    /// When enabled and the datapack resolved any ore feature, the pass runs
    /// after terrain/surface generation and the heuristic ore path is skipped.
    /// When disabled (the default) generation keeps the heuristic ore path.
    #[must_use]
    pub fn with_data_driven_features(mut self, enabled: bool) -> Self {
        self.data_driven_features = enabled;
        self
    }

    /// Enables or disables the statistical worm carver (see
    /// [`carver::statistical_worm_mask`]). Off by default; only enable when
    /// the oracle A/B supports it.
    #[must_use]
    pub fn with_statistical_carvers(mut self, enabled: bool) -> Self {
        self.statistical_carvers = enabled;
        self
    }

    /// Replaces the hand-built biome table with one parsed from a Mojang
    /// `biome_parameters` report (`reports/biome_parameters/minecraft/overworld.json`).
    #[must_use]
    pub fn with_biome_parameters(mut self, table: OverworldBiomeTable) -> Self {
        self.biome_table = table;
        self
    }

    /// Builds a generator whose `final_density` is the real vanilla noise router
    /// resolved from `pack` (`noise_settings/overworld.json` + `noise/*` +
    /// `density_function/**`).
    ///
    /// Returns `None` when the datapack lacks the required registries, so callers
    /// can fall back to [`Self::new`].
    #[must_use]
    pub fn from_datapack(
        seed: i64,
        pack: &datapack::VanillaDatapack,
        provider: &dyn rad_core::registry_provider::RegistryProvider,
    ) -> Option<Self> {
        Self::from_datapack_checked(seed, pack, provider).ok()
    }

    /// Like [`Self::from_datapack`] but reports why resolution failed.
    pub fn from_datapack_checked(
        seed: i64,
        pack: &datapack::VanillaDatapack,
        provider: &dyn rad_core::registry_provider::RegistryProvider,
    ) -> Result<Self, String> {
        let settings = pack
            .noise_settings
            .get("overworld")
            .ok_or_else(|| {
                format!(
                    "datapack has no 'overworld' noise settings (loaded {} settings, {} noises, {} density functions)",
                    pack.noise_settings.len(),
                    pack.noises.len(),
                    pack.density_functions.len()
                )
            })?;
        let final_json = settings.noise_router.get("final_density").ok_or_else(|| {
            format!(
                "overworld noise router has no 'final_density' (keys: {:?})",
                settings.noise_router.keys().collect::<Vec<_>>()
            )
        })?;
        let mut resolver =
            density_json::DensityResolver::new(&pack.noises, &pack.density_functions, seed);
        let final_density = resolver
            .resolve(final_json)
            .map_err(|e| format!("cannot resolve final_density: {e}"))?;

        let mut base_rng = Xoroshiro128PlusPlus::from_seed(seed);
        let factory = base_rng.fork_positional_factory();
        let noise = |name: &str| -> Option<NormalNoise> {
            let def = pack.noises.get(name)?;
            let mut rng = factory.fork_with_name(name);
            Some(NormalNoise::new(
                &mut rng,
                def.first_octave(),
                &def.amplitudes(),
            ))
        };
        let noise_or_default = |name: &str, first_octave: i32, amplitudes: &[f64]| {
            noise(name).unwrap_or_else(|| {
                let mut rng = factory.fork_with_name(name);
                NormalNoise::new(&mut rng, first_octave, amplitudes)
            })
        };

        let temperature = noise("minecraft:temperature")
            .ok_or("datapack has no 'minecraft:temperature' noise")?;
        let humidity =
            noise("minecraft:vegetation").ok_or("datapack has no 'minecraft:vegetation' noise")?;
        let continentalness = noise("minecraft:continentalness")
            .ok_or("datapack has no 'minecraft:continentalness' noise")?;
        let erosion =
            noise("minecraft:erosion").ok_or("datapack has no 'minecraft:erosion' noise")?;
        let weirdness =
            noise("minecraft:ridge").ok_or("datapack has no 'minecraft:ridge' noise")?;
        let cave_cheese = noise_or_default("minecraft:cave_cheese", -8, &[1.0, 1.0]);
        let cave_spaghetti = noise_or_default("minecraft:spaghetti_2d", -6, &[1.0, 1.0]);
        let cave_noodle = noise_or_default("minecraft:noodle", -5, &[1.0, 1.0]);
        let aquifer_barrier = noise_or_default("minecraft:aquifer_barrier", -6, &[1.0, 0.5]);
        let aquifer_fluid_level_floodedness =
            noise_or_default("minecraft:aquifer_fluid_level_floodedness", -6, &[1.0, 1.0]);
        let aquifer_fluid_level_spread =
            noise_or_default("minecraft:aquifer_fluid_level_spread", -6, &[1.0, 1.0]);
        let aquifer_lava = noise_or_default("minecraft:aquifer_lava", -4, &[1.0]);
        let ore_noise = noise_or_default("minecraft:ore_vein_a", -4, &[1.0, 1.0]);
        let mut terrain_rng = factory.fork_with_name("minecraft:terrain");
        let blended = BlendedNoise::new(&mut terrain_rng);
        let preliminary_surface_level = settings
            .noise_router
            .get("chunk_surface_level")
            .or_else(|| settings.noise_router.get("preliminary_surface_level"))
            .and_then(|json| resolver.resolve(json).ok());

        let resolve_router_fn = |resolver: &mut density_json::DensityResolver<'_>, key: &str| {
            settings
                .noise_router
                .get(key)
                .and_then(|json| resolver.resolve(json).ok())
        };
        let climate_router = match (
            resolve_router_fn(&mut resolver, "temperature"),
            resolve_router_fn(&mut resolver, "vegetation"),
            resolve_router_fn(&mut resolver, "continents"),
            resolve_router_fn(&mut resolver, "erosion"),
            resolve_router_fn(&mut resolver, "depth"),
            resolve_router_fn(&mut resolver, "ridges"),
        ) {
            (
                Some(temperature),
                Some(humidity),
                Some(continentalness),
                Some(erosion),
                Some(depth),
                Some(weirdness),
            ) => Some(ClimateRouter {
                temperature,
                humidity,
                continentalness,
                erosion,
                depth,
                weirdness,
            }),
            _ => None,
        };

        let surface_rule = settings.material_rule.as_ref().and_then(|reference| {
            let key = if reference.contains(':') {
                reference.clone()
            } else {
                format!("minecraft:{reference}")
            };
            let json = pack.material_rules.get(&key)?;
            let mut parser = surface::SurfaceRuleParser::new(
                &pack.material_rules,
                &pack.material_conditions,
                provider,
            )
            .with_density_resolver(&mut resolver);
            parser.parse(json).ok()
        });
        let surface_noises: std::collections::BTreeMap<String, NormalNoise> = pack
            .noises
            .keys()
            .filter_map(|name| noise(name).map(|noise| (name.clone(), noise)))
            .collect();
        let mut surface_rule = surface_rule;
        if let Some(rule) = &mut surface_rule {
            // Pre-resolve noise fields and positional-random factories so the
            // per-block surface pass does no map lookups or MD5 forks.
            rule.resolve(
                &surface_noises,
                Xoroshiro128PlusPlus::from_seed(seed).fork_positional_factory(),
            );
        }
        // `pack.biomes` keys are raw paths (for example `plains`), while surface
        // rules compare against resource names (`minecraft:plains`).
        let biome_temperatures: std::collections::BTreeMap<String, f32> = pack
            .biomes
            .iter()
            .map(|(name, def)| {
                let name = if name.contains(':') {
                    name.clone()
                } else {
                    format!("minecraft:{name}")
                };
                (name, def.temperature)
            })
            .collect();
        let structure_templates = structures::resolve_structure_templates(pack, provider);
        let feature_set = features::VanillaFeatureSet::resolve(pack, provider);
        // Carver stage 0: parse every configured carver the datapack ships.
        // Unparseable entries are skipped (the vanilla set all parse) and
        // nothing here changes generation output yet.
        let configured_carvers = pack
            .configured_carvers
            .iter()
            .filter_map(|(name, json)| {
                carver::parse_configured_carver(json)
                    .ok()
                    .map(|parsed| (name.clone(), parsed))
            })
            .collect();

        let surface_depth_noise = {
            let mut rng = random::positional_named(seed, "minecraft:surface");
            NormalNoise::new(&mut rng, -6, &[1.0, 1.0, 1.0])
        };

        let mut resolved_decorations = features::FeaturePalette::default();
        resolved_decorations.resolve_provider_blocks(provider);
        // WG-11: a multi-noise parameter list reached through the dimension
        // graph drives the biome lookup table when present; the static
        // Overworld table stays the fallback.
        let biome_table = pack
            .biome_parameter_report("minecraft:overworld")
            .and_then(|report| OverworldBiomeTable::from_report_json(&report).ok())
            .unwrap_or_else(|| OverworldBiomeTable::overworld().clone());
        // WG-10: attach the declared vertical window to the fixed enum.
        let dimension_type = DimensionTypeData::from_datapack(pack, super::DimensionId::Overworld);
        // WG-09: structure-set grids and biome bindings (empty without them).
        let structure_placement = structure_placement_from_datapack(pack);
        let structure_biomes = structure_biomes_from_datapack(pack);
        let generator = Self {
            seed,
            surface_depth_random: Xoroshiro128PlusPlus::from_seed(seed).fork_positional_factory(),
            surface_depth_noise: Some(surface_depth_noise),
            temperature,
            humidity,
            continentalness,
            erosion,
            weirdness,
            cave_cheese,
            cave_spaghetti,
            cave_noodle,
            aquifer_barrier,
            aquifer_fluid_level_floodedness,
            aquifer_fluid_level_spread,
            aquifer_lava,
            ore_noise,
            blended,
            final_density,
            datapack_density: true,
            preliminary_surface_level,
            climate_router,
            biome_table,
            surface_rule,
            surface_noises,
            biome_temperatures,
            structure_templates,
            feature_set,
            configured_carvers,
            // Opt-in: the data-driven ore pass has no oracle parity evidence
            // yet, so it must not replace the heuristic ore path by default
            // (WG-12 documented deviation, see `worldgen::KNOWN_MISSING`).
            // The statistical carver mask stays opt-in too until the vanilla
            // carver stage replaces it (WG-04): its start positions are
            // statistical, not vanilla-exact.
            data_driven_features: false,
            leaf_litter_state: provider
                .block_by_name("minecraft:leaf_litter")
                .map(|entry| entry.default_state),
            resolved_decorations: Some(resolved_decorations),
            statistical_carvers: false,
            dimension_type,
            structure_placement,
            structure_biomes,
        };
        Ok(generator)
    }

    /// Configured carvers parsed from the datapack, keyed by `minecraft:<path>`.
    ///
    /// Empty on the hand-built path ([`Self::new`]); populated by
    /// [`Self::from_datapack_checked`]. Carving itself is not implemented yet,
    /// so these are only exposed for inspection and the upcoming carving stage.
    #[must_use]
    pub fn configured_carvers(
        &self,
    ) -> &std::collections::BTreeMap<String, carver::ConfiguredCarver> {
        &self.configured_carvers
    }

    /// Dimension-type window attached to this generator (WG-10).
    #[must_use]
    pub const fn dimension_type(&self) -> DimensionTypeData {
        self.dimension_type
    }

    /// Datapack random-spread grid for `kind`, when the pack defined a set.
    #[must_use]
    pub fn structure_placement(
        &self,
        kind: structures::StructureKind,
    ) -> Option<StructureGridPlacement> {
        self.structure_placement
            .iter()
            .find_map(|(existing, grid)| (*existing == kind).then_some(*grid))
    }

    /// Number of datapack-grid starts referencing chunk `(cx, cz)`.
    ///
    /// Computed from the `worldgen/structure_set` grids and the
    /// `has_structure` biome bindings. Block stamping still resolves through
    /// `structures.rs`'s own candidate scan (WG-09 remainder), so this gate is
    /// strictly additive: it never removes a built-in reference.
    fn datapack_structure_reference_count(
        &self,
        cx: i32,
        cz: i32,
        biome_at: &dyn Fn(i32, i32) -> &'static str,
    ) -> usize {
        self.structure_placement
            .iter()
            .map(|(kind, grid)| {
                self.datapack_start_chunks_for_chunk(*kind, *grid, cx, cz, biome_at)
                    .len()
            })
            .sum()
    }

    /// Datapack-grid start chunks of `kind` whose footprint may touch
    /// `(cx, cz)`.
    ///
    /// The region scan has the same shape as the built-in one (radius from
    /// reach/spacing), so the extra work is bounded by the number of wired
    /// kinds and never scans more than 9 regions per kind.
    fn datapack_start_chunks_for_chunk(
        &self,
        kind: structures::StructureKind,
        grid: StructureGridPlacement,
        cx: i32,
        cz: i32,
        biome_at: &dyn Fn(i32, i32) -> &'static str,
    ) -> Vec<(i32, i32)> {
        let reach = structures::structure_reach_chunks(kind);
        let (rx0, rz0) = (cx.div_euclid(grid.spacing), cz.div_euclid(grid.spacing));
        let region_radius = reach.div_euclid(grid.spacing) + 1;
        let mut out = Vec::new();
        for drx in -region_radius..=region_radius {
            for drz in -region_radius..=region_radius {
                let (scx, scz) = structures::region_structure_chunk(
                    self.seed,
                    rx0 + drx,
                    rz0 + drz,
                    grid.spacing,
                    grid.separation,
                    grid.salt,
                );
                if (scx - cx).abs() > reach || (scz - cz).abs() > reach {
                    continue;
                }
                let biome = biome_at(scx * 16 + 8, scz * 16 + 8);
                if !self.datapack_biome_allows(kind, biome) {
                    continue;
                }
                out.push((scx, scz));
            }
        }
        out
    }

    /// Whether the datapack biome binding for `kind` allows `biome`.
    ///
    /// A kind may be covered by several structure ids with their own
    /// bindings; the biome is allowed when any binding lists it. Returns
    /// `true` when the pack has no binding for the kind, so the built-in gate
    /// stays in charge.
    fn datapack_biome_allows(&self, kind: structures::StructureKind, biome: &str) -> bool {
        let bare = biome.strip_prefix("minecraft:").unwrap_or(biome);
        let mut has_binding = false;
        for (id, allowed) in &self.structure_biomes {
            if structure_kind_for_id(id) != Some(kind) {
                continue;
            }
            has_binding = true;
            if allowed.iter().any(|entry| {
                let entry = entry.strip_prefix("minecraft:").unwrap_or(entry);
                entry == bare
            }) {
                return true;
            }
        }
        !has_binding
    }

    /// Forks a deterministic RNG for a named vanilla noise key (e.g. `minecraft:continentalness`)
    /// using MD5 hash of the key as in vanilla Minecraft.
    #[must_use]
    pub fn fork_with_name(&self, key: &str) -> Xoroshiro128PlusPlus {
        Xoroshiro128PlusPlus::from_seed(self.seed).fork_with_name(key)
    }

    /// Samples the 6D climate point at `(wx, wy, wz)`.
    #[must_use]
    pub fn sample_climate(&self, wx: i32, wy: i32, wz: i32) -> ClimatePoint {
        if let Some(router) = &self.climate_router {
            return ClimatePoint {
                temperature: router.temperature.compute(wx, wy, wz),
                humidity: router.humidity.compute(wx, wy, wz),
                continentalness: router.continentalness.compute(wx, wy, wz),
                erosion: router.erosion.compute(wx, wy, wz),
                depth: router.depth.compute(wx, wy, wz),
                weirdness: router.weirdness.compute(wx, wy, wz),
            };
        }
        let fx = f64::from(wx) * 0.25;
        let fz = f64::from(wz) * 0.25;
        let depth = ((64.0 - f64::from(wy)) / 128.0).clamp(0.0, 1.0);
        ClimatePoint {
            temperature: self.temperature.sample(fx, 0.0, fz),
            humidity: self.humidity.sample(fx, 0.0, fz),
            continentalness: self.continentalness.sample(fx, 0.0, fz),
            erosion: self.erosion.sample(fx, 0.0, fz),
            depth,
            weirdness: self.weirdness.sample(fx, 0.0, fz),
        }
    }

    /// [`Self::sample_climate`] with the Y-independent components cached for
    /// one column: the first call fills `cache`, later calls only evaluate
    /// `depth`. Values are identical to the uncached sampling for the vanilla
    /// router, whose other components do not read Y.
    fn sample_climate_cached(
        &self,
        cache: &mut Option<Climate2D>,
        wx: i32,
        wy: i32,
        wz: i32,
    ) -> ClimatePoint {
        match &self.climate_router {
            Some(router) => {
                let two_d = *cache.get_or_insert_with(|| Climate2D::sample(router, wx, wy, wz));
                two_d.with_depth(router, wx, wy, wz)
            }
            None => self.sample_climate(wx, wy, wz),
        }
    }

    /// Computes the Y-independent part of [`Self::compute_3d_density_offset`]
    /// for one column: continentalness/erosion/weirdness boosts and river carve.
    /// The climate splines do not depend on Y, so the per-column block pass
    /// evaluates them once instead of once per block.
    ///
    /// The final `- 0.35` is deliberately left to the caller: adding it after
    /// the 3D noise keeps the floating-point evaluation order identical to the
    /// original single expression at every position.
    fn compute_2d_density_column_base(&self, wx: i32, wz: i32) -> f64 {
        let fx = f64::from(wx) * 0.25;
        let fz = f64::from(wz) * 0.25;
        let cont = self.continentalness.sample(fx, 0.0, fz);
        let erosion = self.erosion.sample(fx, 0.0, fz);
        let weird = self.weirdness.sample(fx, 0.0, fz);

        let peaks = peaks_and_valleys(weird);
        let t = (weird.abs() / 0.09).clamp(0.0, 1.0);
        let smooth = t * t * (3.0 - 2.0 * t);
        let river_carve = -0.35 * (1.0 - smooth);
        let erosion_flat = piecewise_spline(erosion, &[(-1.0, 1.0), (0.0, 0.5), (1.0, 0.1)]);
        let ridge_boost = (peaks - 0.35) * erosion_flat * 0.50;
        let cont_boost = piecewise_spline(
            cont,
            &[(-1.0, -0.75), (-0.2, -0.25), (0.2, 0.05), (1.0, 0.45)],
        );
        cont_boost + ridge_boost + river_carve
    }

    /// Computes 3D multi-noise density offset combining continentalness, erosion,
    /// weirdness ridges/valleys, and true 3D blended noise for cliffs and overhangs.
    #[must_use]
    pub fn compute_3d_density_offset(&self, wx: i32, wy: i32, wz: i32) -> f64 {
        let noise_3d = self.blended.sample(
            f64::from(wx) * 0.024,
            f64::from(wy) * 0.030,
            f64::from(wz) * 0.024,
        ) * 0.32;

        self.compute_2d_density_column_base(wx, wz) + noise_3d - 0.35
    }

    /// Samples the 3D blended-noise term on the chunk's `5 x 49 x 5` lattice
    /// (`4 x 8 x 4` cells, matching [`NoiseChunk`] extents) so the per-block
    /// pass can trilinearly interpolate instead of evaluating the noise per Y.
    fn blended_lattice(&self, base_x: i32, base_z: i32) -> BlendedLattice {
        let mut values =
            Box::new([0.0; BLENDED_LATTICE_XZ * BLENDED_LATTICE_XZ * BLENDED_LATTICE_Y]);
        for gx in 0..BLENDED_LATTICE_XZ {
            for gz in 0..BLENDED_LATTICE_XZ {
                for gy in 0..BLENDED_LATTICE_Y {
                    let wx = base_x + (gx as i32) * 4;
                    let wy = MIN_WORLD_Y + (gy as i32) * 8;
                    let wz = base_z + (gz as i32) * 4;
                    values[BlendedLattice::index(gx, gy, gz)] = self.blended.sample(
                        f64::from(wx) * 0.024,
                        f64::from(wy) * 0.030,
                        f64::from(wz) * 0.024,
                    );
                }
            }
        }
        BlendedLattice { values }
    }

    /// Computes the surface Y height at world `(wx, wz)` using `final_density` (+ fallback 3D offset).
    #[must_use]
    pub fn surface_height_at(&self, wx: i32, wz: i32) -> i32 {
        for wy in (MIN_WORLD_Y..320).rev() {
            let density = self.final_density.compute(wx, wy, wz)
                + if self.datapack_density {
                    0.0
                } else {
                    self.compute_3d_density_offset(wx, wy, wz)
                };
            if density > 0.0 {
                return wy;
            }
        }
        MIN_WORLD_Y
    }

    /// Finds a safe dry surface spawn position `(x, y, z)` near `(0, 0)`.
    #[must_use]
    pub fn find_spawn_position(&self) -> (i32, i32, i32) {
        for r in (0_i32..=512).step_by(16) {
            for wx in (-r..=r).step_by(16) {
                for wz in (-r..=r).step_by(16) {
                    if wx.abs() != r && wz.abs() != r {
                        continue;
                    }
                    let biome = lookup_biome(self.sample_climate(wx, SEA_LEVEL, wz));
                    if matches!(
                        biome,
                        VanillaBiome::Ocean | VanillaBiome::DeepOcean | VanillaBiome::River
                    ) {
                        continue;
                    }
                    let sy = self.surface_height_at(wx, wz);
                    if (SEA_LEVEL..250).contains(&sy) {
                        return (wx, sy + 1, wz);
                    }
                }
            }
        }
        (0, SEA_LEVEL + 1, 0)
    }

    /// Interpolated density refined near the zero boundary, where the `4x8`
    /// interpolation error actually changes the solid/air decision (cave and
    /// surface edges). Far from zero the cheap interpolated value is exact enough.
    #[allow(clippy::too_many_arguments)]
    fn refined_density(
        &self,
        noise_chunk: &NoiseChunk,
        lx: usize,
        wy: i32,
        lz: usize,
        wx: i32,
        wz: i32,
        surface_hint: i32,
    ) -> f64 {
        let interpolated = noise_chunk.sample_local(lx, wy, lz);
        if self.datapack_density && (wy - surface_hint).abs() <= 48 {
            // Within 48 blocks of the interpolated surface (surface crossing
            // and shallow cave entrances) the 4x8 cell interpolation wins:
            // direct evaluation there lands one block low (oracle height
            // bias -0.86 -> +0.38, median 0). Deep below the band the
            // near-zero direct refinement below stays, which preserves the
            // deep cave voids the oracle prefers direct (exact 94.12% ->
            // 94.25% on the seed-5 fixture, no regression on seeds 42/12345).
            return interpolated;
        }
        if self.datapack_density && interpolated.abs() < 0.15 {
            self.final_density.compute(wx, wy, wz)
        } else {
            interpolated
        }
    }

    /// Generates a full `16x384x16` Overworld [`ChunkColumn`] at `(cx, cz)`.
    #[must_use]
    pub fn generate_chunk(&self, cx: i32, cz: i32, palette: &VanillaBlockPalette) -> ChunkColumn {
        // Per-thread density caches are scoped to one chunk: drop the previous
        // chunk's entries before the noise chunk samples the density tree.
        density::reset_thread_cache();
        let base_x = cx * 16;
        let base_z = cz * 16;
        let table = &self.biome_table;
        // Stage 1+2 (vanilla order, WG-03): structure starts and references
        // are pure functions of (seed, chunk, biome at candidate origins),
        // so resolve them before any terrain work. `structure_refs` is the
        // per-chunk context the future beardifier hook must consume (see the
        // terrain stage below); today it also gates the structures stage,
        // which would otherwise rescan for candidates.
        let biome_at = |wx: i32, wz: i32| {
            self.biome_table
                .lookup_name(self.sample_climate(wx, SEA_LEVEL, wz))
        };
        let structure_refs =
            structures::structure_references_for_chunk(self.seed, cx, cz, &biome_at);
        // Datapack structure-set references (additive: stamping still uses the
        // built-in candidate scan, see `datapack_structure_reference_count`).
        let datapack_structure_refs = self.datapack_structure_reference_count(cx, cz, &biome_at);
        let persisted_structures =
            structures::persisted_structures_for_chunk(self.seed, cx, cz, &biome_at);
        let mut col =
            ChunkColumn::from_sections(vec![ChunkSection::Uniform(0); OVERWORLD_SECTIONS]);
        // Persisted starts/references ride on the column into the saved
        // chunk NBT (`structures.starts` / `structures.References`), so a
        // reload continues the same structure set instead of re-deriving it.
        col.structure_starts = persisted_structures.starts;
        col.structure_references = persisted_structures.references;
        // Stage 3: biomes. Cells are sampled once for the whole chunk on the
        // 4x4x4 grid before terrain fill, on both paths. Only `depth` depends
        // on Y, so each 4x4 column samples the other five climate components
        // once and evaluates depth per Y band.
        if self.climate_router.is_some() {
            for bx in 0..4 {
                for bz in 0..4 {
                    let wx = base_x + (bx as i32) * 4;
                    let wz = base_z + (bz as i32) * 4;
                    let mut climate_2d = None;
                    for world_by in 0..(OVERWORLD_SECTIONS * 4) {
                        let wy = MIN_WORLD_Y + (world_by as i32) * 4;
                        let climate = self.sample_climate_cached(&mut climate_2d, wx, wy, wz);
                        let biome_id = palette.biomes.by_name(table.lookup_name(climate));
                        col.set_biome_cell(bx, world_by, bz, biome_id);
                    }
                }
            }
        } else {
            // Heuristic path (`VanillaOverworldGenerator::new`): the same
            // per-column climate lookup the features pass consumes
            // (`biome_names` below), but sampled per 4x4x4 cell so the depth
            // component varies with Y. This path previously wrote only one
            // SEA_LEVEL biome per column (identical at every Y); the oracle
            // measured ~0% biome-cell match against vanilla fixtures.
            for bx in 0..4 {
                for bz in 0..4 {
                    let wx = base_x + (bx as i32) * 4;
                    let wz = base_z + (bz as i32) * 4;
                    let fx = f64::from(wx) * 0.25;
                    let fz = f64::from(wz) * 0.25;
                    let two_d = Climate2D {
                        temperature: self.temperature.sample(fx, 0.0, fz),
                        humidity: self.humidity.sample(fx, 0.0, fz),
                        continentalness: self.continentalness.sample(fx, 0.0, fz),
                        erosion: self.erosion.sample(fx, 0.0, fz),
                        weirdness: self.weirdness.sample(fx, 0.0, fz),
                    };
                    for world_by in 0..(OVERWORLD_SECTIONS * 4) {
                        let wy = MIN_WORLD_Y + (world_by as i32) * 4;
                        let depth = ((64.0 - f64::from(wy)) / 128.0).clamp(0.0, 1.0);
                        let biome = lookup_biome(ClimatePoint {
                            temperature: two_d.temperature,
                            humidity: two_d.humidity,
                            continentalness: two_d.continentalness,
                            erosion: two_d.erosion,
                            depth,
                            weirdness: two_d.weirdness,
                        });
                        col.set_biome_cell(bx, world_by, bz, palette.biomes.overworld(biome));
                    }
                }
            }
        }
        // Stage 4: terrain. Beardifier (WG-02) hook point: `structure_refs`
        // above must be handed to density evaluation here once `density.rs`
        // gains a context hook (today `compute(x, y, z)` takes no context and
        // `density_json` maps `minecraft:beardifier` to constant 0), so until
        // then terrain is shaped around structures only by the post-terrain
        // adaptation in the structures stage.
        let noise_chunk = NoiseChunk::for_chunk(cx, cz, &self.final_density);
        // Noise-based aquifer for this chunk; `None` keeps the heuristic fluid
        // selection as the documented fallback.
        let mut aquifer = self.build_aquifer();
        let mut surface_ys = [MIN_WORLD_Y; 256];
        let mut biomes = [VanillaBiome::Plains; 256];
        let mut biome_names = ["minecraft:plains"; 256];
        // The 3D blended-noise term on the chunk lattice: interpolating it per
        // block is exact at lattice points and replaces a per-Y noise sample.
        let blended_lattice = if self.datapack_density {
            None
        } else {
            Some(self.blended_lattice(base_x, base_z))
        };
        // The data-driven ore pass is opt-in and only runs when the pack
        // resolved features; trees/flora heuristics always run. Whether the
        // heuristic ore noise is replaced is decided per column below, so an
        // incomplete resolved set only suppresses heuristics where it has
        // resolved ores.
        let data_driven_ores = self.data_driven_features && !self.feature_set.by_biome.is_empty();

        let surface_random = Xoroshiro128PlusPlus::from_seed(self.seed).fork_positional_factory();
        // Surface heights are needed for the whole chunk before the per-column
        // pass, because the steepness test reads the west and south neighbours.
        // The refined density of every column is computed here once and reused
        // by the block pass below instead of being evaluated a second time.
        // Reused per-thread scratch (8.19): the loop below writes every
        // element before any of it is read, so a recycled buffer's stale
        // contents are never observed.
        let mut column_densities = take_column_density_scratch();
        for lx in 0..16 {
            for lz in 0..16 {
                let wx = base_x + (lx as i32);
                let wz = base_z + (lz as i32);
                let column = &mut column_densities
                    [(lx * 16 + lz) * COLUMN_HEIGHT..(lx * 16 + lz + 1) * COLUMN_HEIGHT];
                let mut surface_hint = MIN_WORLD_Y;
                if self.datapack_density {
                    for wy in (MIN_WORLD_Y..320).rev() {
                        if noise_chunk.sample_local(lx, wy, lz) > 0.0 {
                            surface_hint = wy;
                            break;
                        }
                    }
                }
                let column_base = if self.datapack_density {
                    0.0
                } else {
                    self.compute_2d_density_column_base(wx, wz)
                };
                let mut surface_y = MIN_WORLD_Y;
                let mut found_surface = false;
                for wy in (MIN_WORLD_Y..320).rev() {
                    let index = (wy - MIN_WORLD_Y) as usize;
                    let density =
                        self.refined_density(&noise_chunk, lx, wy, lz, wx, wz, surface_hint)
                            + match &blended_lattice {
                                Some(lattice) => {
                                    column_base + lattice.sample(lx, wy, lz) * 0.32 - 0.35
                                }
                                None => 0.0,
                            };
                    column[index] = density;
                    if !found_surface && density > 0.0 {
                        surface_y = wy;
                        found_surface = true;
                    }
                }
                surface_ys[lx * 16 + lz] = surface_y;
            }
        }
        for lx in 0..16 {
            for lz in 0..16 {
                let wx = base_x + (lx as i32);
                let wz = base_z + (lz as i32);
                let column = &column_densities
                    [(lx * 16 + lz) * COLUMN_HEIGHT..(lx * 16 + lz + 1) * COLUMN_HEIGHT];
                let surface_y = surface_ys[lx * 16 + lz];
                let steep = steep_column(&surface_ys, lx, lz);
                let (surface_biome, surface_biome_name): (VanillaBiome, &'static str) =
                    if self.climate_router.is_some() {
                        let name = table.lookup_name(self.sample_climate(wx, surface_y, wz));
                        (VanillaBiome::from_biome_name(name), name)
                    } else {
                        let biome = lookup_biome(self.sample_climate(wx, SEA_LEVEL, wz));
                        // Biome cells were written in the biome stage above;
                        // this per-column lookup only feeds surface rules and
                        // the features pass below.
                        (biome, biome.biome_name())
                    };
                biomes[lx * 16 + lz] = surface_biome;
                biome_names[lx * 16 + lz] = surface_biome_name;
                // Heuristic ores stay for biomes the data-driven set did not
                // cover: a partially resolved feature set must not suppress
                // ores everywhere.
                let heuristic_ores =
                    !data_driven_ores || !self.feature_set.covers_biome(surface_biome_name);
                let preliminary_surface = if self.datapack_density {
                    self.preliminary_surface_level
                        .as_ref()
                        .map_or(f64::from(surface_y), |df| df.compute(wx, 0, wz))
                } else {
                    f64::from(surface_y)
                };

                if self.surface_rule.is_none() {
                    // Sky sections are already Uniform(0): above the surface
                    // (and sea level, the highest possible fluid) only a
                    // zero air state can be written, so skip those writes.
                    let skip_air_above = if palette.air == 0 {
                        surface_y.max(SEA_LEVEL)
                    } else {
                        i32::MAX
                    };
                    for (index, wy) in (MIN_WORLD_Y..320).enumerate() {
                        let block = if wy == MIN_WORLD_Y {
                            palette.bedrock
                        } else if wy < MIN_WORLD_Y + 4 {
                            let mut cell_rng = Xoroshiro128PlusPlus::from_seed(self.seed)
                                .fork_positional(wx, wy, wz);
                            if cell_rng.next_double() < f64::from(MIN_WORLD_Y + 5 - wy) / 5.0 {
                                palette.bedrock
                            } else {
                                palette.deepslate
                            }
                        } else {
                            let density = column[index];
                            if density <= 0.0 {
                                if self.datapack_density {
                                    let fluid = aquifer.as_mut().map_or_else(
                                        || self.heuristic_fluid(wx, wy, wz, preliminary_surface),
                                        |aquifer| aquifer.substance(wx, wy, wz, density),
                                    );
                                    Self::aquifer_block(fluid, palette)
                                } else if wy <= SEA_LEVEL {
                                    palette.water
                                } else {
                                    palette.air
                                }
                            } else if !self.datapack_density && self.is_cave(wx, wy, wz) {
                                // Aquifer approximation using all four vanilla aquifer noises.
                                let (px, py, pz) = (f64::from(wx), f64::from(wy), f64::from(wz));
                                let barrier = self.aquifer_barrier.sample(px, py, pz);
                                let flooded =
                                    self.aquifer_fluid_level_floodedness.sample(px, py, pz);
                                let spread = self.aquifer_fluid_level_spread.sample(px, py, pz);
                                let lava = self.aquifer_lava.sample(px, py, pz);
                                if wy < -54 && lava > -0.3 {
                                    palette.lava
                                } else if barrier > 0.35 && flooded + spread > 0.0 && wy <= 48 {
                                    palette.water
                                } else {
                                    palette.air
                                }
                            } else {
                                self.apply_surface_and_ores(
                                    wx,
                                    wy,
                                    wz,
                                    surface_y,
                                    surface_biome,
                                    palette,
                                    heuristic_ores,
                                )
                            }
                        };

                        // Above the surface and sea level only air is written;
                        // the section is already Uniform(0), so skip it.
                        if block != palette.air || wy <= skip_air_above {
                            col.set_block_generated(lx, wy, lz, block);
                        }
                    }
                    continue;
                }

                // Datapack path: build the base column first, so the material rule sees
                // the same solid runs and water surface as vanilla, then apply it.
                let mut blocks = [palette.air; COLUMN_HEIGHT];
                let mut solid = [false; COLUMN_HEIGHT];
                for (index, wy) in (MIN_WORLD_Y..320).enumerate() {
                    let block = if wy == MIN_WORLD_Y {
                        palette.bedrock
                    } else if wy < MIN_WORLD_Y + 4 {
                        let mut cell_rng =
                            Xoroshiro128PlusPlus::from_seed(self.seed).fork_positional(wx, wy, wz);
                        if cell_rng.next_double() < f64::from(MIN_WORLD_Y + 5 - wy) / 5.0 {
                            palette.bedrock
                        } else {
                            palette.deepslate
                        }
                    } else {
                        let density = column[index];
                        if density <= 0.0 {
                            let fluid = aquifer.as_mut().map_or_else(
                                || self.heuristic_fluid(wx, wy, wz, preliminary_surface),
                                |aquifer| aquifer.substance(wx, wy, wz, density),
                            );
                            Self::aquifer_block(fluid, palette)
                        } else {
                            palette.stone
                        }
                    };
                    blocks[index] = block;
                    solid[index] =
                        block != palette.air && block != palette.water && block != palette.lava;
                }

                // Water height per position: the top of the contiguous water body
                // above it, reset by air (vanilla tracks `waterHeight` top-down).
                let mut water_heights = [i32::MIN; COLUMN_HEIGHT];
                let mut current_water = i32::MIN;
                for index in (0..COLUMN_HEIGHT).rev() {
                    let block = blocks[index];
                    if block == palette.water {
                        if current_water == i32::MIN {
                            current_water = MIN_WORLD_Y + index as i32;
                        }
                    } else if block == palette.air {
                        current_water = i32::MIN;
                    }
                    water_heights[index] = current_water;
                }

                let mut stone_depth_above = [0_i32; COLUMN_HEIGHT];
                let mut depth = 0;
                for index in (0..COLUMN_HEIGHT).rev() {
                    stone_depth_above[index] = depth;
                    depth = if solid[index] { depth + 1 } else { 0 };
                }
                let mut stone_depth_below = [0_i32; COLUMN_HEIGHT];
                depth = 0;
                for index in 0..COLUMN_HEIGHT {
                    stone_depth_below[index] = depth;
                    depth = if solid[index] { depth + 1 } else { 0 };
                }

                let surface_depth = self.column_surface_depth(wx, wz);
                let secondary_surface_depth = self.column_secondary_surface_depth(wx, wz);
                let min_surface_level = preliminary_surface.floor() as i32;
                let flat_biome_temperature = self
                    .biome_temperatures
                    .get(surface_biome_name)
                    .copied()
                    .unwrap_or(0.5);
                // (biome name, biome temperature) per 4-block Y band: the biome
                // is sampled once per band and its temperature resolved with it.
                // The Y-independent climate components are sampled once for the
                // column; only `depth` is evaluated per band.
                let mut band_cache: [Option<(&'static str, f32)>; COLUMN_HEIGHT / 4] =
                    [None; COLUMN_HEIGHT / 4];
                let mut band_climate_2d = None;
                let skip_air_above = if palette.air == 0 {
                    surface_y.max(SEA_LEVEL)
                } else {
                    i32::MAX
                };
                for (index, wy) in (MIN_WORLD_Y..320).enumerate() {
                    let block = if solid[index] {
                        let (biome, biome_temperature) = if self.climate_router.is_some() {
                            *band_cache[index / 4].get_or_insert_with(|| {
                                let climate =
                                    self.sample_climate_cached(&mut band_climate_2d, wx, wy, wz);
                                let name = table.lookup_name(climate);
                                let temperature =
                                    self.biome_temperatures.get(name).copied().unwrap_or(0.5);
                                (name, temperature)
                            })
                        } else {
                            (surface_biome_name, flat_biome_temperature)
                        };
                        let ctx = surface::SurfaceContext {
                            x: wx,
                            y: wy,
                            z: wz,
                            surface_depth,
                            stone_depth_above: stone_depth_above[index],
                            stone_depth_below: stone_depth_below[index],
                            secondary_surface_depth,
                            water_height: water_heights[index],
                            min_surface_level,
                            biome,
                            biome_temperature,
                            steep,
                            min_y: MIN_WORLD_Y,
                            height: COLUMN_HEIGHT as i32,
                            noises: &self.surface_noises,
                            random_factory: surface_random,
                        };
                        self.surface_rule
                            .as_ref()
                            .and_then(|rule| rule.apply(&ctx))
                            .unwrap_or_else(|| {
                                self.ore_or_base(wx, wy, wz, surface_biome, palette, heuristic_ores)
                            })
                    } else {
                        blocks[index]
                    };
                    // Above the surface and sea level only air is written; the
                    // section is already Uniform(0), so skip it.
                    if block != palette.air || wy <= skip_air_above {
                        col.set_block_generated(lx, wy, lz, block);
                    }
                }
            }
        }
        // Last use of the column densities: hand the scratch buffer back
        // to this thread's free-list for the next chunk (8.19).
        return_column_density_scratch(column_densities);

        // Stage 5: carvers (opt-in statistical mask; vanilla carvers are
        // sibling-owned, see `carver.rs`).
        if self.statistical_carvers && !self.configured_carvers.is_empty() {
            self.apply_statistical_carvers(cx, cz, &mut col, palette);
        }
        // Stage 6a: structures. Starts/references were resolved before
        // terrain (stage 1+2); stamping runs now, before features, so
        // terrain adaptation sees the finished terrain/surface and feature
        // placement sees (and must not overwrite) structure blocks. The
        // early references only gate the call: placement itself still
        // rebuilds candidates through the structures API.
        let height_at = |wx: i32, wz: i32| {
            let lx = wx - base_x;
            let lz = wz - base_z;
            if (0..16).contains(&lx) && (0..16).contains(&lz) {
                surface_ys[(lx as usize) * 16 + lz as usize]
            } else {
                self.surface_height_at(wx, wz)
            }
        };
        if !structure_refs.is_empty() || datapack_structure_refs > 0 {
            let mut template_spawns = Vec::new();
            structures::place_structures_in_chunk_with_templates_reporting(
                self.seed,
                cx,
                cz,
                &mut col,
                &biome_at,
                &height_at,
                &palette.structures,
                &self.structure_templates,
                &mut template_spawns,
            );
            // Template entities join the chunk's Entities list (saved with
            // the chunk; the net layer materialises them on load).
            col.entities.extend(template_spawns);
        }
        // Stage 6b: features. The datapack-resolved pass runs through the
        // region sink (`ChunkColumnSink` clips to this chunk until the 3x3
        // region driver lands, so cross-border writes are dropped there);
        // heuristics fill only biomes the resolved set does not cover.
        let fallback_mask = features::heuristic_fallback_mask(&biome_names, &self.feature_set);
        if self.data_driven_features {
            let mut sink = features::ChunkColumnSink::new(&mut col, cx, cz);
            features::place_resolved_features(
                self.seed,
                cx,
                cz,
                &biome_names,
                &self.feature_set,
                &mut sink,
            );
        }
        let mut feature_palette = palette.features;
        if let Some(state) = self.leaf_litter_state {
            feature_palette.leaf_litter = state;
        }
        if let Some(resolved) = &self.resolved_decorations {
            feature_palette.overlay_provider_resolved(resolved);
        }
        if fallback_mask.iter().any(|&needs_heuristic| needs_heuristic) {
            features::decorate_chunk_named(
                self.seed,
                cx,
                cz,
                &mut col,
                &surface_ys,
                &biomes,
                &biome_names,
                &feature_palette,
            );
        }

        col
    }

    /// Applies the statistical worm-carver mask to a generated column.
    ///
    /// Carved cells become air unless they are bedrock or a fluid, mirroring
    /// vanilla carvers cutting through stone, dirt and surface blocks (which
    /// is what opens cave entrances). Gated behind
    /// [`Self::with_statistical_carvers`] because start positions are
    /// statistically distributed, not vanilla-exact.
    fn apply_statistical_carvers(
        &self,
        cx: i32,
        cz: i32,
        col: &mut ChunkColumn,
        palette: &VanillaBlockPalette,
    ) {
        // Only the Overworld biome carver list; `nether_cave` ships in the
        // same datapack map but belongs to the Nether.
        let carvers: Vec<carver::ConfiguredCarver> = self
            .configured_carvers
            .iter()
            .filter(|(name, _)| {
                matches!(
                    name.as_str(),
                    "minecraft:cave" | "minecraft:cave_extra_underground" | "minecraft:canyon"
                )
            })
            .map(|(_, parsed)| parsed.clone())
            .collect();
        let mask = carver::statistical_worm_mask(self.seed, cx, cz, &carvers);
        for lx in 0..16 {
            for lz in 0..16 {
                for my in 0..carver::CARVING_MASK_HEIGHT {
                    if !mask.get(lx, my, lz) {
                        continue;
                    }
                    let wy = MIN_WORLD_Y + my as i32;
                    let block = col.get_block(lx, wy, lz);
                    if block != palette.bedrock
                        && block != palette.water
                        && block != palette.lava
                        && block != palette.air
                    {
                        col.set_block(lx, wy, lz, palette.air);
                    }
                }
            }
        }
    }

    /// Builds the documented noise-based aquifer for one chunk.
    ///
    /// The aquifer is created from the resolved `preliminary_surface_level`
    /// density function and the four aquifer noises; the erosion/depth router
    /// functions provide the documented exclusion region. Returns `None` when
    /// the surface level function is unavailable (for example on the legacy
    /// no-datapack path), in which case generation keeps the heuristic fluid
    /// selection of [`Self::aquifer_is_water`].
    fn build_aquifer(&self) -> Option<aquifer::Aquifer<'_>> {
        let surface_level = self.preliminary_surface_level.as_ref()?;
        let exclusion = self.climate_router.as_ref().map(|router| {
            (
                std::borrow::Cow::Borrowed(&router.erosion),
                std::borrow::Cow::Borrowed(&router.depth),
            )
        });
        Some(aquifer::Aquifer::new(
            SEA_LEVEL,
            aquifer::AquiferNoises {
                barrier: std::borrow::Cow::Borrowed(&self.aquifer_barrier),
                fluid_level_floodedness: std::borrow::Cow::Borrowed(
                    &self.aquifer_fluid_level_floodedness,
                ),
                fluid_level_spread: std::borrow::Cow::Borrowed(&self.aquifer_fluid_level_spread),
                lava: std::borrow::Cow::Borrowed(&self.aquifer_lava),
            },
            std::borrow::Cow::Borrowed(surface_level),
            exclusion,
            Xoroshiro128PlusPlus::from_seed(self.seed).fork_positional_factory(),
        ))
    }

    /// Maps an aquifer substance decision to a block state.
    fn aquifer_block(fluid: aquifer::AquiferFluid, palette: &VanillaBlockPalette) -> u16 {
        match fluid {
            aquifer::AquiferFluid::Air => palette.air,
            aquifer::AquiferFluid::Water => palette.water,
            aquifer::AquiferFluid::Lava => palette.lava,
            aquifer::AquiferFluid::Solid => palette.stone,
        }
    }

    /// Heuristic fluid selection used as the fallback when no aquifer can be
    /// constructed (missing `preliminary_surface_level`).
    fn heuristic_fluid(
        &self,
        wx: i32,
        wy: i32,
        wz: i32,
        preliminary_surface: f64,
    ) -> aquifer::AquiferFluid {
        let (px, py, pz) = (f64::from(wx), f64::from(wy), f64::from(wz));
        if wy <= SEA_LEVEL && f64::from(wy) > preliminary_surface {
            aquifer::AquiferFluid::Water
        } else if f64::from(wy) <= preliminary_surface {
            if wy <= -54 && self.aquifer_lava.sample(px, py, pz) > 0.0 {
                aquifer::AquiferFluid::Lava
            } else if self.aquifer_is_water(px, py, pz) {
                aquifer::AquiferFluid::Water
            } else {
                aquifer::AquiferFluid::Air
            }
        } else {
            aquifer::AquiferFluid::Air
        }
    }

    /// Approximates vanilla `NoiseBasedAquifer` substance selection: the barrier
    /// noise decides whether a cell is open, while floodedness/spread provide the
    /// local fluid level.
    fn aquifer_is_water(&self, x: f64, y: f64, z: f64) -> bool {
        let barrier = self.aquifer_barrier.sample(x, y, z);
        if barrier > -0.1 {
            return false;
        }
        let flooded = self.aquifer_fluid_level_floodedness.sample(x, y, z);
        let spread = self.aquifer_fluid_level_spread.sample(x, y, z);
        flooded + spread * 0.5 > 0.6
    }

    fn is_cave(&self, wx: i32, wy: i32, wz: i32) -> bool {
        if wy > 60 {
            return false;
        }
        let (fx, fy, fz) = (
            f64::from(wx) * 0.04,
            f64::from(wy) * 0.06,
            f64::from(wz) * 0.04,
        );
        let cheese = self.cave_cheese.sample(fx, fy, fz) > 0.55;
        let spaghetti = self
            .cave_spaghetti
            .sample(fx * 1.5, fy * 1.5, fz * 1.5)
            .abs()
            < 0.04;
        let noodle = self.cave_noodle.sample(fx * 2.5, fy * 2.5, fz * 2.5).abs() < 0.025;
        cheese || spaghetti || noodle
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_surface_and_ores(
        &self,
        wx: i32,
        wy: i32,
        wz: i32,
        surface_y: i32,
        biome: VanillaBiome,
        palette: &VanillaBlockPalette,
        with_ores: bool,
    ) -> u16 {
        if wy == surface_y {
            if wy > 115 {
                return palette.snow_block;
            }
            return match biome {
                VanillaBiome::Desert => palette.sand,
                VanillaBiome::Beach => {
                    if wy <= 65 {
                        palette.sand
                    } else {
                        palette.grass_block
                    }
                }
                VanillaBiome::Badlands => palette.terracotta,
                VanillaBiome::SnowyPeaks | VanillaBiome::SnowyPlains => palette.snow_block,
                VanillaBiome::Ocean | VanillaBiome::DeepOcean | VanillaBiome::River => {
                    if wy < SEA_LEVEL {
                        palette.sand
                    } else {
                        palette.grass_block
                    }
                }
                _ => palette.grass_block,
            };
        }
        if wy >= surface_y - 3 && wy < surface_y {
            return match biome {
                VanillaBiome::Desert => palette.sand,
                VanillaBiome::Beach => {
                    if surface_y <= 65 {
                        palette.sand
                    } else {
                        palette.dirt
                    }
                }
                VanillaBiome::Badlands => palette.terracotta,
                _ => palette.dirt,
            };
        }

        self.ore_or_base(wx, wy, wz, biome, palette, with_ores)
    }

    /// Surface depth for a column: `floor(surface(X,0,Z) * 2.75 + 3.0 + rand * 0.25)`.
    fn column_surface_depth(&self, wx: i32, wz: i32) -> i32 {
        let Some(noise) = &self.surface_depth_noise else {
            return 0;
        };
        let value = noise.sample(f64::from(wx), 0.0, f64::from(wz));
        let random = self
            .surface_depth_random
            .clone()
            .fork_positional(wx, 0, wz)
            .next_float() as f64;
        (value * 2.75 + 3.0 + random * 0.25).floor() as i32
    }

    /// Secondary surface depth for a column (`minecraft:surface_secondary`, `-1..1`).
    fn column_secondary_surface_depth(&self, wx: i32, wz: i32) -> f64 {
        self.surface_noises
            .get("minecraft:surface_secondary")
            .map_or(0.0, |noise| noise.sample(f64::from(wx), 0.0, f64::from(wz)))
    }

    /// Base stone/deepslate at `(wx, wy, wz)` with the deepslate transition band.
    fn base_terrain_state(wx: i32, wy: i32, wz: i32, palette: &VanillaBlockPalette) -> u16 {
        if wy < 0 || (wy < 8 && ((wx + wy + wz) & 1) == 0) {
            palette.deepslate
        } else {
            palette.stone
        }
    }

    /// Ore replacement (or plain base terrain) for a solid voxel.
    fn ore_or_base(
        &self,
        wx: i32,
        wy: i32,
        wz: i32,
        biome: VanillaBiome,
        palette: &VanillaBlockPalette,
        with_ores: bool,
    ) -> u16 {
        let base = Self::base_terrain_state(wx, wy, wz, palette);
        if !with_ores {
            return base;
        }
        let ore_v = self.ore_noise.sample(
            f64::from(wx) * 0.2,
            f64::from(wy) * 0.2,
            f64::from(wz) * 0.2,
        );
        if ore_v > 0.90 {
            let mountain = matches!(biome, VanillaBiome::StonyPeaks | VanillaBiome::SnowyPeaks);
            return ore_state_for(wy, base == palette.deepslate, mountain, palette);
        }
        base
    }
}

/// Ore block for a given height, using deepslate variants inside the deepslate layer.
/// Height bands come from the shared spec-§2.2 heuristic
/// (`features::heuristic_ore_kind_for_y`, adopted in Wave 20).
fn ore_state_for(wy: i32, deep: bool, mountain: bool, palette: &VanillaBlockPalette) -> u16 {
    let (normal, deepslate) = match features::heuristic_ore_kind_for_y(wy, mountain) {
        features::HeuristicOreKind::Emerald => (palette.emerald_ore, palette.deepslate_emerald_ore),
        features::HeuristicOreKind::Diamond => (palette.diamond_ore, palette.deepslate_diamond_ore),
        features::HeuristicOreKind::Redstone => {
            (palette.redstone_ore, palette.deepslate_redstone_ore)
        }
        features::HeuristicOreKind::Lapis => (palette.lapis_ore, palette.deepslate_lapis_ore),
        features::HeuristicOreKind::Gold => (palette.gold_ore, palette.deepslate_gold_ore),
        features::HeuristicOreKind::Iron => (palette.iron_ore, palette.deepslate_iron_ore),
        features::HeuristicOreKind::Copper => (palette.copper_ore, palette.deepslate_copper_ore),
        features::HeuristicOreKind::Coal => (palette.coal_ore, palette.deepslate_coal_ore),
    };
    if deep { deepslate } else { normal }
}

/// Whether the column at `(lx, lz)` is steep: the surface drops by at least 4
/// blocks from west (`lx - 1`) to east (`lx + 1`), or rises by at least 4 blocks
/// from north (`lz - 1`) to south (`lz + 1`).
///
/// At chunk edges the missing neighbour is clamped to the column itself. This
/// is a deliberate approximation: vanilla 26.3 evaluates steepness per position
/// and is known to be order-dependent at chunk borders.
fn steep_column(surface_ys: &[i32; 256], lx: usize, lz: usize) -> bool {
    let west = surface_ys[lx.saturating_sub(1) * 16 + lz];
    let east = surface_ys[(lx + 1).min(15) * 16 + lz];
    let north = surface_ys[lx * 16 + lz.saturating_sub(1)];
    let south = surface_ys[lx * 16 + (lz + 1).min(15)];
    east - west <= -4 || south - north >= 4
}

#[cfg(test)]
mod tests {
    use super::random::LegacyRandom;
    use super::*;

    #[test]
    fn datapack_density_profile_is_sane_when_available() {
        let Ok(dir) = std::env::var("RADBYTE_VANILLA_DATAPACK_DIR") else {
            return;
        };
        let pack =
            datapack::VanillaDatapack::load_from_jar_or_fallback(Some(std::path::Path::new(&dir)));
        let generator = VanillaOverworldGenerator::from_datapack_checked(
            5,
            &pack,
            &rad_core::registry_provider::SyntheticFixtureRegistryProvider::minimal_valid(),
        )
        .expect("resolved datapack generator");
        // Deep underground is solid, high sky is empty.
        assert!(generator.final_density.compute(0, -60, 0) > 0.0);
        assert!(generator.final_density.compute(37, -40, -21) > 0.0);
        assert!(generator.final_density.compute(0, 200, 0) < 0.0);
    }

    #[test]
    fn deepslate_ores_replace_deepslate_base() {
        // Bands follow `features::heuristic_ore_kind_for_y` (spec §2.2):
        // -20 → lapis, 10 → iron, 60 → copper, mountain <0 → emerald.
        let palette = VanillaBlockPalette::default();
        assert_eq!(
            ore_state_for(-20, true, false, &palette),
            palette.deepslate_lapis_ore
        );
        assert_eq!(
            ore_state_for(-20, false, false, &palette),
            palette.lapis_ore
        );
        assert_eq!(
            ore_state_for(10, true, false, &palette),
            palette.deepslate_iron_ore
        );
        assert_eq!(
            ore_state_for(60, false, false, &palette),
            palette.copper_ore
        );
        assert_eq!(
            ore_state_for(-20, true, true, &palette),
            palette.deepslate_emerald_ore
        );
        assert_eq!(
            ore_state_for(-20, false, true, &palette),
            palette.emerald_ore
        );
    }

    #[test]
    fn steep_column_uses_two_sided_gradients_and_clamps_edges() {
        let mut surface_ys = [64_i32; 256];
        // Flat chunk: nothing is steep.
        assert!(!steep_column(&surface_ys, 8, 8));

        // A 4-block drop from west to east marks the column steep.
        surface_ys[7 * 16 + 8] = 68;
        assert!(steep_column(&surface_ys, 8, 8));
        // A 3-block difference is below the threshold.
        surface_ys[7 * 16 + 8] = 67;
        assert!(!steep_column(&surface_ys, 8, 8));
        surface_ys[7 * 16 + 8] = 64;

        // A 4-block rise from north to south marks the column steep.
        surface_ys[8 * 16 + 9] = 68;
        assert!(steep_column(&surface_ys, 8, 8));

        // Flat chunk at the border: the clamped neighbours equal the column.
        let flat = [64_i32; 256];
        assert!(!steep_column(&flat, 0, 15));
        assert!(!steep_column(&flat, 15, 0));
    }

    #[test]
    fn blended_lattice_is_exact_at_grid_points() {
        // Interpolating a lattice sampled at the NoiseChunk grid must return
        // the direct blended-noise sample exactly on every grid point.
        let generator = VanillaOverworldGenerator::new(42);
        let (base_x, base_z) = (16, -32);
        let lattice = generator.blended_lattice(base_x, base_z);
        for lx in (0..16).step_by(4) {
            for lz in (0..16).step_by(4) {
                for wy in (MIN_WORLD_Y..320).step_by(8) {
                    let wx = base_x + lx as i32;
                    let wz = base_z + lz as i32;
                    let direct = generator.blended.sample(
                        f64::from(wx) * 0.024,
                        f64::from(wy) * 0.030,
                        f64::from(wz) * 0.024,
                    );
                    assert_eq!(lattice.sample(lx, wy, lz), direct, "at ({wx}, {wy}, {wz})");
                }
            }
        }
    }

    #[test]
    fn xoroshiro_and_legacy_random_are_deterministic() {
        let mut a = Xoroshiro128PlusPlus::from_seed(12345);
        let mut b = Xoroshiro128PlusPlus::from_seed(12345);
        assert_eq!(a.next_long(), b.next_long());
        assert_eq!(a.next_int(), b.next_int());

        let mut h1 = Xoroshiro128PlusPlus::from_hash_of("minecraft:temperature");
        let mut h2 = Xoroshiro128PlusPlus::from_hash_of("minecraft:temperature");
        assert_eq!(h1.next_long(), h2.next_long());

        let mut l1 = LegacyRandom::from_seed(42);
        let mut l2 = LegacyRandom::from_seed(42);
        assert_eq!(l1.next_int(), l2.next_int());
    }

    #[test]
    fn perlin_normal_and_blended_noise_are_deterministic() {
        let mut rng1 = Xoroshiro128PlusPlus::from_seed(999);
        let mut rng2 = Xoroshiro128PlusPlus::from_seed(999);
        let n1 = NormalNoise::new(&mut rng1, -5, &[1.0, 0.5]);
        let n2 = NormalNoise::new(&mut rng2, -5, &[1.0, 0.5]);
        assert!((n1.sample(10.5, 64.0, -3.2) - n2.sample(10.5, 64.0, -3.2)).abs() < 1e-12);
    }

    #[test]
    fn density_functions_splines_and_6d_biomes_work() {
        let spline = CubicSpline::overworld_offset();
        assert!(spline.eval(-0.8) < 0.0);
        assert!(spline.eval(0.8) > 0.0);

        let biome = lookup_biome(ClimatePoint {
            temperature: 0.75,
            humidity: -0.60,
            continentalness: 0.30,
            erosion: 0.2,
            depth: 0.0,
            weirdness: 0.0,
        });
        assert_eq!(biome, VanillaBiome::Desert);
    }

    #[test]
    fn vanilla_overworld_chunk_determinism_surface_caves_aquifers_and_ores() {
        let gen1 = VanillaOverworldGenerator::new(2026);
        let gen2 = VanillaOverworldGenerator::new(2026);
        let palette = VanillaBlockPalette::default();

        let c1 = gen1.generate_chunk(0, 0, &palette);
        let c2 = gen2.generate_chunk(0, 0, &palette);
        assert_eq!(c1.get_block(0, MIN_WORLD_Y, 0), palette.bedrock);
        assert_eq!(c1.get_block(3, 5, 7), c2.get_block(3, 5, 7));

        let other = VanillaOverworldGenerator::new(99999).generate_chunk(10, -10, &palette);
        assert_eq!(other.get_block(0, MIN_WORLD_Y, 0), palette.bedrock);
    }

    #[test]
    fn generate_chunk_scratch_reuse_is_deterministic() {
        // The thread-local column-density scratch (8.19) is recycled
        // between calls on this thread; generating a different chunk in
        // between must not leak stale densities into the repeat result.
        let generator = VanillaOverworldGenerator::new(42);
        let palette = VanillaBlockPalette::default();
        let first = generator.generate_chunk(3, -2, &palette);
        let _other = generator.generate_chunk(4, -2, &palette);
        let second = generator.generate_chunk(3, -2, &palette);
        for lx in 0..16 {
            for lz in 0..16 {
                for wy in MIN_WORLD_Y..320 {
                    assert_eq!(
                        first.get_block(lx, wy, lz),
                        second.get_block(lx, wy, lz),
                        "scratch reuse changed block at ({lx}, {wy}, {lz})"
                    );
                }
            }
        }
    }

    #[test]
    fn vanilla_phase2_order_independence_vegetation_and_structures() {
        let generator = VanillaOverworldGenerator::new(777_2026);
        let palette = VanillaBlockPalette::default();

        let fwd_a = generator.generate_chunk(0, 0, &palette);
        let fwd_b = generator.generate_chunk(1, 0, &palette);

        let rev_b = generator.generate_chunk(1, 0, &palette);
        let rev_a = generator.generate_chunk(0, 0, &palette);

        assert_eq!(fwd_a.get_block(4, 65, 4), rev_a.get_block(4, 65, 4));
        assert_eq!(fwd_b.get_block(4, 65, 4), rev_b.get_block(4, 65, 4));
        assert_eq!(structures::stronghold_chunks(777_2026).len(), 128);
    }

    #[test]
    fn vanilla_nether_determinism_biomes_lava_and_bedrock() {
        let gen1 = nether::VanillaNetherGenerator::new(2026);
        let gen2 = nether::VanillaNetherGenerator::new(2026);
        let pal = nether::NetherBlockPalette::default();
        let c1 = gen1.generate_chunk(0, 0, &pal);
        let c2 = gen2.generate_chunk(0, 0, &pal);
        assert_eq!(c1.get_block(0, 0, 0), pal.bedrock);
        assert_eq!(c1.get_block(0, 127, 0), pal.bedrock);
        assert_eq!(c1.get_block(4, 20, 4), c2.get_block(4, 20, 4));
    }

    #[test]
    fn vanilla_end_main_island_pillars_and_outer_islands() {
        let generator = end::VanillaEndGenerator::new(2026);
        let pal = end::EndBlockPalette::default();
        let center = generator.generate_chunk(0, 0, &pal);
        assert_eq!(center.get_block(0, 64, 0), pal.bedrock);
        assert_eq!(generator.biome_at(0, 0), end::EndBiome::TheEnd);
        assert_ne!(generator.biome_at(1500, 1500), end::EndBiome::TheEnd);
    }

    #[test]
    fn data_driven_features_are_opt_in() {
        let generator = VanillaOverworldGenerator::new(1);
        assert!(!generator.data_driven_features);
        assert!(generator.feature_set.is_empty());
        assert!(
            generator
                .with_data_driven_features(true)
                .data_driven_features
        );
    }

    #[test]
    fn datapack_path_keeps_data_driven_passes_opt_in() {
        // Minimal datapack: the five climate noises the router requires and a
        // constant final density. Both probabilistic passes stay opt-in until
        // their parity is proven: the data-driven ore pass has no oracle
        // evidence and the carver mask has no vanilla start chain (WG-12
        // documented deviation, see `worldgen::KNOWN_MISSING`).
        let provider =
            rad_core::registry_provider::SyntheticFixtureRegistryProvider::minimal_valid();
        let mut pack = datapack::VanillaDatapack::fallback();
        for name in [
            "minecraft:temperature",
            "minecraft:vegetation",
            "minecraft:continentalness",
            "minecraft:erosion",
            "minecraft:ridge",
        ] {
            pack.noises.insert(
                name.to_owned(),
                datapack::NoiseDef {
                    first_octave: Some(-7),
                    amplitudes: Some(vec![1.0]),
                    ..Default::default()
                },
            );
        }
        pack.noise_settings
            .get_mut("overworld")
            .expect("overworld settings")
            .noise_router
            .insert(
                "final_density".to_owned(),
                serde_json::json!({"type": "minecraft:constant", "argument": 1.0}),
            );
        let generator = VanillaOverworldGenerator::from_datapack_checked(7, &pack, &provider)
            .expect("minimal datapack resolves");
        assert!(
            !generator.data_driven_features,
            "the data-driven ore pass stays opt-in until oracle parity is proven"
        );
        assert!(
            !generator.statistical_carvers,
            "statistical carvers stay opt-in until vanilla carvers land"
        );
        // A pack without biome/feature registries resolves no features, so the
        // pass is skipped rather than running empty.
        assert!(generator.feature_set.is_empty());
        // The opt-in switch still exists for oracle experiments.
        assert!(
            generator
                .with_data_driven_features(true)
                .data_driven_features
        );
    }

    /// Palette with a distinct non-zero registry ID per heuristic biome, so
    /// an unwritten (zero) biome cell can never accidentally match.
    fn distinct_biome_palette() -> VanillaBlockPalette {
        let mut palette = VanillaBlockPalette::default();
        palette.biomes.plains = 1;
        palette.biomes.forest = 2;
        palette.biomes.desert = 3;
        palette.biomes.taiga = 4;
        palette.biomes.snowy_plains = 5;
        palette.biomes.badlands = 6;
        palette.biomes.beach = 7;
        palette.biomes.river = 8;
        palette.biomes.ocean = 9;
        palette.biomes.deep_ocean = 10;
        palette.biomes.stony_peaks = 11;
        palette.biomes.snowy_peaks = 12;
        palette.biomes.lush_caves = 13;
        palette.biomes.dripstone_caves = 14;
        palette.biomes.deep_dark = 15;
        palette
    }

    #[test]
    fn heuristic_generator_populates_biome_cells_per_y_band() {
        // Regression (oracle finding): the `new` path wrote no per-Y biome
        // cells, measuring ~0% biome match against vanilla fixtures. Cells
        // must now carry the per-cell climate lookup at every Y band.
        let generator = VanillaOverworldGenerator::new(42);
        let palette = distinct_biome_palette();
        for (cx, cz) in [(0, 0), (2, -1)] {
            let col = generator.generate_chunk(cx, cz, &palette);
            for (bx, bz, world_by) in [
                (0_i32, 0_i32, 0_usize),
                (1, 2, 31),
                (3, 3, 95),
                (2, 1, 48),
                (0, 3, 16),
                (3, 0, 60),
            ] {
                let wx = cx * 16 + bx * 4;
                let wz = cz * 16 + bz * 4;
                let wy = MIN_WORLD_Y + (world_by as i32) * 4;
                let expected = palette
                    .biomes
                    .overworld(lookup_biome(generator.sample_climate(wx, wy, wz)));
                assert_ne!(expected, 0, "test palette must give every biome an ID");
                assert_eq!(
                    col.get_biome((bx * 4) as usize, wy, (bz * 4) as usize),
                    expected,
                    "biome cell mismatch at chunk ({cx},{cz}) cell ({bx},{world_by},{bz})"
                );
            }
        }
    }

    #[test]
    fn datapack_router_populates_biome_cells_per_y_band() {
        // The datapack path already wrote cells; pin that behaviour through
        // the stage-3 biome pass with a constant climate router (every cell
        // resolves the same static-table biome at a non-zero test ID).
        let provider =
            rad_core::registry_provider::SyntheticFixtureRegistryProvider::minimal_valid();
        let mut pack = datapack::VanillaDatapack::fallback();
        for name in [
            "minecraft:temperature",
            "minecraft:vegetation",
            "minecraft:continentalness",
            "minecraft:erosion",
            "minecraft:ridge",
        ] {
            pack.noises.insert(
                name.to_owned(),
                datapack::NoiseDef {
                    first_octave: Some(-7),
                    amplitudes: Some(vec![1.0]),
                    ..Default::default()
                },
            );
        }
        let settings = pack
            .noise_settings
            .get_mut("overworld")
            .expect("overworld settings");
        settings.noise_router.insert(
            "final_density".to_owned(),
            serde_json::json!({"type": "minecraft:constant", "argument": 1.0}),
        );
        for key in [
            "temperature",
            "vegetation",
            "continents",
            "erosion",
            "depth",
            "ridges",
        ] {
            settings.noise_router.insert(
                key.to_owned(),
                serde_json::json!({"type": "minecraft:constant", "argument": 0.5}),
            );
        }
        let generator = VanillaOverworldGenerator::from_datapack_checked(7, &pack, &provider)
            .expect("minimal datapack resolves");
        assert!(
            generator.climate_router.is_some(),
            "test pack must resolve a climate router"
        );
        let mut palette = distinct_biome_palette();
        palette.biomes.meadow = 16;
        palette.biomes.savanna = 17;
        palette.biomes.jungle = 18;
        palette.biomes.swamp = 19;
        palette.biomes.snowy_taiga = 20;
        palette.biomes.ice_spikes = 21;
        palette.biomes.flower_forest = 22;
        palette.biomes.birch_forest = 23;
        palette.biomes.dark_forest = 24;
        palette.biomes.grove = 25;
        palette.biomes.jagged_peaks = 26;
        palette.biomes.snowy_slopes = 27;
        palette.biomes.windswept_hills = 28;
        palette.biomes.mushroom_fields = 29;
        palette.biomes.old_growth_pine_taiga = 30;
        palette.biomes.old_growth_spruce_taiga = 31;
        let col = generator.generate_chunk(0, 0, &palette);
        for (bx, bz, world_by) in [(0_i32, 0_i32, 0_usize), (2, 1, 48), (3, 3, 95)] {
            let wx = bx * 4;
            let wz = bz * 4;
            let wy = MIN_WORLD_Y + (world_by as i32) * 4;
            let name = generator
                .biome_table
                .lookup_name(generator.sample_climate(wx, wy, wz));
            let expected = palette.biomes.by_name(name);
            assert_ne!(expected, 0, "test palette must give biome {name} an ID");
            assert_eq!(
                col.get_biome((bx * 4) as usize, wy, (bz * 4) as usize),
                expected,
                "datapack biome cell mismatch at cell ({bx},{world_by},{bz})"
            );
        }
    }

    #[test]
    fn multi_chunk_border_continuity_and_safe_spawn() {
        let generator = VanillaOverworldGenerator::new(2026);
        let h_left = generator.surface_height_at(15, 0);
        let h_right = generator.surface_height_at(16, 0);
        assert!(
            (h_left - h_right).abs() <= 8,
            "unexpected cliff seam across chunk border: {h_left} vs {h_right}"
        );
        let (_sx, sy, _sz) = generator.find_spawn_position();
        assert!(sy > SEA_LEVEL);
    }

    /// Minimal resolvable datapack: the five climate noises and a constant
    /// router (every climate component `0.5`, final density `1.0`).
    fn minimal_datapack() -> datapack::VanillaDatapack {
        let mut pack = datapack::VanillaDatapack::fallback();
        for name in [
            "minecraft:temperature",
            "minecraft:vegetation",
            "minecraft:continentalness",
            "minecraft:erosion",
            "minecraft:ridge",
        ] {
            pack.noises.insert(
                name.to_owned(),
                datapack::NoiseDef {
                    first_octave: Some(-7),
                    amplitudes: Some(vec![1.0]),
                    ..Default::default()
                },
            );
        }
        let settings = pack
            .noise_settings
            .get_mut("overworld")
            .expect("overworld settings");
        settings.noise_router.insert(
            "final_density".to_owned(),
            serde_json::json!({"type": "minecraft:constant", "argument": 1.0}),
        );
        for key in [
            "temperature",
            "vegetation",
            "continents",
            "erosion",
            "depth",
            "ridges",
        ] {
            settings.noise_router.insert(
                key.to_owned(),
                serde_json::json!({"type": "minecraft:constant", "argument": 0.5}),
            );
        }
        pack
    }

    /// Inserts the Overworld dimension entry pointing at `type`.
    fn insert_overworld_dimension(pack: &mut datapack::VanillaDatapack, kind: &str) {
        pack.dimensions.insert(
            "minecraft:overworld".to_owned(),
            datapack::DimensionDef {
                kind: Some(kind.to_owned()),
                generator: Some(datapack::DimensionGeneratorDef {
                    kind: "minecraft:noise".to_owned(),
                    biome_source: Some(datapack::BiomeSourceDef {
                        kind: "minecraft:multi_noise".to_owned(),
                        preset: Some("minecraft:overworld".to_owned()),
                        biomes: None,
                    }),
                    settings: None,
                }),
            },
        );
    }

    #[test]
    fn datapack_biome_parameter_list_drives_biome_table() {
        let provider =
            rad_core::registry_provider::SyntheticFixtureRegistryProvider::minimal_valid();
        let mut pack = minimal_datapack();
        insert_overworld_dimension(&mut pack, "minecraft:overworld");
        pack.multi_noise_parameter_lists.insert(
            "minecraft:overworld".to_owned(),
            datapack::MultiNoiseParameterListDef {
                biomes: vec![datapack::MultiNoiseParameterEntry {
                    biome: "minecraft:stony_peaks".to_owned(),
                    parameters: serde_json::json!({
                        "temperature": [-1.0, 1.0],
                        "humidity": [-1.0, 1.0],
                        "continentalness": [-1.0, 1.0],
                        "erosion": [-1.0, 1.0],
                        "depth": [-1.0, 1.0],
                        "weirdness": [-1.0, 1.0],
                        "offset": 0.0,
                    }),
                }],
            },
        );
        let generator = VanillaOverworldGenerator::from_datapack_checked(7, &pack, &provider)
            .expect("minimal datapack resolves");
        // The single parameter entry covers every climate point, so the loaded
        // list (not the static table) must answer the lookup.
        assert_eq!(
            generator
                .biome_table
                .lookup_name(generator.sample_climate(0, 64, 0)),
            "minecraft:stony_peaks"
        );
    }

    #[test]
    fn datapack_dimension_type_attaches_to_known_dimensions() {
        let provider =
            rad_core::registry_provider::SyntheticFixtureRegistryProvider::minimal_valid();
        let mut pack = minimal_datapack();
        insert_overworld_dimension(&mut pack, "minecraft:overworld");
        pack.dimension_types.insert(
            "minecraft:overworld".to_owned(),
            datapack::DimensionTypeDef {
                min_y: Some(-64),
                height: Some(384),
                logical_height: Some(320),
                ..Default::default()
            },
        );
        let registry = DimensionRegistry::from_datapack(&pack);
        assert_eq!(
            registry
                .get(crate::world_core::worldgen::DimensionId::Overworld)
                .logical_height,
            320
        );
        // Dimensions without a datapack entry keep the compiled window.
        assert_eq!(
            registry.get(crate::world_core::worldgen::DimensionId::Nether),
            DimensionTypeData::NETHER
        );
        let generator = VanillaOverworldGenerator::from_datapack_checked(7, &pack, &provider)
            .expect("minimal datapack resolves");
        assert_eq!(generator.dimension_type().min_y, -64);
        assert_eq!(generator.dimension_type().height, 384);
        assert_eq!(generator.dimension_type().logical_height, 320);
    }

    #[test]
    fn datapack_structure_sets_override_candidate_grid() {
        let provider =
            rad_core::registry_provider::SyntheticFixtureRegistryProvider::minimal_valid();
        let mut pack = minimal_datapack();
        pack.structure_sets.insert(
            "minecraft:village".to_owned(),
            datapack::StructureSetDef {
                structures: vec![datapack::WeightedStructureDef {
                    structure: "minecraft:village_plains".to_owned(),
                    weight: 1,
                }],
                placement: datapack::StructurePlacementDef {
                    kind: "minecraft:random_spread".to_owned(),
                    salt: 10387312,
                    spacing: Some(1),
                    separation: Some(0),
                    ..Default::default()
                },
            },
        );
        pack.structure_defs.insert(
            "minecraft:village_plains".to_owned(),
            datapack::StructureDef {
                kind: "minecraft:jigsaw".to_owned(),
                biomes: Some(datapack::BiomeListDef::One(
                    "#minecraft:has_structure/village_plains".to_owned(),
                )),
                ..Default::default()
            },
        );
        pack.structure_biome_tags.insert(
            "minecraft:has_structure/village_plains".to_owned(),
            vec!["minecraft:plains".to_owned()],
        );
        let generator = VanillaOverworldGenerator::from_datapack_checked(7, &pack, &provider)
            .expect("minimal datapack resolves");
        let grid = generator
            .structure_placement(structures::StructureKind::Village)
            .expect("village grid from datapack");
        assert_eq!((grid.spacing, grid.separation, grid.salt), (1, 0, 10387312));

        // Spacing 1 makes every chunk a region origin. At (100, 100) the
        // built-in 34-chunk grid cannot produce a village start (region origins
        // are multiples of 34 plus at most 26), so the reference can only come
        // from the datapack grid.
        let chunk = (100, 100);
        let village = structures::StructureKind::Village;
        let builtin = structures::structure_references_for_chunk(
            generator.seed,
            chunk.0,
            chunk.1,
            &|_, _| "minecraft:plains",
        );
        assert!(!builtin.iter().any(|start| start.kind == village
            && start.chunk_x == chunk.0
            && start.chunk_z == chunk.1));
        assert!(
            generator
                .datapack_start_chunks_for_chunk(
                    village,
                    grid,
                    chunk.0,
                    chunk.1,
                    &|_, _| "minecraft:plains"
                )
                .contains(&chunk)
        );

        // The has_structure tag gates the origin biome.
        assert!(
            !generator
                .datapack_start_chunks_for_chunk(
                    village,
                    grid,
                    chunk.0,
                    chunk.1,
                    &|_, _| "minecraft:desert"
                )
                .contains(&chunk)
        );
    }

    /// Hash of every block state and biome cell of one generated column.
    fn chunk_hash(col: &ChunkColumn) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for lx in 0..16usize {
            for lz in 0..16usize {
                for wy in MIN_WORLD_Y..MIN_WORLD_Y + COLUMN_HEIGHT as i32 {
                    col.get_block(lx, wy, lz).hash(&mut hasher);
                }
            }
        }
        for bx in 0..4usize {
            for bz in 0..4usize {
                for by in 0..(OVERWORLD_SECTIONS * 4) {
                    let wy = MIN_WORLD_Y + (by as i32) * 4;
                    col.get_biome(bx * 4, wy, bz * 4).hash(&mut hasher);
                }
            }
        }
        hasher.finish()
    }

    #[test]
    fn datapack_path_chunk_hash_is_deterministic() {
        let provider =
            rad_core::registry_provider::SyntheticFixtureRegistryProvider::minimal_valid();
        let pack = minimal_datapack();
        let first = VanillaOverworldGenerator::from_datapack_checked(42, &pack, &provider)
            .expect("minimal datapack resolves");
        let second = VanillaOverworldGenerator::from_datapack_checked(42, &pack, &provider)
            .expect("minimal datapack resolves");
        let palette = VanillaBlockPalette::default();
        for (cx, cz) in [(0, 0), (3, -2)] {
            assert_eq!(
                chunk_hash(&first.generate_chunk(cx, cz, &palette)),
                chunk_hash(&second.generate_chunk(cx, cz, &palette)),
                "datapack-path chunk ({cx},{cz}) must be deterministic"
            );
        }
    }
}
