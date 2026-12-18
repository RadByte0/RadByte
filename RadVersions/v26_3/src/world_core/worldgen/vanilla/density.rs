//! Vanilla `CubicSpline`, `DensityFunction`, and `NoiseChunk` (`4x8` cell interpolation).

#![allow(clippy::type_complexity)]
#![allow(clippy::missing_const_for_thread_local)]
#![allow(clippy::collapsible_if)]

use std::cell::RefCell;
use std::sync::{Arc, RwLock};

use rustc_hash::FxHashMap;

use super::noise::{BlendedNoise, NormalNoise, SimplexNoise};
use super::random::LegacyRandom;

/// Upper bound for one node's per-thread flat/2D density cache. Entries are
/// cleared at the start of every chunk, so the bound only matters for
/// `compute` calls outside chunk generation (tests, structure heights);
/// past it the node's cache is cleared wholesale.
const MAX_DENSITY_CACHE_ENTRIES: usize = 1 << 16;

/// Per-thread cache storage for the memoizing density nodes.
///
/// The `Arc<RwLock<..>>` fields on [`DensityFunction`]'s cache variants are
/// kept as the node's stable identity (and for source compatibility), but
/// values live here: rayon workers no longer contend on one lock per node.
/// Node identity is the address of the cache allocation, and the context is
/// cleared at the start of every chunk so entries cannot outlive the chunk
/// (or the density tree) they were computed for.
#[derive(Default)]
struct DensityCacheContext {
    flat: FxHashMap<usize, FxHashMap<(i32, i32, i32, i32, i32), f64>>,
    column: FxHashMap<usize, FxHashMap<(i32, i32, i32, i32), f64>>,
    once: FxHashMap<usize, (i32, i32, i32, f64)>,
}

thread_local! {
    static DENSITY_CACHE: RefCell<DensityCacheContext> =
        RefCell::new(DensityCacheContext::default());
}

/// Clears this thread's density cache. Called at the start of every chunk
/// generation so cached values never outlive the chunk they belong to.
pub(crate) fn reset_thread_cache() {
    DENSITY_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.flat.clear();
        cache.column.clear();
        cache.once.clear();
    });
}

/// Stable identity of a memoizing node: the address of its cache
/// allocation, which is unique while the node is alive.
fn cache_node_id<T>(cache: &Arc<RwLock<T>>) -> usize {
    Arc::as_ptr(cache) as usize
}

/// Piecewise cubic Hermite spline used for Overworld `offset`, `factor`, and `jaggedness`.
#[derive(Debug, Clone)]
pub struct CubicSpline {
    points: Vec<(f64, f64, f64)>,
}

impl CubicSpline {
    /// Creates a spline from `(location, value, derivative)` control points.
    #[must_use]
    pub fn new(mut points: Vec<(f64, f64, f64)>) -> Self {
        points.sort_by(|a, b| a.0.total_cmp(&b.0));
        Self { points }
    }

    /// Evaluates the spline at `x`.
    #[must_use]
    pub fn eval(&self, x: f64) -> f64 {
        if self.points.is_empty() {
            return 0.0;
        }
        if x <= self.points[0].0 {
            let (x0, v0, d0) = self.points[0];
            return v0 + d0 * (x - x0);
        }
        let last = self.points[self.points.len() - 1];
        if x >= last.0 {
            return last.1 + last.2 * (x - last.0);
        }
        for w in self.points.windows(2) {
            let (x0, v0, d0) = w[0];
            let (x1, v1, d1) = w[1];
            if x >= x0 && x <= x1 {
                let dx = (x1 - x0).max(1e-9);
                let t = (x - x0) / dx;
                let a = d0 * dx - (v1 - v0);
                let b = -d1 * dx + (v1 - v0);
                return (1.0 - t) * v0 + t * v1 + t * (1.0 - t) * (a * (1.0 - t) + b * t);
            }
        }
        last.1
    }

    /// Overworld `offset` spline driven by continentalness.
    #[must_use]
    pub fn overworld_offset() -> Self {
        Self::new(vec![
            (-1.1, -1.0, 0.0),
            (-0.45, -0.65, 0.2),
            (-0.18, -0.05, 0.8),
            (0.05, 0.06, 0.3),
            (0.45, 0.25, 0.4),
            (0.9, 0.55, 0.2),
        ])
    }

    /// Overworld `factor` spline driven by erosion.
    #[must_use]
    pub fn overworld_factor() -> Self {
        Self::new(vec![
            (-0.8, 5.5, 0.0),
            (-0.3, 3.8, -2.0),
            (0.2, 2.2, -1.5),
            (0.7, 1.1, 0.0),
        ])
    }

