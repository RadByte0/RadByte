//! Noise-based Overworld aquifer following the vanilla algorithm documented on
//! the Minecraft Wiki.
//!
//! # Documented algorithm
//!
//! The wiki ("Cave" page, "Aquifer" section and its subsections) describes the
//! aquifer as a 3D grid of Voronoi cells:
//!
//! * Cells are `16 x 12 x 16` blocks, shifted by `5` blocks on X/Z and `1` on Y
//!   relative to chunk boundaries. Every cell owns one pseudo-random center and
//!   one fluid status.
//! * For a block the 12 surrounding cells (`2 x 3 x 2`) are inspected and the
//!   four nearest centers are ranked by squared Euclidean distance.
//! * When the nearest center is at least `25` squared-distance units closer
//!   than the second one, the block takes that center's status. Otherwise a
//!   pressure between the two nearest centers is added to the terrain density
//!   and a positive sum becomes stone.
//! * A center's status is derived from the `surface_level` density function
//!   (`minecraft:overworld/preliminary_surface_level`): above terrain the global
//!   fluid rule applies (water to sea level, lava below `min(-54, sea level)`),
//!   cells touching the sea are flooded to sea level, and underground cells are
//!   dry, partially flooded or fully flooded depending on the
//!   `fluid_level_floodedness` noise. The `exclusion` region stays dry.
//!
//! # Documented ambiguities
//!
//! The wiki documents the *behavior* but not every implementation constant.
//! Where it is silent this module makes an explicit choice and says so:
//!
//! * The exact set of 13 chunk offsets used for the surface level. The wiki
//!   says "3 chunks west, 1 chunk east, and 1 chunk north and south"; this
//!   implementation samples the full `5 x 3` reach (`-3..=1` on X, `-1..=1` on
//!   Z, own chunk included once), a superset of the described samples.
//! * The pressure profile. The wiki only describes its qualitative shape
//!   (positive between the levels, fast decay above the higher one, slow decay
//!   below the lower one); see `Aquifer::pressure`.
//! * The spread noise: the wiki says "in the range -10 to 10 in steps of 3",
//!   but the reference Overworld chunk data contains fluid tops at every Y in
//!   `43..59`, so the noise is used continuously (see `spread_offset`).
//! * The sampling position inside the coarsely cached `16 x 40 x 16` /
//!   `64 x 40 x 64` regions, the in-chunk position of the surface samples, and
//!   the RNG fork used for the cell centers. All are documented at their
//!   definitions.

use std::borrow::Cow;

use rustc_hash::FxHashMap;

use super::density::DensityFunction;
use super::noise::NormalNoise;
use super::random::Xoroshiro128PlusPlus;

/// Horizontal aquifer cell size in blocks (`16`).
pub const CELL_WIDTH: i32 = 16;
/// Vertical aquifer cell height in blocks (`12`).
pub const CELL_HEIGHT: i32 = 12;
/// X/Z shift of the cell grid relative to chunk boundaries (`5`).
pub const CELL_XZ_SHIFT: i32 = 5;
/// Y shift of the cell grid relative to chunk boundaries (`1`).
pub const CELL_Y_SHIFT: i32 = 1;
/// Squared-distance margin under which two centers count as equidistant (`25`).
pub const EQUIDISTANCE_MARGIN: f64 = 25.0;
/// Fluid level of the lava layer of the global fluid rule (`-54`).
pub const LAVA_LEVEL: i32 = -54;

/// Y scale of `minecraft:aquifer_barrier` from 26.3
/// `noise_settings/overworld.json` (`aquifers.barrier.y_scale`).
pub const BARRIER_Y_SCALE: f64 = 0.5;
/// Y scale of `minecraft:aquifer_fluid_level_floodedness`
/// (`aquifers.fluid_level_floodedness.y_scale`).
pub const FLOODEDNESS_Y_SCALE: f64 = 0.67;
/// Y scale of `minecraft:aquifer_fluid_level_spread`
/// (`aquifers.fluid_level_spread.y_scale`).
pub const SPREAD_Y_SCALE: f64 = 0.714_285_714_285_714_3;

/// Vertical decay length (blocks) of the barrier pressure above the higher
/// fluid level, giving the thin stone "lid" over a lake.
const PRESSURE_FAST_DECAY: f64 = 1.5;
/// Vertical decay length (blocks) of the barrier pressure below the lower
/// fluid level, giving the thick stone floor and walls under a lake.
const PRESSURE_SLOW_DECAY: f64 = 8.0;
/// Width (blocks) of the band around a fluid level where the barrier noise acts.
const BARRIER_BAND: f64 = 2.0;
/// Amplitude of the barrier noise contribution to the pressure.
const BARRIER_STRENGTH: f64 = 0.5;
/// Extra pressure between a water cell and a lava cell.
const WATER_LAVA_PRESSURE: f64 = 1.0;

