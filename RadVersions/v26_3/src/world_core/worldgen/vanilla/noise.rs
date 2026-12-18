//! Vanilla `ImprovedNoise`, `PerlinNoise`, `NormalNoise`, and `BlendedNoise`.

use super::random::{LegacyRandom, Xoroshiro128PlusPlus};

const GRAD3: [[f64; 3]; 16] = [
    [1.0, 1.0, 0.0],
    [-1.0, 1.0, 0.0],
    [1.0, -1.0, 0.0],
    [-1.0, -1.0, 0.0],
    [1.0, 0.0, 1.0],
    [-1.0, 0.0, 1.0],
    [1.0, 0.0, -1.0],
    [-1.0, 0.0, -1.0],
    [0.0, 1.0, 1.0],
    [0.0, -1.0, 1.0],
    [0.0, 1.0, -1.0],
    [0.0, -1.0, -1.0],
    [1.0, 1.0, 0.0],
    [0.0, -1.0, 1.0],
    [-1.0, 1.0, 0.0],
    [0.0, -1.0, -1.0],
];

#[inline]
fn smoothstep(t: f64) -> f64 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

#[inline]
fn lerp(t: f64, a: f64, b: f64) -> f64 {
    a + t * (b - a)
}

/// Single-octave Mojang `ImprovedNoise`.
#[derive(Debug, Clone)]
pub struct ImprovedNoise {
    p: [u8; 256],
    /// X origin offset.
    pub xo: f64,
    /// Y origin offset.
    pub yo: f64,
    /// Z origin offset.
    pub zo: f64,
}

impl ImprovedNoise {
    /// Initializes permutation table and origin offsets from `rng`.
    #[must_use]
    pub fn new(rng: &mut Xoroshiro128PlusPlus) -> Self {
        let xo = rng.next_double() * 256.0;
        let yo = rng.next_double() * 256.0;
        let zo = rng.next_double() * 256.0;
        let mut p = [0_u8; 256];
        for (i, slot) in p.iter_mut().enumerate() {
            *slot = i as u8;
        }
        for i in 0..256 {
            let j = i + rng.next_int_bounded((256 - i) as u32) as usize;
            p.swap(i, j);
        }
        Self { p, xo, yo, zo }
    }

    #[inline]
    fn grad_dot(hash: u8, x: f64, y: f64, z: f64) -> f64 {
        let g = GRAD3[(hash & 15) as usize];
        g[0] * x + g[1] * y + g[2] * z
    }

    /// Evaluates 3D Perlin noise at `(x, y, z)`.
    #[must_use]
    pub fn noise(&self, x: f64, y: f64, z: f64) -> f64 {
        let px = x + self.xo;
        let py = y + self.yo;
        let pz = z + self.zo;
        let xi = px.floor() as i32;
        let yi = yi_floor(py);
        let zi = pz.floor() as i32;
        let xf = px - f64::from(xi);
        let yf = py - f64::from(yi);
        let zf = pz - f64::from(zi);

        let u = smoothstep(xf);
        let v = smoothstep(yf);
        let w = smoothstep(zf);

        let x0 = (xi & 255) as usize;
        let y0 = (yi & 255) as usize;
        let z0 = (zi & 255) as usize;
        let x1 = (x0 + 1) & 255;
        let y1 = (y0 + 1) & 255;
        let z1 = (z0 + 1) & 255;

        let a = usize::from(self.p[x0]) + y0;
        let aa = usize::from(self.p[a & 255]) + z0;
        let ab = usize::from(self.p[(a + 1) & 255]) + z0;
        let b = usize::from(self.p[x1]) + y0;
        let ba = usize::from(self.p[b & 255]) + z0;
        let bb = usize::from(self.p[(b + 1) & 255]) + z0;

        let g000 = Self::grad_dot(self.p[aa & 255], xf, yf, zf);
        let g100 = Self::grad_dot(self.p[ba & 255], xf - 1.0, yf, zf);
        let g010 = Self::grad_dot(self.p[ab & 255], xf, yf - 1.0, zf);
        let g110 = Self::grad_dot(self.p[bb & 255], xf - 1.0, yf - 1.0, zf);
        let g001 = Self::grad_dot(self.p[(aa + 1) & 255], xf, yf, zf - 1.0);
        let g101 = Self::grad_dot(self.p[(ba + 1) & 255], xf - 1.0, yf, zf - 1.0);
        let g011 = Self::grad_dot(self.p[(ab + 1) & 255], xf, yf - 1.0, zf - 1.0);
        let g111 = Self::grad_dot(self.p[(bb + 1) & 255], xf - 1.0, yf - 1.0, zf - 1.0);

        let _ = (y1, z1);
        lerp(
            w,
            lerp(v, lerp(u, g000, g100), lerp(u, g010, g110)),
            lerp(v, lerp(u, g001, g101), lerp(u, g011, g111)),
        )
    }
}