    /// Overworld `jaggedness` spline driven by weirdness.
    #[must_use]
    pub fn overworld_jaggedness() -> Self {
        Self::new(vec![
            (-1.0, 0.0, 0.0),
            (0.2, 0.0, 0.0),
            (0.55, 0.35, 0.8),
            (1.0, 0.75, 0.0),
        ])
    }
}

/// Nested vanilla spline: control points whose values are either constants or
/// further splines over other density functions.
#[derive(Debug, Clone)]
pub struct SplineTree {
    /// Density function providing the spline coordinate.
    pub coordinate: Box<DensityFunction>,
    /// `(location, value, derivative)` control points sorted by location.
    pub points: Vec<(f64, SplineValue, f64)>,
}

/// Value of a [`SplineTree`] control point.
#[derive(Debug, Clone)]
pub enum SplineValue {
    /// Constant value.
    Constant(f64),
    /// Nested spline evaluated at the same position.
    Spline(Box<SplineTree>),
    /// Arbitrary density function evaluated at the same position.
    Function(Box<DensityFunction>),
}

impl SplineValue {
    fn eval(&self, x: i32, y: i32, z: i32) -> f64 {
        match self {
            Self::Constant(v) => *v,
            Self::Spline(tree) => tree.eval(x, y, z),
            Self::Function(df) => df.compute(x, y, z),
        }
    }
}

impl SplineTree {
    /// Evaluates the spline at `(x, y, z)` using cubic Hermite interpolation.
    #[must_use]
    pub fn eval(&self, x: i32, y: i32, z: i32) -> f64 {
        let value = self.coordinate.compute(x, y, z);
        if self.points.is_empty() {
            return 0.0;
        }
        let first = &self.points[0];
        if value <= first.0 {
            return first.1.eval(x, y, z) + first.2 * (value - first.0);
        }
        let last = &self.points[self.points.len() - 1];
        if value >= last.0 {
            return last.1.eval(x, y, z) + last.2 * (value - last.0);
        }
        for window in self.points.windows(2) {
            let (x0, v0, d0) = &window[0];
            let (x1, v1, d1) = &window[1];
            if value >= *x0 && value <= *x1 {
                let value0 = v0.eval(x, y, z);
                let value1 = v1.eval(x, y, z);
                let dx = (x1 - x0).max(1e-9);
                let t = (value - x0) / dx;
                let a = d0 * dx - (value1 - value0);
                let b = -d1 * dx + (value1 - value0);
                return (1.0 - t) * value0 + t * value1 + t * (1.0 - t) * (a * (1.0 - t) + b * t);
            }
        }
        0.0
    }
}