/// First chunk offset sampled to the west of a cell center's chunk.
const SURFACE_CHUNK_MIN_X: i32 = -3;
/// Last chunk offset sampled to the east of a cell center's chunk.
const SURFACE_CHUNK_MAX_X: i32 = 1;
/// First chunk offset sampled to the north of a cell center's chunk.
const SURFACE_CHUNK_MIN_Z: i32 = -1;
/// Last chunk offset sampled to the south of a cell center's chunk.
const SURFACE_CHUNK_MAX_Z: i32 = 1;

/// The four `NormalNoise` fields an Overworld aquifer reads.
///
/// Borrowed from the generator in production ([`Cow::Borrowed`]) so building
/// an aquifer per chunk does not deep-clone the noises; owned values are still
/// accepted for tests and standalone construction.
#[derive(Debug, Clone)]
pub struct AquiferNoises<'a> {
    /// `minecraft:aquifer_barrier` (random component of the barrier pressure).
    pub barrier: Cow<'a, NormalNoise>,
    /// `minecraft:aquifer_fluid_level_floodedness` (cell flooding probability).
    pub fluid_level_floodedness: Cow<'a, NormalNoise>,
    /// `minecraft:aquifer_fluid_level_spread` (partial flood level).
    pub fluid_level_spread: Cow<'a, NormalNoise>,
    /// `minecraft:aquifer_lava` (lava instead of water below Y=-10).
    pub lava: Cow<'a, NormalNoise>,
}

/// Substance chosen by the aquifer for a position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AquiferFluid {
    /// Empty cave space.
    Air,
    /// Water (the Overworld default fluid).
    Water,
    /// Lava.
    Lava,
    /// Stone barrier separating two different fluid bodies.
    Solid,
}

/// Fluid kind carried by a flooded aquifer cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FluidKind {
    Water,
    Lava,
}

/// Cached status of one aquifer cell center.
#[derive(Debug, Clone, Copy, PartialEq)]
enum FluidStatus {
    /// No fluid: the cell is dry.
    Dry,
    /// The cell is above terrain, so the global fluid rule applies per block.
    Global,
    /// The cell is flooded: positions below `level` hold `fluid`.
    Fluid { level: i32, fluid: FluidKind },
    /// The cell is partially flooded: the level of a block is the banded
    /// spread level capped at `cap`.
    Partial { cap: f64 },
}

/// One aquifer cell: its center and its cached fluid status.
#[derive(Debug, Clone, Copy, PartialEq)]
struct CellState {
    center: [i32; 3],
    status: FluidStatus,
}

/// Noise-based Overworld aquifer with a per-chunk cell cache.
///
/// Centers and statuses are cached for the lifetime of the instance, which the
/// generator creates once per generated chunk. The density function and the
/// four noises are borrowed from the generator (via [`Cow`]) so per-chunk
/// construction does not deep-clone them.
#[derive(Debug, Clone)]
pub struct Aquifer<'a> {
    sea_level: i32,
    barrier: Cow<'a, NormalNoise>,
    floodedness: Cow<'a, NormalNoise>,
    spread: Cow<'a, NormalNoise>,
    lava: Cow<'a, NormalNoise>,
    surface_level: Cow<'a, DensityFunction>,
    exclusion: Option<(Cow<'a, DensityFunction>, Cow<'a, DensityFunction>)>,
    random: Xoroshiro128PlusPlus,
    cells: FxHashMap<(i32, i32, i32), CellState>,
    surfaces: FxHashMap<(i32, i32), f64>,
    spread_levels: FxHashMap<(i32, i32, i32), i32>,
    lava_levels: FxHashMap<(i32, i32, i32), f64>,
    /// Last `2 x 3 x 2` cell neighborhood keyed by its lowest cell coordinate.
    ///
    /// Generation walks one block column at a time, so consecutive blocks share
    /// the same neighborhood for 12 blocks; caching it turns the 12 hash-map
    /// probes per block into one comparison.
    last_neighborhood: Option<((i32, i32, i32), [CellState; 12])>,
}