#[inline]
fn yi_floor(y: f64) -> i32 {
    y.floor() as i32
}

/// Multi-octave `PerlinNoise` with `first_octave` and `amplitudes`.
#[derive(Debug, Clone)]
pub struct PerlinNoise {
    octaves: Vec<(ImprovedNoise, f64, f64)>,
}

impl PerlinNoise {
    /// Creates a `PerlinNoise` from `rng`, `first_octave`, and `amplitudes`.
    #[must_use]
    pub fn new(rng: &mut Xoroshiro128PlusPlus, first_octave: i32, amplitudes: &[f64]) -> Self {
        let factory = rng.fork_positional_factory();
        let mut octaves = Vec::with_capacity(amplitudes.len());
        let mut freq = 2.0_f64.powi(first_octave);
        let mut amp_scale = 2.0_f64.powi(amplitudes.len() as i32 - 1)
            / (2.0_f64.powi(amplitudes.len() as i32) - 1.0);
        for (index, &amp) in amplitudes.iter().enumerate() {
            if amp != 0.0 {
                let mut oct_rng =
                    factory.fork_with_name(&format!("octave_{}", first_octave + index as i32));
                let noise = ImprovedNoise::new(&mut oct_rng);
                octaves.push((noise, freq, amp * amp_scale));
            }
            freq *= 2.0;
            amp_scale *= 0.5;
        }
        Self { octaves }
    }

    /// Samples multi-octave Perlin noise at `(x, y, z)`.
    #[must_use]
    pub fn sample(&self, x: f64, y: f64, z: f64) -> f64 {
        let mut total = 0.0;
        for &(ref noise, freq, amp) in &self.octaves {
            total += noise.noise(x * freq, y * freq, z * freq) * amp;
        }
        total
    }
}

/// 12-entry simplex gradient table (the classic 3D gradient set; 2D samples
/// use only the X/Z components, exactly like vanilla's `SimplexNoise`).
const SIMPLEX_GRADIENT: [[f64; 3]; 12] = [
    [1.0, 1.0, 0.0],
    [-1.0, 1.0, 0.0],
    [1.0, -1.0, 0.0],
    [-1.0, -1.0, 0.0],
    [1.0, 0.0, 1.0],
    [-1.0, 0.0, 1.0],
    [1.0, 0.0, -1.0],
    [-1.0, 0.0, -1.0],
    [0.0, 1.0, 1.0],
    [0.0, -1.0, 1.0],
    [0.0, 1.0, -1.0],
    [0.0, -1.0, -1.0],
];

/// Vanilla `SimplexNoise`: a 256-entry permutation shuffled from a legacy
/// random stream, sampled with 2D simplex noise.
///
/// The End outer-island height sampler is the only worldgen consumer; its
/// permutation stream is seeded from a fixed legacy seed (see
/// [`super::density::EndIslandNoise`]). Parity with vanilla's permutation is
/// unverified (self-golden pins only): see that type's provenance note and
/// `worldgen::KNOWN_MISSING` (WG-01).
#[derive(Debug, Clone)]
pub struct SimplexNoise {
    /// Doubled permutation table (`p[256 + i] == p[i]`).
    perm: [u8; 512],
}

