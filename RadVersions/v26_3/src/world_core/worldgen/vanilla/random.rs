//! Vanilla-compatible deterministic PRNGs (`Xoroshiro128++` with MD5 hashing and `LegacyRandom`).

const STAFFORD_1: u64 = 0xBF58_476D_1CE4_E5B9;
const STAFFORD_2: u64 = 0x94D0_49BB_1331_11EB;
const GOLDEN_GAMMA: u64 = 0x9E37_79B9_7F4A_7C15;

#[inline]
const fn mix_stafford_13(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(STAFFORD_1);
    z = (z ^ (z >> 27)).wrapping_mul(STAFFORD_2);
    z ^ (z >> 31)
}

/// Pure-Rust MD5 returning `(lo, hi)` little-endian `u64` words matching Mojang `seedFromHashOf`.
#[must_use]
pub fn md5_128(input: &[u8]) -> (u64, u64) {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let mut msg = input.to_vec();
    let bit_len = (input.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let (mut a0, mut b0, mut c0, mut d0) = (0x6745_2301_u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476);
    for chunk in msg.as_chunks::<64>().0 {
        let mut m = [0_u32; 16];
        for (i, word) in m.iter_mut().enumerate() {
            let off = i * 4;
            *word =
                u32::from_le_bytes([chunk[off], chunk[off + 1], chunk[off + 2], chunk[off + 3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(S[i]));
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut digest = [0_u8; 16];
    digest[0..4].copy_from_slice(&a0.to_le_bytes());
    digest[4..8].copy_from_slice(&b0.to_le_bytes());
    digest[8..12].copy_from_slice(&c0.to_le_bytes());
    digest[12..16].copy_from_slice(&d0.to_le_bytes());
    let lo = u64::from_be_bytes(digest[0..8].try_into().unwrap_or([0; 8]));
    let hi = u64::from_be_bytes(digest[8..16].try_into().unwrap_or([0; 8]));
    (lo, hi)
}

/// Vanilla `Xoroshiro128++` PRNG.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Xoroshiro128PlusPlus {
    lo: u64,
    hi: u64,
}

impl Xoroshiro128PlusPlus {
    /// Seeds from a 64-bit world seed using Mojang's Stafford Mix13 expansion.
    pub fn from_seed(seed: i64) -> Self {
        let s0 = (seed as u64) ^ 0x6A09_E667_F3BC_C909;
        let s1 = s0.wrapping_add(GOLDEN_GAMMA);
        let lo = mix_stafford_13(s0);
        let hi = mix_stafford_13(s1);
        if lo == 0 && hi == 0 {
            Self {
                lo: 0x9E37_79B9_7F4A_7C15,
                hi: 0x6A09_E667_F3BC_C909,
            }
        } else {
            Self { lo, hi }
        }
    }

    /// Seeds from a named resource key via MD5 (`seedFromHashOf`).
    #[must_use]
    pub fn from_hash_of(name: &str) -> Self {
        let (lo, hi) = md5_128(name.as_bytes());
        if lo == 0 && hi == 0 {
            Self::from_seed(0)
        } else {
            Self { lo, hi }
        }
    }

    /// Generates the next 64-bit unsigned integer.
    #[inline]
    pub fn next_long(&mut self) -> u64 {
        let s0 = self.lo;
        let mut s1 = self.hi;
        let result = s0.wrapping_add(s1).rotate_left(17).wrapping_add(s0);
        s1 ^= s0;
        self.lo = s0.rotate_left(49) ^ s1 ^ (s1 << 21);
        self.hi = s1.rotate_left(28);
        result
    }

    /// Generates the next 32-bit unsigned integer (lower half of `next_long`,
    /// matching Java `(int) nextLong()`).
    #[inline]
    pub fn next_u32(&mut self) -> u32 {
        self.next_long() as u32
    }

    /// Generates the next 32-bit signed integer.
    #[inline]
    pub fn next_int(&mut self) -> i32 {
        (self.next_long() & 0xFFFF_FFFF) as i32
    }

    /// Generates a bounded non-negative integer in `0..bound` using Lemire's
    /// multiply-shift method with rejection.
    ///
    /// This is deliberately kept for the streams that provably use it in
    /// vanilla (the noise permutation in `noise.rs`, aquifer, structures and
    /// loot): switching those streams to the Java-style draw below regresses
    /// the oracle world. Feature-placement streams seeded through the
    /// decoration seed use [`Self::next_int_bounded_java31`] instead; the two
    /// methods are not interchangeable.
    #[inline]
    pub fn next_int_bounded(&mut self, bound: u32) -> u32 {
        if bound <= 1 {
            return 0;
        }
        let bound = u64::from(bound);
        loop {
            let product = u64::from(self.next_u32()).wrapping_mul(bound);
            if (product & 0xFFFF_FFFF) < bound {
                continue;
            }
            return (product >> 32) as u32;
        }
    }

    /// Generates a bounded non-negative integer in `0..bound` using the
    /// Java-style 31-bit draw proven for deco-seeded feature-placement streams.
    ///
    /// The draw is `r31 = (next_long() >> 33) as u32`. For a power-of-two
    /// `bound` the result is `(bound * r31) >> 31`; otherwise the Java
    /// rejection loop keeps the draw when
    /// `u.wrapping_sub(u % bound).wrapping_add(bound - 1) as i32 >= 0` and
    /// redraws otherwise (mirroring `LegacyRandom::next_bounded` in
    /// `carver.rs`). `bound <= 1` returns `0` without consuming a draw.
    ///
    /// Only use this on streams seeded via the decoration/feature-seed chain
    /// (`set_feature_seed` in `features.rs`); noise, aquifer, structure and
    /// loot streams must keep [`Self::next_int_bounded`] (Lemire).
    #[inline]
    pub fn next_int_bounded_java31(&mut self, bound: u32) -> u32 {
        if bound <= 1 {
            return 0;
        }
        let mut u = (self.next_long() >> 33) as u32;
        let m = bound - 1;
        if bound & m == 0 {
            return ((u64::from(bound) * u64::from(u)) >> 31) as u32;
        }
        loop {
            let r = u % bound;
            // Java: `u - (r = u % bound) + m < 0` redraws.
            if u.wrapping_sub(r).wrapping_add(m) as i32 >= 0 {
                return r;
            }
            u = (self.next_long() >> 33) as u32;
        }
    }

    /// Generates a uniform `f64` in `[0.0, 1.0)`.
    #[inline]
    pub fn next_double(&mut self) -> f64 {
        ((self.next_long() >> 11) as f64) * (1.0 / ((1_u64 << 53) as f64))
    }

    /// Generates a uniform `f32` in `[0.0, 1.0)`.
    #[inline]
    pub fn next_float(&mut self) -> f32 {
        ((self.next_long() >> 40) as f32) * (1.0 / ((1_u32 << 24) as f32))
    }

    /// Forks a new RNG from this one using MD5 hash of `name` as in vanilla `seedFromHashOf`.
    ///
    /// The 128-bit MD5 digest is XOR-ed into the current state as in vanilla
    /// `XoroshiroPositionalRandomFactory` (with a zero-state guard).
    #[must_use]
    pub fn fork_with_name(&self, name: &str) -> Self {
        let (hash_lo, hash_hi) = md5_128(name.as_bytes());
        let lo = self.lo ^ hash_lo;
        let hi = self.hi ^ hash_hi;
        if lo == 0 && hi == 0 {
            Self::from_seed(0)
        } else {
            Self { lo, hi }
        }
    }

    /// Forks a positional factory seed by consuming two `next_long` values.
    ///
    /// Matches vanilla `RandomState`'s positional factory chain
    /// (`from_seed(seed).fork_positional()`), with a zero-state guard. Named
    /// `_factory` because [`Self::fork_positional`] already forks at `(x, y, z)`.
    #[must_use]
    pub fn fork_positional_factory(&mut self) -> Self {
        let lo = self.next_long();
        let hi = self.next_long();
        if lo == 0 && hi == 0 {
            Self::from_seed(0)
        } else {
            Self { lo, hi }
        }
    }
    /// Forks a positional child RNG at `(x, y, z)`.
    ///
    /// Matches vanilla `XoroshiroPositionalRandomFactory.at`: the child state is
    /// `(Mth.getSeed(x, y, z) ^ seedLo, seedHi)` - the positional hash is only
    /// XOR-ed into the low word and the high word is left untouched.
    #[must_use]
    pub fn fork_positional(&mut self, x: i32, y: i32, z: i32) -> Self {
        let pos_hash = mth_get_seed(x, y, z);
        Self {
            lo: pos_hash ^ self.lo,
            hi: self.hi,
        }
    }
}

/// Vanilla `Mth.getSeed(x, y, z)`: the positional hash mixed into the low word
/// by [`Xoroshiro128PlusPlus::fork_positional`].
///
/// The `x` term is an `int` product (wrapping, then sign-extended), the `z` term
/// a `long` product; the combined value is squared and shifted right
/// arithmetically by 16 (`l * l * 42317861 + l * 11 >> 16`).
#[inline]
fn mth_get_seed(x: i32, y: i32, z: i32) -> u64 {
    let base = i64::from(x.wrapping_mul(3_129_871))
        ^ i64::from(z).wrapping_mul(116_129_781)
        ^ i64::from(y);
    let mixed = base
        .wrapping_mul(base)
        .wrapping_mul(42_317_861)
        .wrapping_add(base.wrapping_mul(11));
    (mixed >> 16) as u64
}

/// Deterministic RNG for a named datapack noise following vanilla's
/// `RandomState` chain: `from_seed(seed).fork_positional().fork_with_name(name)`.
#[must_use]
pub fn positional_named(seed: i64, name: &str) -> Xoroshiro128PlusPlus {
    let mut base = Xoroshiro128PlusPlus::from_seed(seed);
    base.fork_positional_factory().fork_with_name(name)
}

/// Vanilla `LegacyRandom` (`java.util.Random` 48-bit LCG).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LegacyRandom {
    seed: u64,
}

impl LegacyRandom {
    const MULTIPLIER: u64 = 25_214_903_917;
    const ADDEND: u64 = 11;
    const MASK: u64 = (1_u64 << 48) - 1;

    /// Seeds using `java.util.Random` XOR scrambling.
    #[must_use]
    pub const fn from_seed(seed: i64) -> Self {
        Self {
            seed: ((seed as u64) ^ Self::MULTIPLIER) & Self::MASK,
        }
    }

    /// Advances the LCG and returns the top `bits` bits.
    #[inline]
    pub fn next_bits(&mut self, bits: u32) -> i32 {
        self.seed = self
            .seed
            .wrapping_mul(Self::MULTIPLIER)
            .wrapping_add(Self::ADDEND)
            & Self::MASK;
        (self.seed >> (48 - bits)) as i32
    }

    /// Returns a 32-bit signed integer.
    #[inline]
    pub fn next_int(&mut self) -> i32 {
        self.next_bits(32)
    }

    /// Returns a bounded non-negative integer in `0..bound`
    /// (`java.util.Random.nextInt(bound)`: a 31-bit draw with rejection).
    ///
    /// This is the legacy-stream counterpart of
    /// [`Xoroshiro128PlusPlus::next_int_bounded_java31`], but the two are not
    /// interchangeable: this method draws `next_bits(31)` from the 48-bit LCG
    /// while the Xoroshiro variant derives its 31 bits from `next_long() >> 33`.
    /// The suffix makes the draw explicit at every call site.
    ///
    /// A zero bound yields `0` instead of Java's `IllegalArgumentException`
    /// so callers stay total; every legacy source in worldgen passes a
    /// positive bound.
    #[inline]
    pub fn next_int_bounded_java31(&mut self, bound: u32) -> u32 {
        if bound == 0 {
            return 0;
        }
        let m = bound.wrapping_sub(1);
        let mut u = self.next_bits(31) as u32;
        if bound & m == 0 {
            // Power of two: `(bound * (long) u) >> 31`.
            return ((u64::from(bound) * u64::from(u)) >> 31) as u32;
        }
        loop {
            let r = u % bound;
            // Java redraws while `u - r + m < 0` in wrapping 32-bit arithmetic.
            if (u.wrapping_sub(r).wrapping_add(m) as i32) >= 0 {
                return r;
            }
            u = self.next_bits(31) as u32;
        }
    }

    /// Returns a uniform `f64` in `[0.0, 1.0)`.
    #[inline]
    pub fn next_double(&mut self) -> f64 {
        let hi = i64::from(self.next_bits(26)) << 27;
        let lo = i64::from(self.next_bits(27));
        ((hi + lo) as f64) / ((1_u64 << 53) as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positional_hash_matches_vanilla_get_seed() {
        // Values observed through vanilla surface-rule probes (Mth.getSeed).
        let cases = [
            (0, 0, 0, 0x0000_0000_0000_0000_u64),
            (1, 0, 0, 0x0000_7908_515f_475b),
            (0, 1, 0, 0x0000_0000_0000_0285),
            (3, 7, -5, 0xffff_b003_5dc9_1afa),
            (-20, 4, 14, 0xffff_eff0_8019_ec5f),
            (17, 2, 2, 0xffff_e988_b9d8_71ac),
            (44, 2, 32, 0x0000_013c_fd65_e842),
            (-13, 0, 46, 0x0000_613d_ef13_9d86),
            (10, 5, 27, 0xffff_b9fe_1d4e_9744),
            (-8, 6, 41, 0xffff_cd8d_07e6_14f3),
            (33, 2, 5, 0x0000_36e5_54f4_3cf6),
            (-21, 7, 17, 0xffff_c8ad_8d63_dd92),
            // The x product is a wrapping `int` multiply (verified in-game at
            // x ~ 700, beyond the 32-bit overflow point); z stays a long product.
            (700, 0, 0, 0x0000_1bbf_16f0_3f23),
            (700, 5, -700, 0xffff_8f12_ff5d_3dac),
            (-700, 3, 700, 0xffff_d3c8_cfb4_cc5c),
        ];
        for (x, y, z, expected) in cases {
            assert_eq!(mth_get_seed(x, y, z), expected, "getSeed({x}, {y}, {z})");
        }
        // The final shift is arithmetic (Java `>>`), so negative products keep
        // their sign extension instead of becoming small positive values.
        assert_eq!(mth_get_seed(3, 7, -5) >> 48, 0xffff);
    }

    #[test]
    fn fork_positional_xors_hash_into_lo_and_keeps_hi() {
        let mut parent = Xoroshiro128PlusPlus {
            lo: 0x0123_4567_89ab_cdef,
            hi: 0xfedc_ba98_7654_3210,
        };
        let child = parent.fork_positional(1, 2, 3);
        assert_eq!(child.lo, parent.lo ^ mth_get_seed(1, 2, 3));
        assert_eq!(child.hi, parent.hi);
        assert_eq!(child, parent.fork_positional(1, 2, 3));
        // getSeed(0, 0, 0) is zero, so forking at the origin is the identity.
        let origin = parent.fork_positional(0, 0, 0);
        assert_eq!(origin, parent);
    }

    #[test]
    fn positional_next_float_matches_vanilla_surface_probe() {
        // Factory state recovered from a vanilla surface-rule probe using
        // random_name `probe:test` in a seed-5 world; the expected buckets were
        // read from the generated world (32 buckets, i.e. `nextFloat() * 32`).
        let mut parent = Xoroshiro128PlusPlus {
            lo: 0xcf45_02c0_df24_0000,
            hi: 0x0000_686c_53d8_0000,
        };
        let cases = [
            (0, 0, 0, 20),
            (1, 0, 0, 18),
            (0, 1, 0, 20),
            (3, 7, -5, 12),
            (-20, 4, 14, 27),
            (17, 2, 2, 27),
            (44, 2, 32, 21),
            (-13, 0, 46, 13),
            (10, 5, 27, 15),
            (-8, 6, 41, 20),
            (33, 2, 5, 1),
            (-21, 7, 17, 18),
        ];
        for (x, y, z, bucket) in cases {
            let v = parent.fork_positional(x, y, z).next_float();
            assert_eq!((f64::from(v) * 32.0) as u32, bucket, "at({x}, {y}, {z})");
        }
    }

    #[test]
    fn java31_bounded_matches_feature_probe_exp_col() {
        // Probe vector: from_seed(60005), 32x nextInt(16) on a deco-seeded
        // feature-placement stream (radbyte_feature_probe `rng2.py`).
        let expected: [u32; 32] = [
            7, 12, 2, 13, 3, 10, 10, 4, 10, 9, 7, 3, 15, 2, 5, 15, 13, 14, 4, 12, 11, 2, 6, 8, 12,
            8, 11, 13, 2, 10, 2, 12,
        ];
        let mut rng = Xoroshiro128PlusPlus::from_seed(60_005);
        for (i, &want) in expected.iter().enumerate() {
            assert_eq!(rng.next_int_bounded_java31(16), want, "expCol draw {i}");
        }
    }

    #[test]
    fn java31_bounded_matches_feature_triple_including_384() {
        // Feature triple x = nextInt(16), z = nextInt(16), y = nextInt(384)
        // from seed deco + 60000 + index, with deco(0, 0) = worldSeed.
        // Index 0 in a seed-0 world is seed 60000; 384 is not a power of two.
        let mut rng = Xoroshiro128PlusPlus::from_seed(60_000);
        assert_eq!(rng.next_int_bounded_java31(16), 10);
        assert_eq!(rng.next_int_bounded_java31(16), 9);
        assert_eq!(rng.next_int_bounded_java31(384), 348);

        let mut rng = Xoroshiro128PlusPlus::from_seed(60_001);
        assert_eq!(rng.next_int_bounded_java31(16), 3);
        assert_eq!(rng.next_int_bounded_java31(16), 13);
        assert_eq!(rng.next_int_bounded_java31(384), 233);
    }

    #[test]
    fn java31_bounded_at_most_one_consumes_no_draw() {
        let mut rng = Xoroshiro128PlusPlus::from_seed(60_005);
        assert_eq!(rng.next_int_bounded_java31(0), 0);
        assert_eq!(rng.next_int_bounded_java31(1), 0);
        let mut fresh = Xoroshiro128PlusPlus::from_seed(60_005);
        assert_eq!(rng.next_long(), fresh.next_long());
    }

    #[test]
    fn java31_bounded_rejection_redraws() {
        // bound = 2^30 + 1: from seed 1 the first r31 is 2_027_148_889,
        // whose remainder 953_407_064 makes
        // `u - r + (bound - 1) == 2_147_483_649`, negative as i32, so the
        // draw is rejected and the result comes from the second draw.
        let bound: u32 = (1 << 30) + 1;
        let mut rng = Xoroshiro128PlusPlus::from_seed(1);
        assert_eq!(rng.next_int_bounded_java31(bound), 751_073_537);
    }

    #[test]
    fn legacy_bounded_draws_match_java_semantics() {
        // Power of two: nextInt(256) == (256 * r) >> 31 == r >> 23.
        let mut a = LegacyRandom::from_seed(42);
        let mut b = LegacyRandom::from_seed(42);
        assert_eq!(
            a.next_int_bounded_java31(256),
            (b.next_bits(31) as u32) >> 23
        );
        // Non power of two: deterministic and always in range.
        let mut a = LegacyRandom::from_seed(7);
        let mut b = LegacyRandom::from_seed(7);
        for _ in 0..64 {
            let value = a.next_int_bounded_java31(13);
            assert!(value < 13);
            assert_eq!(value, b.next_int_bounded_java31(13));
        }
        // Zero bound is total here (Java throws) and consumes no draw.
        let mut a = LegacyRandom::from_seed(1);
        let mut b = LegacyRandom::from_seed(1);
        assert_eq!(a.next_int_bounded_java31(0), 0);
        assert_eq!(a.next_int(), b.next_int());
        // Bound 1 still consumes one 31-bit draw, exactly like Java.
        let mut a = LegacyRandom::from_seed(1);
        let mut b = LegacyRandom::from_seed(1);
        assert_eq!(a.next_int_bounded_java31(1), 0);
        let _ = b.next_bits(31);
        assert_eq!(a.next_int(), b.next_int());
    }
}