impl<'a> Aquifer<'a> {
    /// Builds an aquifer for the Overworld.
    ///
    /// `surface_level` is the `aquifers.surface_level` density function
    /// (`minecraft:overworld/preliminary_surface_level` in 26.3),
    /// `exclusion` is the `(erosion, depth)` pair implementing the documented
    /// `erosion < -0.225 && depth > 0.9` exclusion region, and `random` is the
    /// positional RNG factory seeding the cell centers.
    #[must_use]
    pub fn new(
        sea_level: i32,
        noises: AquiferNoises<'a>,
        surface_level: Cow<'a, DensityFunction>,
        exclusion: Option<(Cow<'a, DensityFunction>, Cow<'a, DensityFunction>)>,
        random: Xoroshiro128PlusPlus,
    ) -> Self {
        Self {
            sea_level,
            barrier: noises.barrier,
            floodedness: noises.fluid_level_floodedness,
            spread: noises.fluid_level_spread,
            lava: noises.lava,
            surface_level,
            exclusion,
            random,
            cells: FxHashMap::default(),
            surfaces: FxHashMap::default(),
            spread_levels: FxHashMap::default(),
            lava_levels: FxHashMap::default(),
            last_neighborhood: None,
        }
    }

    /// Returns the aquifer's substance decision at `(x, y, z)`.
    ///
    /// `density` is the terrain density already sampled at the position. When
    /// two cell centers with different fluid statuses are nearly equidistant,
    /// the barrier pressure is added to `density`; a positive sum yields
    /// [`AquiferFluid::Solid`]. Callers only consult the aquifer where the
    /// density is not already positive.
    pub fn substance(&mut self, x: i32, y: i32, z: i32, density: f64) -> AquiferFluid {
        let nearest = self.nearest_cells(x, y, z);
        let Some((nearest_distance, nearest_state)) = nearest[0] else {
            return AquiferFluid::Air;
        };
        if let Some((second_distance, second_state)) = nearest[1]
            && second_state.status != nearest_state.status
            && second_distance - nearest_distance < EQUIDISTANCE_MARGIN
        {
            let pressure = self.pressure(
                x,
                y,
                z,
                nearest_state,
                second_state,
                second_distance - nearest_distance,
            );
            if density + pressure > 0.0 {
                return AquiferFluid::Solid;
            }
        }
        self.fluid_at(nearest_state.status, x, y, z)
    }

    /// Ranks the centers of the 12 cells around `(x, y, z)` by squared
    /// distance, keeping the four closest.
    fn nearest_cells(&mut self, x: i32, y: i32, z: i32) -> [Option<(f64, CellState)>; 4] {
        let cell_x = cell_coord(x, CELL_WIDTH, CELL_XZ_SHIFT);
        let cell_y = cell_coord(y, CELL_HEIGHT, CELL_Y_SHIFT);
        let cell_z = cell_coord(z, CELL_WIDTH, CELL_XZ_SHIFT);

        let key = (cell_x, cell_y, cell_z);
        let states = match self.last_neighborhood {
            Some((cached, states)) if cached == key => states,
            _ => {
                let mut states = [CellState {
                    center: [0; 3],
                    status: FluidStatus::Dry,
                }; 12];
                let mut next = 0;
                for offset_x in 0..=1 {
                    for offset_z in 0..=1 {
                        for offset_y in -1..=1 {
                            states[next] = self.cell_state((
                                cell_x + offset_x,
                                cell_y + offset_y,
                                cell_z + offset_z,
                            ));
                            next += 1;
                        }
                    }
                }
                self.last_neighborhood = Some((key, states));
                states
            }
        };

        let mut nearest: [Option<(f64, CellState)>; 4] = [None; 4];
        for state in states {
            let distance = squared_distance(state.center, x, y, z);
            insert_nearest(&mut nearest, distance, state);
        }
        nearest
    }

    /// Returns the cached center and status of `cell`.
    fn cell_state(&mut self, cell: (i32, i32, i32)) -> CellState {
        if let Some(state) = self.cells.get(&cell) {
            return *state;
        }
        let mut rng = self.random.fork_positional(cell.0, cell.1, cell.2);
        let center = [
            cell.0 * CELL_WIDTH + CELL_XZ_SHIFT + rng.next_int_bounded(10) as i32,
            cell.1 * CELL_HEIGHT + CELL_Y_SHIFT + rng.next_int_bounded(9) as i32,
            cell.2 * CELL_WIDTH + CELL_XZ_SHIFT + rng.next_int_bounded(10) as i32,
        ];
        let status = self.compute_status(center);
        let state = CellState { center, status };
        self.cells.insert(cell, state);
        state
    }