/// Vanilla `DensityFunction` AST node with chunk-level caching wrappers.
#[derive(Debug, Clone)]
pub enum DensityFunction {
    /// Constant value.
    Constant(f64),
    /// Direct `NormalNoise` sample.
    Noise(NormalNoise, f64, f64),
    /// Shifted `NormalNoise` sample.
    ShiftedNoise {
        noise: NormalNoise,
        xz_scale: f64,
        y_scale: f64,
        shift_x: Box<DensityFunction>,
        shift_y: Box<DensityFunction>,
        shift_z: Box<DensityFunction>,
    },
    /// Cubic spline over an input density function.
    Spline(Box<DensityFunction>, CubicSpline),
    /// Conditional range choice.
    RangeChoice {
        input: Box<DensityFunction>,
        min_inclusive: f64,
        max_exclusive: f64,
        when_in_range: Box<DensityFunction>,
        when_out_of_range: Box<DensityFunction>,
    },
    /// Addition.
    Add(Box<DensityFunction>, Box<DensityFunction>),
    /// Subtraction (`left - right`).
    Sub(Box<DensityFunction>, Box<DensityFunction>),
    /// Multiplication.
    Mul(Box<DensityFunction>, Box<DensityFunction>),
    /// Division of the left input by the right input.
    Div(Box<DensityFunction>, Box<DensityFunction>),
    /// Sign flip of the input.
    Negate(Box<DensityFunction>),
    /// Minimum.
    Min(Box<DensityFunction>, Box<DensityFunction>),
    /// Maximum.
    Max(Box<DensityFunction>, Box<DensityFunction>),
    /// Absolute value.
    Abs(Box<DensityFunction>),
    /// Square (`v * v`).
    Square(Box<DensityFunction>),
    /// Cube (`v * v * v`).
    Cube(Box<DensityFunction>),
    /// `if v < 0.0 { v * 0.5 } else { v }`.
    HalfNegative(Box<DensityFunction>),
    /// `if v < 0.0 { v * 0.25 } else { v }`.
    QuarterNegative(Box<DensityFunction>),
    /// Vanilla squeeze (`clamp(v, -1, 1)` -> `x/2 - x^3/24`).
    Squeeze(Box<DensityFunction>),
    /// Clamp to `[min, max]`.
    Clamp(Box<DensityFunction>, f64, f64),
    /// Linear Y gradient clamped to `[from_value, to_value]`.
    YClampedGradient {
        from_y: i32,
        to_y: i32,
        from_value: f64,
        to_value: f64,
    },
    /// 4x8 cell interpolation with flat (1D) cache - caches interpolated values at cell boundaries.
    /// Cache key: (chunk_x, chunk_z, cell_x, cell_z, cell_y)
    FlatCache {
        inner: Box<DensityFunction>,
        cache: Arc<RwLock<FxHashMap<(i32, i32, i32, i32, i32), f64>>>,
    },
    /// 2D column cache (xz-plane) - caches density values for vertical columns.
    /// Cache key: (chunk_x, chunk_z, x_in_chunk, z_in_chunk)
    Cache2D {
        inner: Box<DensityFunction>,
        cache: Arc<RwLock<FxHashMap<(i32, i32, i32, i32), f64>>>,
    },
    /// Single-evaluation cache wrapper - caches the first evaluation result.
    CacheOnce {
        inner: Box<DensityFunction>,
        cache: Arc<RwLock<Option<(i32, i32, i32, f64)>>>,
    },
    /// Cell-interpolated wrapper - evaluates at 4x8x4 cell boundaries and trilinearly interpolates.
    Interpolated(Box<DensityFunction>),
    /// Nested vanilla spline tree.
    SplineTree(Box<SplineTree>),
    /// Vanilla `shift_a`: `noise.sample(x*0.25, 0, z*0.25) * 4`.
    ShiftA(NormalNoise),
    /// Vanilla `shift_b`: `noise.sample(z*0.25, x*0.25, 0) * 4`.
    ShiftB(NormalNoise),
    /// Vanilla `OldBlendedNoise` terrain sampler.
    Blended(BlendedNoise),
    /// Vanilla `find_top_surface`: highest Y where the input is positive.
    FindTopSurface {
        input: Box<DensityFunction>,
        lower_bound: Box<DensityFunction>,
        upper_bound: Box<DensityFunction>,
        cell_height: i32,
    },
    /// Vanilla `slice` with `axis = "y"`: evaluates the input at a fixed Y
    /// coordinate regardless of the query Y.
    SliceY {
        coordinate: i32,
        input: Box<DensityFunction>,
    },
    /// Vanilla `distance_to_point` (euclidean metric only).
    DistanceToPoint { point: [f64; 3] },
    /// Shared reference to a memoized named density function (plan 5.1).
    ///
    /// The resolver stores each named function once behind an `Arc` and
    /// every reference to it becomes this node, so diamond-shaped named
    /// references share one subtree instead of clone-expanding it.
    /// Cloning this variant only bumps the `Arc` refcount.
    Shared(Arc<DensityFunction>),
    /// Vanilla `end_outer_islands`: the fixed-seed island height sampler.
    ///
    /// Carries the sampler (shared behind an `Arc`) so evaluation costs only
    /// the 25x25 island-cell scan; the sampler itself is seed-fixed (see
    /// [`EndIslandNoise`]) because vanilla's outer islands are identical in
    /// every world.
    EndOuterIslands(Arc<EndIslandNoise>),
}

