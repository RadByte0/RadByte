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
    /// Seeds from a 64-bit world seed using Mojang's Stafford Mix13 expansion.    #[must_use]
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
    #[must_use]
    pub fn fork_positional(&mut self, x: i32, y: i32, z: i32) -> Self {
        let pos_hash = (i64::from(x).wrapping_mul(3_129_871))
            ^ (i64::from(z).wrapping_mul(116_129_781))
            ^ i64::from(y);
        let lo = mix_stafford_13((pos_hash as u64) ^ self.lo);
        let hi = mix_stafford_13(self.hi ^ GOLDEN_GAMMA);
        Self { lo, hi }
    }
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

    /// Returns a uniform `f64` in `[0.0, 1.0)`.
    #[inline]
    pub fn next_double(&mut self) -> f64 {
        let hi = i64::from(self.next_bits(26)) << 27;
        let lo = i64::from(self.next_bits(27));
        ((hi + lo) as f64) / ((1_u64 << 53) as f64)
    }
}