impl SimplexNoise {
    /// Builds the permutation table from a legacy (`java.util.Random`) stream.
    ///
    /// Matches vanilla's constructor: initialise `0..256`, then for each `k`
    /// swap `p[k]` with `p[k + nextInt(256 - k)]`, and finally mirror the
    /// table into the upper half.
    #[must_use]
    pub fn new(rng: &mut LegacyRandom) -> Self {
        let mut perm = [0_u8; 512];
        for (index, slot) in perm[..256].iter_mut().enumerate() {
            *slot = index as u8;
        }
        for k in 0..256usize {
            let swap_with = k + rng.next_int_bounded_java31((256 - k) as u32) as usize;
            perm.swap(k, swap_with);
        }
        for k in 256..512 {
            perm[k] = perm[k - 256];
        }
        Self { perm }
    }

    #[inline]
    fn dot(gradient: usize, x: f64, y: f64) -> f64 {
        SIMPLEX_GRADIENT[gradient][0] * x + SIMPLEX_GRADIENT[gradient][1] * y
    }

    /// Evaluates 2D simplex noise at `(x, y)`.
    ///
    /// This is the canonical 2D simplex construction (three corner
    /// contributions scaled by 70) over vanilla's gradient table.
    #[must_use]
    pub fn get_value_2d(&self, x: f64, y: f64) -> f64 {
        // Skewing/unskewing factors for 2D simplex, derived exactly like the
        // Java implementation so the constants round identically.
        let sqrt3 = 3.0_f64.sqrt();
        let f2 = 0.5 * (sqrt3 - 1.0);
        let g2 = (3.0 - sqrt3) / 6.0;

        let skew = (x + y) * f2;
        let i = (x + skew).floor() as i32;
        let j = (y + skew).floor() as i32;
        let unskew = f64::from(i + j) * g2;
        let origin_x = f64::from(i) - unskew;
        let origin_y = f64::from(j) - unskew;
        let x0 = x - origin_x;
        let y0 = y - origin_y;

        // Which of the two triangles of the rhombus contains the point.
        let (i1, j1) = if x0 > y0 { (1, 0) } else { (0, 1) };
        let x1 = x0 - f64::from(i1) + g2;
        let y1 = y0 - f64::from(j1) + g2;
        let x2 = x0 - 1.0 + 2.0 * g2;
        let y2 = y0 - 1.0 + 2.0 * g2;

        let ii = (i & 255) as usize;
        let jj = (j & 255) as usize;
        let gi0 = usize::from(self.perm[ii + usize::from(self.perm[jj])]) % 12;
        let gi1 =
            usize::from(self.perm[ii + i1 as usize + usize::from(self.perm[jj + j1 as usize])])
                % 12;
        let gi2 = usize::from(self.perm[ii + 1 + usize::from(self.perm[jj + 1])]) % 12;

        let mut total = 0.0;
        let corners = [(gi0, x0, y0), (gi1, x1, y1), (gi2, x2, y2)];
        for (gradient, cx, cy) in corners {
            let t = 0.5 - cx * cx - cy * cy;
            if t > 0.0 {
                let t2 = t * t;
                total += t2 * t2 * Self::dot(gradient, cx, cy);
            }
        }
        total * 70.0
    }
}

/// One octave of a vanilla `NormalNoise`: a pair of single-octave Perlin noises.
#[derive(Debug, Clone)]
struct NoiseOctave {
    first: ImprovedNoise,
    second: ImprovedNoise,
    frequency: f64,
    amplitude: f64,
}

/// Vanilla `NormalNoise` (paired octave noises with `INPUT_FACTOR`).
///
/// Mirrors 26.3 `NormalNoise.create`: two positional factories are forked from
/// the noise RNG, and each octave seeds its `first`/`second` Perlin noise from
/// `fromHashOf("octave_<n>")` on the respective factory.
#[derive(Debug, Clone)]
pub struct NormalNoise {
    octaves: Vec<NoiseOctave>,
    value_factor: f64,
}

impl NormalNoise {
    const INPUT_FACTOR: f64 = 1.018_126_888_217_522_7;