impl DensityFunction {
    /// Evaluates this density function at block coordinates `(x, y, z)`.
    #[must_use]
    pub fn compute(&self, x: i32, y: i32, z: i32) -> f64 {
        match self {
            Self::Constant(v) => *v,
            Self::Noise(n, xz, ys) => {
                n.sample(f64::from(x) * xz, f64::from(y) * ys, f64::from(z) * xz)
            }
            Self::ShiftedNoise {
                noise,
                xz_scale,
                y_scale,
                shift_x,
                shift_y,
                shift_z,
            } => {
                let sx = f64::from(x) * xz_scale + shift_x.compute(x, y, z);
                let sy = f64::from(y) * y_scale + shift_y.compute(x, y, z);
                let sz = f64::from(z) * xz_scale + shift_z.compute(x, y, z);
                noise.sample(sx, sy, sz)
            }
            Self::Spline(input, spline) => spline.eval(input.compute(x, y, z)),
            Self::RangeChoice {
                input,
                min_inclusive,
                max_exclusive,
                when_in_range,
                when_out_of_range,
            } => {
                let v = input.compute(x, y, z);
                if v >= *min_inclusive && v < *max_exclusive {
                    when_in_range.compute(x, y, z)
                } else {
                    when_out_of_range.compute(x, y, z)
                }
            }
            Self::Add(a, b) => a.compute(x, y, z) + b.compute(x, y, z),
            Self::Sub(a, b) => a.compute(x, y, z) - b.compute(x, y, z),
            Self::Mul(a, b) => a.compute(x, y, z) * b.compute(x, y, z),
            Self::Div(a, b) => a.compute(x, y, z) / b.compute(x, y, z),
            Self::Negate(inner) => -inner.compute(x, y, z),
            Self::Min(a, b) => a.compute(x, y, z).min(b.compute(x, y, z)),
            Self::Max(a, b) => a.compute(x, y, z).max(b.compute(x, y, z)),
            Self::Abs(a) => a.compute(x, y, z).abs(),
            Self::Square(a) => {
                let v = a.compute(x, y, z);
                v * v
            }
            Self::Cube(a) => {
                let v = a.compute(x, y, z);
                v * v * v
            }
            Self::HalfNegative(a) => {
                let v = a.compute(x, y, z);
                if v < 0.0 { v * 0.5 } else { v }
            }
            Self::QuarterNegative(a) => {
                let v = a.compute(x, y, z);
                if v < 0.0 { v * 0.25 } else { v }
            }
            Self::Squeeze(a) => {
                let c = a.compute(x, y, z).clamp(-1.0, 1.0);
                c * 0.5 - (c * c * c) / 24.0
            }
            Self::Clamp(a, min_v, max_v) => a.compute(x, y, z).clamp(*min_v, *max_v),
            Self::YClampedGradient {
                from_y,
                to_y,
                from_value,
                to_value,
            } => {
                if y <= *from_y {
                    *from_value
                } else if y >= *to_y {
                    *to_value
                } else {
                    let t = f64::from(y - *from_y) / f64::from(*to_y - *from_y);
                    from_value + t * (to_value - from_value)
                }
            }
            Self::FlatCache { inner, cache } => {
                // Floor cell indices at 4x8x4 resolution. The key cells and
                // the snapped origin below must use the same `div_euclid`
                // floor semantics: truncating division clamped with
                // `.max(-1)` / `.max(-8)` collapses every negative X/Z cell
                // (and Y cells below -8) onto one key while their snapped
                // origins still differ, so a caller in one floor cell could
                // be served a value computed for another.
                let cell_x = x.div_euclid(4);
                let cell_y = y.div_euclid(8);
                let cell_z = z.div_euclid(4);

                let key = (x >> 4, z >> 4, cell_x, cell_y, cell_z); // chunk-relative
                let node = cache_node_id(cache);
                if let Some(value) = DENSITY_CACHE.with(|ctx| {
                    ctx.borrow()
                        .flat
                        .get(&node)
                        .and_then(|entries| entries.get(&key).copied())
                }) {
                    return value;
                }
                // Compute off-cache (8.13) at the cell origin so every caller
                // in the same cell computes the identical value and the
                // first-wins insert below can safely discard the rest.
                let snapped_x = cell_x * 4;
                let snapped_y = cell_y * 8;
                let snapped_z = cell_z * 4;
                let value = inner.compute(snapped_x, snapped_y, snapped_z);
                DENSITY_CACHE.with(|ctx| {
                    let mut ctx = ctx.borrow_mut();
                    let entries = ctx.flat.entry(node).or_default();
                    if let Some(&stored) = entries.get(&key) {
                        return stored;
                    }
                    if entries.len() >= MAX_DENSITY_CACHE_ENTRIES {
                        entries.clear();
                    }
                    entries.insert(key, value);
                    value
                })
            }
            Self::Cache2D { inner, cache } => {
                // Cache column at (x, z) for the vertical stack. The key
                // ignores Y, so this is only value-correct for Y-independent
                // inputs (vanilla `cache_2d`); datapack resolution applies it
                // generically, so the first caller's Y still wins per column
                // exactly as it did under the shared lock.
                let key = (x >> 4, z >> 4, x & 0xF, z & 0xF);
                let node = cache_node_id(cache);
                if let Some(value) = DENSITY_CACHE.with(|ctx| {
                    ctx.borrow()
                        .column
                        .get(&node)
                        .and_then(|entries| entries.get(&key).copied())
                }) {
                    return value;
                }
                let value = inner.compute(x, y, z);
                DENSITY_CACHE.with(|ctx| {
                    let mut ctx = ctx.borrow_mut();
                    let entries = ctx.column.entry(node).or_default();
                    if let Some(&stored) = entries.get(&key) {
                        return stored;
                    }
                    if entries.len() >= MAX_DENSITY_CACHE_ENTRIES {
                        entries.clear();
                    }
                    entries.insert(key, value);
                    value
                })
            }
            Self::CacheOnce { inner, cache } => {
                // The key is the exact coordinate triple, so the computed
                // value is a pure function of the key. A different key
                // overwrites the single slot exactly as before; per-thread
                // slots remove the cross-thread contention without changing
                // any returned value.
                let key = (x, y, z);
                let node = cache_node_id(cache);
                if let Some(value) = DENSITY_CACHE.with(|ctx| {
                    ctx.borrow()
                        .once
                        .get(&node)
                        .and_then(|&(cx, cy, cz, value)| ((cx, cy, cz) == key).then_some(value))
                }) {
                    return value;
                }
                let value = inner.compute(x, y, z);
                DENSITY_CACHE.with(|ctx| {
                    let mut ctx = ctx.borrow_mut();
                    if let Some(&(cx, cy, cz, stored)) = ctx.once.get(&node) {
                        if (cx, cy, cz) == key {
                            return stored;
                        }
                    }
                    ctx.once.insert(node, (x, y, z, value));
                    value
                })
            }
            Self::Interpolated(inner) => inner.compute(x, y, z),
            Self::SplineTree(tree) => tree.eval(x, y, z),
            Self::ShiftA(noise) => {
                noise.sample(f64::from(x) * 0.25, 0.0, f64::from(z) * 0.25) * 4.0
            }
            Self::ShiftB(noise) => {
                noise.sample(f64::from(z) * 0.25, f64::from(x) * 0.25, 0.0) * 4.0
            }
            Self::Blended(noise) => noise.sample_vanilla(f64::from(x), f64::from(y), f64::from(z)),
            Self::FindTopSurface {
                input,
                lower_bound,
                upper_bound,
                cell_height,
            } => {
                let step = (*cell_height).max(1);
                let lower = lower_bound.compute(x, y, z).floor() as i32;
                let mut top_y = upper_bound.compute(x, y, z).floor() as i32;
                while top_y >= lower {
                    if input.compute(x, top_y, z) > 0.0 {
                        return f64::from(top_y);
                    }
                    top_y -= step;
                }
                f64::from(lower)
            }
            Self::SliceY { coordinate, input } => input.compute(x, *coordinate, z),
            Self::DistanceToPoint { point } => {
                let dx = f64::from(x) - point[0];
                let dy = f64::from(y) - point[1];
                let dz = f64::from(z) - point[2];
                (dx * dx + dy * dy + dz * dz).sqrt()
            }
            Self::EndOuterIslands(islands) => islands.density_value(x, z),
            Self::Shared(inner) => inner.compute(x, y, z),
        }
    }
}