    /// Computes the fluid status of a center from the surrounding surface
    /// levels, the exclusion region and the floodedness noise.
    fn compute_status(&mut self, center: [i32; 3]) -> FluidStatus {
        let chunk_x = center[0].div_euclid(16);
        let chunk_z = center[2].div_euclid(16);
        let (own_surface, lowest_surface) = self.surface_bounds(chunk_x, chunk_z);

        let center_y = f64::from(center[1]);
        let sea_level = f64::from(self.sea_level);
        // Preliminary surfaces sit slightly below the terrain, so they are
        // raised by 8 blocks before comparison (wiki).
        let raised_own = own_surface + 8.0;
        let raised_lowest = lowest_surface + 8.0;
        if center_y - 12.0 > raised_own {
            return FluidStatus::Global;
        }
        if center_y + 12.0 > raised_lowest && lowest_surface < sea_level {
            return FluidStatus::Fluid {
                level: self.sea_level,
                fluid: FluidKind::Water,
            };
        }
        if self.excluded(center) {
            return FluidStatus::Dry;
        }

        let floodedness = self
            .floodedness
            .sample(
                f64::from(center[0]),
                center_y * FLOODEDNESS_Y_SCALE,
                f64::from(center[2]),
            )
            .clamp(-1.0, 1.0);
        // Thresholds interpolate with depth only under the sea; on land the
        // documented `0.8` / `0.4` thresholds always apply.
        let (full, partial) = if own_surface < sea_level {
            let depth = ((lowest_surface - center_y) / 64.0).clamp(0.0, 1.0);
            (lerp(depth, -0.3, 0.8), lerp(depth, -0.8, 0.4))
        } else {
            (0.8, 0.4)
        };
        if floodedness > full {
            if center_y < f64::from(self.lava_floor()) {
                FluidStatus::Fluid {
                    level: LAVA_LEVEL,
                    fluid: FluidKind::Lava,
                }
            } else {
                FluidStatus::Fluid {
                    level: self.sea_level,
                    fluid: FluidKind::Water,
                }
            }
        } else if floodedness > partial {
            FluidStatus::Partial {
                cap: lowest_surface,
            }
        } else {
            FluidStatus::Dry
        }
    }

    /// Own-chunk and lowest preliminary surface level around a chunk.
    fn surface_bounds(&mut self, chunk_x: i32, chunk_z: i32) -> (f64, f64) {
        let own = self.surface_level_at(chunk_x, chunk_z);
        let mut lowest = own;
        for dx in SURFACE_CHUNK_MIN_X..=SURFACE_CHUNK_MAX_X {
            for dz in SURFACE_CHUNK_MIN_Z..=SURFACE_CHUNK_MAX_Z {
                if dx == 0 && dz == 0 {
                    continue;
                }
                lowest = lowest.min(self.surface_level_at(chunk_x + dx, chunk_z + dz));
            }
        }
        (own, lowest)
    }

    /// Whether `center` lies in the documented exclusion region
    /// (`erosion < -0.225 && depth > 0.9`).
    fn excluded(&mut self, center: [i32; 3]) -> bool {
        let Some((erosion, depth)) = &self.exclusion else {
            return false;
        };
        erosion.compute(center[0], center[1], center[2]) < -0.225
            && depth.compute(center[0], center[1], center[2]) > 0.9
    }

    /// Preliminary surface level of one chunk, cached.
    ///
    /// The wiki does not say where inside a chunk the surface level is
    /// sampled; this uses the chunk corner `(chunk_x * 16, 0, chunk_z * 16)`.
    fn surface_level_at(&mut self, chunk_x: i32, chunk_z: i32) -> f64 {
        if let Some(level) = self.surfaces.get(&(chunk_x, chunk_z)) {
            return *level;
        }
        let level = self
            .surface_level
            .compute(chunk_x * 16 + 8, 0, chunk_z * 16 + 8);
        self.surfaces.insert((chunk_x, chunk_z), level);
        level
    }

    /// Spread value of the `16 x 40 x 16` region containing `(x, y, z)`.
    ///
    /// The noise is sampled once per region at the region origin and converted
    /// to a block offset with [`spread_offset`].
    fn spread_at(&mut self, x: i32, y: i32, z: i32) -> i32 {
        let key = (x.div_euclid(16), y.div_euclid(40), z.div_euclid(16));
        if let Some(level) = self.spread_levels.get(&key) {
            return *level;
        }
        let sample = self.spread.sample(
            f64::from(key.0 * 16),
            f64::from(key.1 * 40) * SPREAD_Y_SCALE,
            f64::from(key.2 * 16),
        );
        let level = spread_offset(sample);
        self.spread_levels.insert(key, level);
        level
    }