    /// Constructs a `NormalNoise` from `rng`, `first_octave`, and `amplitudes`.
    #[must_use]
    pub fn new(rng: &mut Xoroshiro128PlusPlus, first_octave: i32, amplitudes: &[f64]) -> Self {
        let first_factory = rng.fork_positional_factory();
        let second_factory = rng.fork_positional_factory();
        let mut octaves = Vec::with_capacity(amplitudes.len());
        let mut freq = 2.0_f64.powi(first_octave);
        // Normalizes the amplitude sum to ~1, like vanilla's octave amplitudes.
        let mut amp_scale = 2.0_f64.powi(amplitudes.len() as i32 - 1)
            / (2.0_f64.powi(amplitudes.len() as i32) - 1.0);
        let mut first_non_zero = None;
        let mut last_non_zero = 0usize;
        for (index, &amp) in amplitudes.iter().enumerate() {
            if amp != 0.0 {
                first_non_zero.get_or_insert(index);
                last_non_zero = index;
                let seed_name = format!("octave_{}", first_octave + index as i32);
                let mut first_rng = first_factory.fork_with_name(&seed_name);
                let mut second_rng = second_factory.fork_with_name(&seed_name);
                octaves.push(NoiseOctave {
                    first: ImprovedNoise::new(&mut first_rng),
                    second: ImprovedNoise::new(&mut second_rng),
                    frequency: freq,
                    amplitude: amp * amp_scale,
                });
            }
            freq *= 2.0;
            amp_scale *= 0.5;
        }
        // Vanilla divides by the octave span (last non-zero - first non-zero + 1).
        let span = first_non_zero
            .map_or(1, |first| last_non_zero - first + 1)
            .max(1);
        let value_factor = 0.166_666_666_666_666_66 / (0.1 * (1.0 + 1.0 / (span as f64)));
        Self {
            octaves,
            value_factor,
        }
    }

    /// Samples normalized noise at `(x, y, z)`.
    #[must_use]
    pub fn sample(&self, x: f64, y: f64, z: f64) -> f64 {
        let mut total = 0.0;
        for octave in &self.octaves {
            let frequency = octave.frequency;
            total += (octave
                .first
                .noise(x * frequency, y * frequency, z * frequency)
                + octave.second.noise(
                    x * frequency * Self::INPUT_FACTOR,
                    y * frequency * Self::INPUT_FACTOR,
                    z * frequency * Self::INPUT_FACTOR,
                ))
                * octave.amplitude;
        }
        total * self.value_factor
    }
}

/// Vanilla `BlendedNoise` 3D terrain sampler.
#[derive(Debug, Clone)]
pub struct BlendedNoise {
    min_limit: PerlinNoise,
    max_limit: PerlinNoise,
    main_noise: PerlinNoise,
    xz_scale: f64,
    y_scale: f64,
    xz_factor: f64,
    y_factor: f64,
    /// Reserved for vanilla's smear smoothing; the selector uses the plain main noise.
    #[allow(dead_code)]
    smear_scale_multiplier: f64,
}

impl BlendedNoise {
    /// Constructs `BlendedNoise` from an already-forked RNG (using `minecraft:blended_noise`).
    ///
    /// Vanilla `OldBlendedNoise` uses 16 octaves for the min/max limit noise and
    /// 8 octaves for the main noise.
    #[must_use]
    pub fn new(rng: &mut Xoroshiro128PlusPlus) -> Self {
        Self::with_scales(rng, 1.0, 1.0)
    }

    /// Constructs `BlendedNoise` with explicit horizontal/vertical coordinate scales.
    #[must_use]
    pub fn with_scales(rng: &mut Xoroshiro128PlusPlus, xz_scale: f64, y_scale: f64) -> Self {
        Self::with_parameters(rng, xz_scale, y_scale, 80.0, 160.0, 8.0)
    }