/// Vanilla `end_outer_islands` island sampler.
///
/// Vanilla's `EndIslandDensityFunction` is a hardcoded Java island sampler
/// with no datapack parameters: a 2D simplex noise seeded from a legacy
/// random stream. The outer islands are identical in every world, so the
/// legacy seed is fixed ([`Self::SEED`]) and never derived from the world
/// seed. The value returned by the density node is the classic island height
/// (block units, clamped to `-100..=80`) shifted down by 8.
///
/// # Provenance
///
/// The algorithm follows public descriptions of the vanilla End generator
/// (Minecraft Wiki / community documentation), not decompiled code.
/// [`Self::CONSUMED_DRAWS`] and the 8-block downward shift in
/// [`Self::density_value`] are carried from the earlier implementation of
/// this module; their original derivation is not recorded in the repository.
/// They are consistent with those public descriptions but have not been
/// re-derived or verified against a vanilla server here. No vanilla End
/// `.mca` fixture is checked in, so the End chunk hashes pinned in `end.rs`
/// are self-golden (computed from this implementation) and End island parity
/// stays a known-missing item (`worldgen::KNOWN_MISSING`, WG-01) until an
/// oracle fixture lands.
#[derive(Debug, Clone)]
pub struct EndIslandNoise {
    noise: SimplexNoise,
}

impl EndIslandNoise {
    /// Legacy seed of the island random (vanilla passes `0`).
    pub const SEED: i64 = 0;
    /// Legacy draws consumed before the simplex permutation is built
    /// (`RandomSource.consumeCount(17292)` in public descriptions).
    ///
    /// Provenance: carried from the earlier implementation (source not
    /// recorded); consistent with public descriptions but unverified against
    /// a vanilla fixture (see the type-level provenance note).
    pub const CONSUMED_DRAWS: i32 = 17_292;
    /// Height value the main-island region clamps to: `100` clamped to `80`.
    pub const CENTER_HEIGHT: f32 = 80.0;

    /// Builds the sampler with vanilla's fixed legacy seed.
    #[must_use]
    pub fn vanilla() -> Self {
        Self::with_seed(Self::SEED)
    }

    /// Builds the sampler from an explicit legacy seed (tests).
    #[must_use]
    pub fn with_seed(seed: i64) -> Self {
        let mut rng = LegacyRandom::from_seed(seed);
        for _ in 0..Self::CONSUMED_DRAWS {
            let _ = rng.next_int();
        }
        Self {
            noise: SimplexNoise::new(&mut rng),
        }
    }