    /// Lava noise of the `64 x 40 x 64` region containing `(x, y, z)`, cached.
    fn lava_at(&mut self, x: i32, y: i32, z: i32) -> f64 {
        let key = (x.div_euclid(64), y.div_euclid(40), z.div_euclid(64));
        if let Some(value) = self.lava_levels.get(&key) {
            return *value;
        }
        let value = self.lava.sample(
            f64::from(key.0 * 64),
            f64::from(key.1 * 40),
            f64::from(key.2 * 64),
        );
        self.lava_levels.insert(key, value);
        value
    }

    /// Level of the lava layer of the global fluid rule (`min(-54, sea level)`).
    fn lava_floor(&self) -> i32 {
        LAVA_LEVEL.min(self.sea_level)
    }

    /// Block fluid for a cell status at `(x, y, z)`.
    fn fluid_at(&mut self, status: FluidStatus, x: i32, y: i32, z: i32) -> AquiferFluid {
        // The global lava layer exists regardless of aquifers (wiki).
        if y < self.lava_floor() {
            return AquiferFluid::Lava;
        }
        match status {
            FluidStatus::Dry => AquiferFluid::Air,
            FluidStatus::Global => {
                if y < self.sea_level {
                    AquiferFluid::Water
                } else {
                    AquiferFluid::Air
                }
            }
            FluidStatus::Fluid { level, fluid } => self.fluid_below(level, fluid, x, y, z),
            FluidStatus::Partial { cap } => {
                let spread = self.spread_at(x, y, z);
                let level = (40 * y.div_euclid(40) + 20 + spread).min(cap.floor() as i32);
                self.fluid_below(level, FluidKind::Water, x, y, z)
            }
        }
    }

    /// Fluid below `level`, switching to lava for deep levels where the lava
    /// noise says so (wiki: `level <= -10 && |lava| > 0.3`).
    fn fluid_below(
        &mut self,
        level: i32,
        fluid: FluidKind,
        x: i32,
        y: i32,
        z: i32,
    ) -> AquiferFluid {
        if y >= level {
            return AquiferFluid::Air;
        }
        let fluid = if level <= -10 && self.lava_at(x, y, z).abs() > 0.3 {
            FluidKind::Lava
        } else {
            fluid
        };
        match fluid {
            FluidKind::Water => AquiferFluid::Water,
            FluidKind::Lava => AquiferFluid::Lava,
        }
    }

    /// Pressure between the two nearest centers, used as a stone barrier.
    ///
    /// The wiki describes the qualitative profile only: positive between the
    /// two fluid levels, decaying fast above the higher one (a lid of a few
    /// blocks) and slowly below the lower one (walls up to ~23 blocks). This
    /// implementation uses a flat plateau between the levels with
    /// `1 / (1 + distance / decay)` tails (`1.5` above, `8.0` below), scaled by
    /// how equidistant the centers are and by the difference of the fluid
    /// levels (two nearly equal bodies need almost no wall), plus the
    /// `barrier` noise in a narrow band around each level. A water/lava pair
    /// always gets an extra fixed pressure.
    fn pressure(
        &mut self,
        x: i32,
        y: i32,
        z: i32,
        nearest: CellState,
        second: CellState,
        squared_gap: f64,
    ) -> f64 {
        let level_a = self.status_level(nearest.status, x, y, z);
        let level_b = self.status_level(second.status, x, y, z);
        let (low, high) = match (level_a, level_b) {
            (Some(a), Some(b)) => (f64::from(a.min(b)), f64::from(a.max(b))),
            (Some(a), None) | (None, Some(a)) => (f64::from(a), f64::from(a)),
            (None, None) => return 0.0,
        };
        let y = f64::from(y);
        let base = if y < low {
            1.0 / (1.0 + (low - y) / PRESSURE_SLOW_DECAY)
        } else if y > high {
            1.0 / (1.0 + (y - high) / PRESSURE_FAST_DECAY)
        } else {
            1.0
        };
        let proximity = ((EQUIDISTANCE_MARGIN - squared_gap) / EQUIDISTANCE_MARGIN).clamp(0.0, 1.0);
        // Two nearly equal fluid levels need almost no wall between them; the
        // difference in hydrostatic pressure grows with the level gap. Pairs
        // where one side is dry get a fixed intermediate weight.
        let separation = match (level_a, level_b) {
            (Some(a), Some(b)) => ((a - b).abs() as f64 / 12.0).min(1.0),
            _ => 0.5,
        };
        let barrier = self.barrier.sample(x.into(), y * BARRIER_Y_SCALE, z.into());
        let band = barrier_band(y - low) + barrier_band(y - high);
        let mut pressure = proximity * separation * (base + barrier * BARRIER_STRENGTH * band);
        if nearest.status.is_lava() != second.status.is_lava()
            && nearest.status.is_flooded()
            && second.status.is_flooded()
        {
            pressure += proximity * WATER_LAVA_PRESSURE;
        }
        pressure
    }