    /// Constructs `BlendedNoise` with the full vanilla parameter set from
    /// `worldgen/density_function/*/base_3d_noise.json`.
    #[must_use]
    pub fn with_parameters(
        rng: &mut Xoroshiro128PlusPlus,
        xz_scale: f64,
        y_scale: f64,
        xz_factor: f64,
        y_factor: f64,
        smear_scale_multiplier: f64,
    ) -> Self {
        Self {
            min_limit: PerlinNoise::new(rng, -15, &[1.0; 16]),
            max_limit: PerlinNoise::new(rng, -15, &[1.0; 16]),
            main_noise: PerlinNoise::new(rng, -7, &[1.0; 8]),
            xz_scale,
            y_scale,
            xz_factor,
            y_factor,
            smear_scale_multiplier,
        }
    }

    /// Samples blended 3D terrain noise at `(x, y, z)` with the legacy scaling.
    #[must_use]
    pub fn sample(&self, x: f64, y: f64, z: f64) -> f64 {
        let x = x * self.xz_scale;
        let y = y * self.y_scale;
        let z = z * self.xz_scale;
        let selector = (self.main_noise.sample(x * 0.5, y * 0.5, z * 0.5) * 12.8).clamp(0.0, 1.0);
        let min_v = self.min_limit.sample(x, y, z);
        let max_v = self.max_limit.sample(x, y, z);
        lerp(selector, min_v, max_v)
    }

    /// Samples the exact vanilla `OldBlendedNoise` formula.
    #[must_use]
    pub fn sample_vanilla(&self, x: f64, y: f64, z: f64) -> f64 {
        let x = x * 684.412 * self.xz_scale;
        let y = y * 684.412 * self.y_scale;
        let z = z * 684.412 * self.xz_scale;
        let main =
            self.main_noise
                .sample(x / self.xz_factor, y / self.y_factor, z / self.xz_factor);
        let min_v = self.min_limit.sample(x, y, z);
        let max_v = self.max_limit.sample(x, y, z);
        let selector = ((main / 10.0 + 1.0) / 2.0).clamp(0.0, 1.0);
        lerp(selector, min_v / 512.0, max_v / 512.0) / 128.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn simplex(seed: i64) -> SimplexNoise {
        SimplexNoise::new(&mut LegacyRandom::from_seed(seed))
    }

    #[test]
    fn simplex_is_deterministic_bounded_and_continuous() {
        let a = simplex(42);
        let b = simplex(42);
        let other = simplex(43);
        let mut differs = false;
        for x in -40..40 {
            for z in -40..40 {
                let (fx, fz) = (f64::from(x) * 0.37, f64::from(z) * 0.37);
                let value = a.get_value_2d(fx, fz);
                assert_eq!(
                    value,
                    b.get_value_2d(fx, fz),
                    "same seed must be deterministic"
                );
                assert!(
                    (-1.0..=1.0).contains(&value),
                    "simplex value {value} out of range at ({fx}, {fz})"
                );
                // Continuity: a 1/64 step must not jump.
                let neighbour = a.get_value_2d(fx + 0.015_625, fz);
                assert!(
                    (value - neighbour).abs() < 0.1,
                    "discontinuity at ({fx}, {fz})"
                );
                if value != other.get_value_2d(fx, fz) {
                    differs = true;
                }
            }
        }
        assert!(
            differs,
            "different seeds must produce different permutations"
        );
    }

    #[test]
    fn simplex_pins_fixed_seed_samples() {
        let noise = simplex(0);
        // Pinned from this implementation at the fixed legacy seed 0; guards
        // accidental changes to the permutation or gradient table. Parity of
        // these numbers with vanilla is unverified until an End fixture exists.
        let samples = [
            ((0.0, 0.0), 0.0),
            ((1.0, 0.0), -0.495_094_212_422_386_9),
            ((0.0, 1.0), -0.569_386_136_299_959_6),
            ((12.5, -7.25), 0.568_481_660_796_413_7),
            ((-100.0, 200.0), -0.605_455_738_248_179_9),
        ];
        for ((x, y), expected) in samples {
            assert_eq!(noise.get_value_2d(x, y), expected, "at ({x}, {y})");
        }
        // The origin sits on a lattice corner, so its gradient sum is zero.
        assert_eq!(noise.get_value_2d(0.0, 0.0), 0.0);
    }
}