    /// Classic island height at block `(x, z)` in `-100..=80`.
    ///
    /// The base falloff (`100 - distance * 8`, clamped) shapes the central
    /// mass; a 25x25 scan for simplex-noise minima below `-0.9` adds tapered
    /// island bumps, each scaled by a pseudo-random factor derived from its
    /// cell coordinate.
    #[must_use]
    pub fn height_value(&self, x: i32, z: i32) -> f32 {
        let cell_x = x / 2;
        let cell_z = z / 2;
        let offset_x = x % 2;
        let offset_z = z % 2;
        // Java multiplies the int coordinates (wrapping) before widening to
        // float; mirror that so debug builds cannot panic on overflow.
        let distance_sq = x.wrapping_mul(x).wrapping_add(z.wrapping_mul(z)) as f32;
        let mut height = 100.0 - distance_sq.sqrt() * 8.0;
        height = height.clamp(-100.0, Self::CENTER_HEIGHT);
        for dx in -12..=12 {
            for dz in -12..=12 {
                let island_x = i64::from(cell_x + dx);
                let island_z = i64::from(cell_z + dz);
                if island_x * island_x + island_z * island_z <= 4096 {
                    continue;
                }
                if self.noise.get_value_2d(island_x as f64, island_z as f64) >= -0.9 {
                    continue;
                }
                let scale = ((island_x.unsigned_abs() as f32) * 3439.0
                    + (island_z.unsigned_abs() as f32) * 147.0)
                    % 13.0
                    + 9.0;
                let local_x = (offset_x - dx * 2) as f32;
                let local_z = (offset_z - dz * 2) as f32;
                let bump = 100.0 - (local_x * local_x + local_z * local_z).sqrt() * scale;
                height = height.max(bump);
            }
        }
        height
    }

    /// Density value of the `end_outer_islands` node at block `(x, z)`:
    /// the island height shifted down by 8 blocks.
    ///
    /// The shift is documentation-derived and unverified against a vanilla
    /// fixture (see the type-level provenance note).
    #[must_use]
    pub fn density_value(&self, x: i32, z: i32) -> f64 {
        f64::from(self.height_value(x, z)) - 8.0
    }
}

/// Chunk-level `4x8` cell trilinear density interpolator (`Y = -64..320`).
pub struct NoiseChunk {
    cell_width: i32,
    cell_height: i32,
    min_y: i32,
    cells_xz: usize,
    cells_y: usize,
    grid: Vec<f64>,
}

impl NoiseChunk {
    /// Builds a `NoiseChunk` for chunk `(cx, cz)` using `final_density`
    /// (Overworld grid: 4x8 cells over `Y = -64..320`).
    #[must_use]
    pub fn for_chunk(cx: i32, cz: i32, final_density: &DensityFunction) -> Self {
        Self::for_chunk_sized(cx, cz, final_density, -64, 384, 4, 8)
    }

    /// Builds a `NoiseChunk` with explicit grid geometry (other dimensions:
    /// Nether `0..128` at 4x8, End `0..128` at 8x4).
    #[must_use]
    pub fn for_chunk_sized(
        cx: i32,
        cz: i32,
        final_density: &DensityFunction,
        min_y: i32,
        height: i32,
        cell_width: i32,
        cell_height: i32,
    ) -> Self {
        let cells_xz = 16 / (cell_width as usize) + 1;
        let cells_y = (height / cell_height) as usize + 1;
        let mut grid = vec![0.0; cells_xz * cells_xz * cells_y];
        let base_x = cx * 16;
        let base_z = cz * 16;

        for gx in 0..cells_xz {
            for gz in 0..cells_xz {
                for gy in 0..cells_y {
                    let wx = base_x + (gx as i32) * cell_width;
                    let wy = min_y + (gy as i32) * cell_height;
                    let wz = base_z + (gz as i32) * cell_width;
                    let idx = (gx * cells_xz + gz) * cells_y + gy;
                    grid[idx] = final_density.compute(wx, wy, wz);
                }
            }
        }

        Self {
            cell_width,
            cell_height,
            min_y,
            cells_xz,
            cells_y,
            grid,
        }
    }