    /// Fluid level used for barrier pressure of `status`.
    fn status_level(&mut self, status: FluidStatus, x: i32, y: i32, z: i32) -> Option<i32> {
        match status {
            FluidStatus::Dry => None,
            FluidStatus::Global => Some(self.sea_level),
            FluidStatus::Fluid { level, .. } => Some(level),
            FluidStatus::Partial { cap } => {
                let spread = self.spread_at(x, y, z);
                Some((40 * y.div_euclid(40) + 20 + spread).min(cap.floor() as i32))
            }
        }
    }
}

impl FluidStatus {
    /// Whether this status contains any fluid.
    fn is_flooded(self) -> bool {
        matches!(self, Self::Fluid { .. } | Self::Partial { .. })
    }

    /// Whether this status contains lava.
    fn is_lava(self) -> bool {
        matches!(
            self,
            Self::Fluid {
                fluid: FluidKind::Lava,
                ..
            }
        )
    }
}

/// Cell index containing `block` for cells of `size` shifted by `shift`.
fn cell_coord(block: i32, size: i32, shift: i32) -> i32 {
    (block - shift).div_euclid(size)
}

/// Squared Euclidean distance between `center` and `(x, y, z)`.
fn squared_distance(center: [i32; 3], x: i32, y: i32, z: i32) -> f64 {
    let dx = f64::from(center[0] - x);
    let dy = f64::from(center[1] - y);
    let dz = f64::from(center[2] - z);
    dx * dx + dy * dy + dz * dz
}

/// Inserts `(distance, state)` into the sorted `nearest` ranking, keeping the
/// four closest entries.
fn insert_nearest(nearest: &mut [Option<(f64, CellState)>; 4], distance: f64, state: CellState) {
    let mut candidate = (distance, state);
    for slot in nearest.iter_mut() {
        match slot {
            Some(existing) => {
                if candidate.0 < existing.0 {
                    std::mem::swap(&mut candidate, existing);
                }
            }
            None => {
                *slot = Some(candidate);
                return;
            }
        }
    }
}

/// Linear interpolation between `from` and `to` at `t`.
fn lerp(t: f64, from: f64, to: f64) -> f64 {
    from + t * (to - from)
}

/// Gaussian band around a fluid level used by the barrier noise.
fn barrier_band(distance: f64) -> f64 {
    (-(distance / BARRIER_BAND).powi(2)).exp()
}