    /// Trilinearly interpolates density at local chunk `(lx, wy, lz)`.
    #[must_use]
    pub fn sample_local(&self, lx: usize, wy: i32, lz: usize) -> f64 {
        let gx = (lx / (self.cell_width as usize)).min(self.cells_xz - 2);
        let gz = (lz / (self.cell_width as usize)).min(self.cells_xz - 2);
        let gy = (((wy - self.min_y).max(0) as usize) / (self.cell_height as usize))
            .min(self.cells_y - 2);

        let fx = ((lx % (self.cell_width as usize)) as f64) / f64::from(self.cell_width);
        let fz = ((lz % (self.cell_width as usize)) as f64) / f64::from(self.cell_width);
        let fy =
            (((wy - self.min_y).max(0) % self.cell_height) as f64) / f64::from(self.cell_height);

        let at =
            |x: usize, y: usize, z: usize| self.grid[(x * self.cells_xz + z) * self.cells_y + y];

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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    /// `DistanceToPoint` at the origin reveals the exact coordinates the
    /// inner function was evaluated at.
    fn distance_function() -> DensityFunction {
        DensityFunction::DistanceToPoint {
            point: [0.0, 0.0, 0.0],
        }
    }

    fn flat_cache() -> DensityFunction {
        DensityFunction::FlatCache {
            inner: Box::new(distance_function()),
            cache: Arc::new(RwLock::new(FxHashMap::default())),
        }
    }

    #[test]
    fn flat_cache_snaps_to_cell_origin() {
        let cache = flat_cache();
        // Cell (4..8, 8..16, 4..8): every point in the cell resolves to the
        // origin corner (4, 8, 4), distance sqrt(16 + 64 + 16).
        let expected = 96.0_f64.sqrt();
        assert_eq!(cache.compute(5, 9, 6), expected);
        assert_eq!(cache.compute(7, 15, 7), expected);
        assert_eq!(cache.compute(4, 8, 4), expected);
        // A neighbouring cell is unaffected.
        assert_eq!(cache.compute(8, 16, 12), (64.0 + 256.0 + 144.0_f64).sqrt());
    }

    #[test]
    fn flat_cache_snap_preserves_grid_aligned_negative_points() {
        let cache = flat_cache();
        // Grid-aligned negative points snap to themselves (floor origin),
        // not to -4 (the old clamped key cell).
        assert_eq!(
            cache.compute(-16, -64, -16),
            (256.0 + 4096.0 + 256.0_f64).sqrt()
        );
        // Points in the floor cell [-8, -5) x [8, 16) share the snapped
        // origin (-8, 8, -8).
        let negative = flat_cache();
        let expected = 192.0_f64.sqrt();
        assert_eq!(negative.compute(-6, 9, -6), expected);
        assert_eq!(negative.compute(-5, 15, -7), expected);
    }

    #[test]
    fn flat_cache_negative_cells_are_keyed_by_floor_cell() {
        let cache = flat_cache();
        let inner = distance_function();
        // (query, snapped floor origin) pairs, populated in an order that
        // exposes the old collapsed key: under `(x / 4).max(-1)` every
        // negative X/Z cell below shared key cell -1 (chunk -1, Y cell -8),
        // so the first value computed at (-16, -64, -16) would have been
        // served for all of them despite their different snapped origins.
        // Same floor cell => same value; distinct floor cells => the value
        // at their own origin, exactly as `inner.compute(snapped)` gives.
        let cases: [((i32, i32, i32), (i32, i32, i32)); 12] = [
            ((-16, -64, -16), (-16, -64, -16)),
            ((-9, -64, -16), (-12, -64, -16)),
            ((-5, -64, -16), (-8, -64, -16)),
            ((-8, -57, -16), (-8, -64, -16)), // same cell as (-5, -64, -16)
            ((-4, -64, -16), (-4, -64, -16)),
            ((-1, -63, -13), (-4, -64, -16)), // same cell as (-4, -64, -16)
            ((-1, -1, -1), (-4, -8, -4)),
            ((-4, -8, -4), (-4, -8, -4)), // same cell as (-1, -1, -1)
            ((-4, -9, -4), (-4, -16, -4)),
            ((-1, -16, -1), (-4, -16, -4)), // same cell as (-4, -9, -4)
            ((-4, -17, -4), (-4, -24, -4)),
            ((-16, -64, -16), (-16, -64, -16)),
        ];
        for ((x, y, z), (sx, sy, sz)) in cases {
            assert_eq!(
                cache.compute(x, y, z),
                inner.compute(sx, sy, sz),
                "point ({x}, {y}, {z}) must resolve to snapped origin ({sx}, {sy}, {sz})"
            );
        }
    }

    #[test]
    fn flat_cache_concurrent_compute_is_deterministic_per_negative_cell() {
        let cache = Arc::new(flat_cache());
        // Three distinct negative floor cells in the same chunk (-1, -1),
        // so only the cell part of the key separates them: A snaps to
        // (-4, -8, -4), B to (-8, -16, -8), C to (-16, -64, -16).
        let expected_a = 96.0_f64.sqrt();
        let expected_b = 384.0_f64.sqrt();
        let expected_c = 4608.0_f64.sqrt();
        let points: [((i32, i32, i32), f64); 9] = [
            ((-1, -1, -1), expected_a),
            ((-4, -8, -4), expected_a),
            ((-2, -5, -3), expected_a),
            ((-5, -9, -5), expected_b),
            ((-8, -16, -8), expected_b),
            ((-6, -12, -7), expected_b),
            ((-16, -64, -16), expected_c),
            ((-13, -57, -13), expected_c),
            ((-16, -60, -14), expected_c),
        ];
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|thread| {
                    let cache = Arc::clone(&cache);
                    scope.spawn(move || {
                        let mut mismatches = 0;
                        for iteration in 0..200 {
                            let ((x, y, z), expected) = points[(thread + iteration) % points.len()];
                            if cache.compute(x, y, z) != expected {
                                mismatches += 1;
                            }
                        }
                        mismatches
                    })
                })
                .collect();
            for handle in handles {
                assert_eq!(handle.join().expect("worker panicked"), 0);
            }
        });
    }

    #[test]
    fn flat_cache_concurrent_compute_is_deterministic_per_cell() {
        let cache = Arc::new(flat_cache());
        let expected = 96.0_f64.sqrt();
        let points = [
            (4, 8, 4),
            (5, 9, 6),
            (6, 12, 5),
            (7, 15, 7),
            (4, 15, 7),
            (7, 8, 4),
            (5, 10, 5),
            (6, 14, 6),
        ];
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|thread| {
                    let cache = Arc::clone(&cache);
                    scope.spawn(move || {
                        let mut mismatches = 0;
                        for iteration in 0..200 {
                            let (x, y, z) = points[(thread + iteration) % points.len()];
                            if cache.compute(x, y, z) != expected {
                                mismatches += 1;
                            }
                        }
                        mismatches
                    })
                })
                .collect();
            for handle in handles {
                assert_eq!(handle.join().expect("worker panicked"), 0);
            }
        });
    }

    #[test]
    fn cache_once_off_lock_preserves_exact_key_values() {
        let cache = DensityFunction::CacheOnce {
            inner: Box::new(distance_function()),
            cache: Arc::new(RwLock::new(None)),
        };
        assert_eq!(cache.compute(3, 4, 0), 5.0);
        assert_eq!(cache.compute(3, 4, 0), 5.0);
        // A different coordinate overwrites the single slot, as before, and
        // still returns the value for its own coordinates.
        assert_eq!(cache.compute(0, 0, 2), 2.0);
        assert_eq!(cache.compute(3, 4, 0), 5.0);
    }

    #[test]
    fn cache2d_keeps_first_caller_value_across_y() {
        // Documented (8.13 audit): the Y-blind key makes the first caller's
        // Y win for the whole column; this preserved semantics is why
        // `Cache2D` compute is not moved off-lock without a Y snap.
        let cache = DensityFunction::Cache2D {
            inner: Box::new(distance_function()),
            cache: Arc::new(RwLock::new(FxHashMap::default())),
        };
        let first = cache.compute(1, 10, 1);
        assert_eq!(first, (1.0 + 100.0 + 1.0_f64).sqrt());
        assert_eq!(cache.compute(1, 20, 1), first);
    }

    #[test]
    fn end_island_sampler_is_fixed_seed_and_anchored() {
        let islands = EndIslandNoise::vanilla();
        // The central mass clamps to the 80-block cap at the origin, and the
        // density node is the height shifted down by 8.
        assert_eq!(islands.height_value(0, 0), EndIslandNoise::CENTER_HEIGHT);
        assert_eq!(
            islands.density_value(0, 0),
            f64::from(EndIslandNoise::CENTER_HEIGHT - 8.0)
        );
        // Same legacy seed => identical samples; a different seed reshuffles
        // the permutation and must change them somewhere.
        let again = EndIslandNoise::vanilla();
        let other = EndIslandNoise::with_seed(1);
        let mut differs = false;
        for x in (-400..=400).step_by(37) {
            for z in (-400..=400).step_by(37) {
                assert_eq!(islands.height_value(x, z), again.height_value(x, z));
                if islands.height_value(x, z) != other.height_value(x, z) {
                    differs = true;
                }
            }
        }
        assert!(differs, "a different island seed must change the noise");
    }

    #[test]
    fn end_island_sampler_has_outer_islands_above_y_40() {
        let islands = EndIslandNoise::vanilla();
        let mut found = None;
        'scan: for x in (2000..2400).step_by(16) {
            for z in (-256..=256).step_by(32) {
                if islands.height_value(x, z) > 48.0 {
                    found = Some((x, z));
                    break 'scan;
                }
            }
        }
        let (x, z) = found.expect("an outer island above y=48 within 2000..4000 blocks");
        // Bump heights are bounded by the 100-block base formula.
        assert!(islands.height_value(x, z) <= 100.0);
        assert!(islands.density_value(x, z) > 40.0);
    }
}