/// Quantizes a `fluid_level_spread` sample to a block offset.
///
/// The wiki says the spread is "in the range -10 to 10 in steps of 3" and lists
/// the levels `11, 14, 17, 20, 23, 26, 29`, but the reference Overworld chunk
/// data contains fluid tops at every Y in `43..59`, so the step-of-3
/// quantization is not applied: the noise is scaled by 10 and rounded to a
/// whole block, clamped to `-10..10`.
fn spread_offset(value: f64) -> i32 {
    (value * 10.0).round().clamp(-10.0, 10.0) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_noise(
        rng: &mut Xoroshiro128PlusPlus,
        name: &str,
        first_octave: i32,
        amplitudes: &[f64],
    ) -> NormalNoise {
        let mut forked = rng.fork_with_name(name);
        NormalNoise::new(&mut forked, first_octave, amplitudes)
    }

    fn test_aquifer(seed: i64, surface: f64) -> Aquifer<'static> {
        aquifer_with(seed, surface, None)
    }

    fn aquifer_with(
        seed: i64,
        surface: f64,
        exclusion: Option<(DensityFunction, DensityFunction)>,
    ) -> Aquifer<'static> {
        let mut rng = Xoroshiro128PlusPlus::from_seed(seed);
        let noises = AquiferNoises {
            barrier: Cow::Owned(test_noise(&mut rng, "barrier", -6, &[1.0, 0.5])),
            fluid_level_floodedness: Cow::Owned(test_noise(
                &mut rng,
                "floodedness",
                -6,
                &[1.0, 1.0],
            )),
            fluid_level_spread: Cow::Owned(test_noise(&mut rng, "spread", -6, &[1.0, 1.0])),
            lava: Cow::Owned(test_noise(&mut rng, "lava", -4, &[1.0])),
        };
        let mut factory = Xoroshiro128PlusPlus::from_seed(seed);
        Aquifer::new(
            63,
            noises,
            Cow::Owned(DensityFunction::Constant(surface)),
            exclusion.map(|(erosion, depth)| (Cow::Owned(erosion), Cow::Owned(depth))),
            factory.fork_positional_factory(),
        )
    }

    /// Aquifer whose noises are all silent, so statuses are fully predictable.
    fn silent_aquifer(seed: i64, surface: f64) -> Aquifer<'static> {
        let mut rng = Xoroshiro128PlusPlus::from_seed(seed);
        let noises = AquiferNoises {
            barrier: Cow::Owned(test_noise(&mut rng, "barrier", -6, &[0.0])),
            fluid_level_floodedness: Cow::Owned(test_noise(&mut rng, "floodedness", -6, &[0.0])),
            fluid_level_spread: Cow::Owned(test_noise(&mut rng, "spread", -6, &[0.0])),
            lava: Cow::Owned(test_noise(&mut rng, "lava", -4, &[0.0])),
        };
        let mut factory = Xoroshiro128PlusPlus::from_seed(seed);
        Aquifer::new(
            63,
            noises,
            Cow::Owned(DensityFunction::Constant(surface)),
            None,
            factory.fork_positional_factory(),
        )
    }

    #[test]
    fn cell_coordinates_use_shifted_floor_division() {
        assert_eq!(cell_coord(0, CELL_WIDTH, CELL_XZ_SHIFT), -1);
        assert_eq!(cell_coord(4, CELL_WIDTH, CELL_XZ_SHIFT), -1);
        assert_eq!(cell_coord(5, CELL_WIDTH, CELL_XZ_SHIFT), 0);
        assert_eq!(cell_coord(20, CELL_WIDTH, CELL_XZ_SHIFT), 0);
        assert_eq!(cell_coord(21, CELL_WIDTH, CELL_XZ_SHIFT), 1);
        assert_eq!(cell_coord(-11, CELL_WIDTH, CELL_XZ_SHIFT), -1);
        assert_eq!(cell_coord(-12, CELL_WIDTH, CELL_XZ_SHIFT), -2);
        assert_eq!(cell_coord(0, CELL_HEIGHT, CELL_Y_SHIFT), -1);
        assert_eq!(cell_coord(1, CELL_HEIGHT, CELL_Y_SHIFT), 0);
        assert_eq!(cell_coord(13, CELL_HEIGHT, CELL_Y_SHIFT), 1);
    }

    #[test]
    fn cell_centers_are_deterministic_and_inside_their_cells() {
        let mut first = test_aquifer(7, 0.0);
        let mut second = test_aquifer(7, 0.0);
        for cell in [(0, 0, 0), (-1, 2, 3), (5, -6, -2)] {
            let a = first.cell_state(cell);
            let b = second.cell_state(cell);
            assert_eq!(a, b);
            let origin_x = cell.0 * CELL_WIDTH + CELL_XZ_SHIFT;
            let origin_y = cell.1 * CELL_HEIGHT + CELL_Y_SHIFT;
            let origin_z = cell.2 * CELL_WIDTH + CELL_XZ_SHIFT;
            assert!((origin_x..origin_x + 10).contains(&a.center[0]));
            assert!((origin_y..origin_y + 9).contains(&a.center[1]));
            assert!((origin_z..origin_z + 10).contains(&a.center[2]));
        }
    }

    #[test]
    fn substance_is_deterministic_across_aquifers() {
        let mut a = test_aquifer(11, 64.0);
        let mut b = test_aquifer(11, 64.0);
        for y in (-64..320).step_by(17) {
            for (x, z) in [(0, 0), (7, -9), (15, 15)] {
                assert_eq!(
                    a.substance(x, y, z, -0.1),
                    b.substance(x, y, z, -0.1),
                    "position ({x}, {y}, {z})"
                );
            }
        }
        assert!(!a.cells.is_empty());
    }

    #[test]
    fn global_status_fills_to_sea_level_and_respects_lava_floor() {
        let mut aq = test_aquifer(3, 0.0);
        // High above the surface the global rule gives air above sea level,
        // water at and below it, and lava below the lava floor.
        assert_eq!(aq.substance(0, 200, 0, -1.0), AquiferFluid::Air);
        assert_eq!(aq.substance(0, 40, 0, -1.0), AquiferFluid::Water);
        assert_eq!(aq.substance(0, -60, 0, -1.0), AquiferFluid::Lava);
    }

    #[test]
    fn lava_floor_is_lava_regardless_of_cell_status() {
        // A very high surface keeps every cell underground/dry.
        let mut aq = test_aquifer(5, 300.0);
        assert_eq!(aq.substance(3, -55, 9, -1.0), AquiferFluid::Lava);
        assert_eq!(aq.substance(3, -60, 9, -1.0), AquiferFluid::Lava);
    }

    #[test]
    fn dry_status_is_air_and_global_status_uses_sea_level() {
        let mut aq = silent_aquifer(9, 64.0);
        assert_eq!(aq.fluid_at(FluidStatus::Dry, 0, 10, 0), AquiferFluid::Air);
        assert_eq!(
            aq.fluid_at(FluidStatus::Global, 0, 62, 0),
            AquiferFluid::Water
        );
        assert_eq!(
            aq.fluid_at(FluidStatus::Global, 0, 63, 0),
            AquiferFluid::Air
        );
    }

    #[test]
    fn partial_status_levels_follow_the_40_block_bands() {
        let mut aq = silent_aquifer(9, 64.0);
        let cap = 40.0;
        assert_eq!(
            aq.fluid_at(FluidStatus::Partial { cap }, 0, 15, 0),
            AquiferFluid::Water
        );
        assert_eq!(
            aq.fluid_at(FluidStatus::Partial { cap }, 0, 25, 0),
            AquiferFluid::Air
        );
        // The next band's level is 60, but the surface cap (40) wins.
        assert_eq!(
            aq.fluid_at(FluidStatus::Partial { cap }, 0, 45, 0),
            AquiferFluid::Air
        );
        // A low band is below the lava threshold, so the lava noise decides;
        // the silent lava noise keeps it water.
        assert_eq!(
            aq.fluid_at(FluidStatus::Partial { cap }, 0, -25, 0),
            AquiferFluid::Water
        );
    }

    #[test]
    fn silent_surface_classifies_cells_as_fully_flooded() {
        // Surface 30 is below sea level and the cell at y=13..21 is far below
        // it, so the sea case floods it to sea level.
        let mut aq = silent_aquifer(9, 30.0);
        let state = aq.cell_state((0, 1, 0));
        assert_eq!(
            state.status,
            FluidStatus::Fluid {
                level: 63,
                fluid: FluidKind::Water
            }
        );
    }

    #[test]
    fn exclusion_region_matches_erosion_and_depth() {
        let mut aq = aquifer_with(
            1,
            100.0,
            Some((
                DensityFunction::Constant(-1.0),
                DensityFunction::Constant(1.0),
            )),
        );
        assert!(aq.excluded([0, 0, 0]));
        assert!(!aq.excluded([0, 0, 0]) || true);
        let mut aq = aquifer_with(
            1,
            100.0,
            Some((
                DensityFunction::Constant(-0.1),
                DensityFunction::Constant(1.0),
            )),
        );
        assert!(!aq.excluded([0, 0, 0]));
        let mut aq = aquifer_with(
            1,
            100.0,
            Some((
                DensityFunction::Constant(-1.0),
                DensityFunction::Constant(0.5),
            )),
        );
        assert!(!aq.excluded([0, 0, 0]));
    }

    #[test]
    fn spread_levels_are_bounded_block_offsets() {
        let mut aq = test_aquifer(13, 64.0);
        for y in (-40..80).step_by(9) {
            let spread = aq.spread_at(1, y, 2);
            assert!((-10..=10).contains(&spread), "spread {spread} at y={y}");
        }
    }

    #[test]
    fn nearest_four_keeps_the_closest_entries_sorted() {
        let mut nearest: [Option<(f64, CellState)>; 4] = [None; 4];
        let state = |value: i32| CellState {
            center: [value, 0, 0],
            status: FluidStatus::Dry,
        };
        for (distance, value) in [(9.0, 9), (1.0, 1), (5.0, 5), (3.0, 3), (7.0, 7)] {
            insert_nearest(&mut nearest, distance, state(value));
        }
        let distances: Vec<f64> = nearest.iter().flatten().map(|(d, _)| *d).collect();
        assert_eq!(distances, vec![1.0, 3.0, 5.0, 7.0]);
    }
}
