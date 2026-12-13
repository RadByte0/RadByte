//! Minecraft stream encryption (`AES-128-CFB8`) and offline UUID helpers.

use aes::Aes128;
use aes::cipher::{BlockEncrypt, KeyInit};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use uuid::Uuid;

/// Serializable snapshot of [`MinecraftCipher`] for zero-disconnect binary upgrades.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MinecraftCipherState {
    /// 16-byte AES-128 key (shared secret).
    pub key: [u8; 16],
    /// 16-byte CFB-8 encryptor feedback shift register.
    pub encrypt_iv: [u8; 16],
    /// 16-byte CFB-8 decryptor feedback shift register.
    pub decrypt_iv: [u8; 16],
}

impl core::fmt::Debug for MinecraftCipherState {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("MinecraftCipherState")
            .field("key", &"[REDACTED]")
            .field("encrypt_iv", &self.encrypt_iv)
            .field("decrypt_iv", &self.decrypt_iv)
            .finish()
    }
}

/// Minecraft `AES-128-CFB8` symmetric stream cipher pair.
///
/// In the Minecraft protocol, the 16-byte shared secret is used as both the AES-128 key
/// and the initial 16-byte IV. State is preserved across consecutive `encrypt` / `decrypt` calls.
#[derive(Clone)]
pub struct MinecraftCipher {
    key: [u8; 16],
    aes: Aes128,
    /// AES-128 encryption round keys (`round_keys[r]` for rounds 0..=10),
    /// derived once from `key` for the x86_64 AES-NI fast path.
    round_keys: [[u8; 16]; 11],
    encrypt_iv: [u8; 16],
    decrypt_iv: [u8; 16],
}

impl MinecraftCipher {
    /// Creates a new [`MinecraftCipher`] from the 16-byte `shared_secret`.
    #[must_use]
    pub fn new(shared_secret: &[u8; 16]) -> Self {
        Self::from_snapshot(MinecraftCipherState {
            key: *shared_secret,
            encrypt_iv: *shared_secret,
            decrypt_iv: *shared_secret,
        })
    }

    /// Captures the exact AES-128-CFB8 key and 16-byte feedback registers.
    #[must_use]
    pub fn snapshot(&self) -> MinecraftCipherState {
        MinecraftCipherState {
            key: self.key,
            encrypt_iv: self.encrypt_iv,
            decrypt_iv: self.decrypt_iv,
        }
    }

    /// Restores a [`MinecraftCipher`] from a previously captured [`MinecraftCipherState`].
    #[must_use]
    pub fn from_snapshot(state: MinecraftCipherState) -> Self {
        Self {
            key: state.key,
            aes: Aes128::new_from_slice(&state.key).expect("16-byte AES-128 key is always valid"),
            round_keys: aes128_round_keys(&state.key),
            encrypt_iv: state.encrypt_iv,
            decrypt_iv: state.decrypt_iv,
        }
    }

    /// Encrypts `data` in place, advancing the CFB-8 stream state.
    pub fn encrypt(&mut self, data: &mut [u8]) {
        #[cfg(target_arch = "x86_64")]
        {
            if std::is_x86_feature_detected!("aes") && std::is_x86_feature_detected!("sse2") {
                // SAFETY: AES-NI and SSE2 support was detected at runtime.
                unsafe { encrypt_aesni(&self.round_keys, &mut self.encrypt_iv, data) };
                return;
            }
        }
        self.encrypt_portable(data);
    }

    /// Portable CFB-8 encryption fallback: one AES block per byte, with the
    /// feedback register kept in a `u128` instead of shifting the IV array.
    fn encrypt_portable(&mut self, data: &mut [u8]) {
        let mut iv_u128 = u128::from_be_bytes(self.encrypt_iv);
        for byte in data.iter_mut() {
            let mut block = aes::Block::from(iv_u128.to_be_bytes());
            self.aes.encrypt_block(&mut block);
            let cipher_byte = *byte ^ block[0];
            *byte = cipher_byte;
            iv_u128 = (iv_u128 << 8) | u128::from(cipher_byte);
        }
        self.encrypt_iv = iv_u128.to_be_bytes();
    }

    /// Decrypts `data` in place, advancing the CFB-8 stream state.
    ///
    /// Uses parallelized 16-block AES-128 keystream generation (`encrypt_blocks`) because
    /// CFB-8 decryption feedback depends only on ciphertext bytes.
    pub fn decrypt(&mut self, data: &mut [u8]) {
        let (chunks, remainder) = data.as_chunks_mut::<16>();
        for chunk in chunks {
            let c = *chunk;

            // Build 16 shift-register inputs from `decrypt_iv` + ciphertext bytes.
            let mut blocks: [aes::Block; 16] = core::array::from_fn(|j| {
                let mut b = [0u8; 16];
                let iv_take = 16 - j;
                b[..iv_take].copy_from_slice(&self.decrypt_iv[j..]);
                if j > 0 {
                    b[iv_take..].copy_from_slice(&c[..j]);
                }
                b.into()
            });

            self.aes.encrypt_blocks(&mut blocks);
            for (j, byte) in chunk.iter_mut().enumerate() {
                *byte ^= blocks[j][0];
            }
            self.decrypt_iv = c;
        }

        for byte in remainder {
            let cipher_byte = *byte;
            let mut block = aes::Block::from(self.decrypt_iv);
            self.aes.encrypt_block(&mut block);
            *byte = cipher_byte ^ block[0];
            self.decrypt_iv.copy_within(1..16, 0);
            self.decrypt_iv[15] = cipher_byte;
        }
    }
}

impl Drop for MinecraftCipher {
    fn drop(&mut self) {
        // Volatile writes keep the compiler from eliding the wipe of the
        // raw key, its expanded round keys, and the feedback registers.
        unsafe {
            core::ptr::write_volatile(&mut self.key, [0u8; 16]);
            core::ptr::write_volatile(&mut self.round_keys, [[0u8; 16]; 11]);
            core::ptr::write_volatile(&mut self.encrypt_iv, [0u8; 16]);
            core::ptr::write_volatile(&mut self.decrypt_iv, [0u8; 16]);
        }
    }
}

/// AES-NI CFB-8 encryption: one AES round chain per byte, keeping the
/// feedback register in an SSE register (shift left by one byte, append the
/// ciphertext byte) instead of a memory round-trip per byte.
///
/// # Safety
///
/// The caller must ensure the CPU supports AES-NI and SSE2.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "aes,sse2")]
unsafe fn encrypt_aesni(round_keys: &[[u8; 16]; 11], iv: &mut [u8; 16], data: &mut [u8]) {
    use core::arch::x86_64::{
        __m128i, _mm_aesenc_si128, _mm_aesenclast_si128, _mm_cvtsi32_si128, _mm_cvtsi128_si32,
        _mm_loadu_si128, _mm_or_si128, _mm_setzero_si128, _mm_slli_si128, _mm_srli_si128,
        _mm_storeu_si128, _mm_xor_si128,
    };

    // SAFETY: the caller guarantees AES-NI + SSE2; all loads/stores are
    // in-bounds of the passed references.
    unsafe {
        let mut keys = [_mm_setzero_si128(); 11];
        for (dst, src) in keys.iter_mut().zip(round_keys.iter()) {
            *dst = _mm_loadu_si128(src.as_ptr().cast::<__m128i>());
        }
        let mut block = _mm_loadu_si128(iv.as_ptr().cast::<__m128i>());
        for byte in data.iter_mut() {
            let mut ks = _mm_xor_si128(block, keys[0]);
            for key in &keys[1..10] {
                ks = _mm_aesenc_si128(ks, *key);
            }
            ks = _mm_aesenclast_si128(ks, keys[10]);
            let cipher_byte = *byte ^ (_mm_cvtsi128_si32(ks) as u8);
            *byte = cipher_byte;
            block = _mm_srli_si128::<1>(block);
            block = _mm_or_si128(
                block,
                _mm_slli_si128::<15>(_mm_cvtsi32_si128(i32::from(cipher_byte))),
            );
        }
        _mm_storeu_si128(iv.as_mut_ptr().cast::<__m128i>(), block);
    }
}

/// AES-128 encryption key schedule (FIPS 197): `round_keys[r]` for rounds
/// 0..=10, used by the AES-NI fast path.
fn aes128_round_keys(key: &[u8; 16]) -> [[u8; 16]; 11] {
    const RCON: [u8; 10] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1B, 0x36];

    let mut words = [[0u8; 4]; 44];
    for (word, chunk) in words.iter_mut().take(4).zip(key.as_chunks::<4>().0) {
        word.copy_from_slice(chunk);
    }
    for i in 4..44 {
        let mut temp = words[i - 1];
        if i % 4 == 0 {
            temp = [temp[1], temp[2], temp[3], temp[0]];
            for byte in &mut temp {
                *byte = AES_SBOX[*byte as usize];
            }
            temp[0] ^= RCON[i / 4 - 1];
        }
        let prev = words[i - 4];
        words[i] = [
            prev[0] ^ temp[0],
            prev[1] ^ temp[1],
            prev[2] ^ temp[2],
            prev[3] ^ temp[3],
        ];
    }

    let mut round_keys = [[0u8; 16]; 11];
    for (round, round_key) in round_keys.iter_mut().enumerate() {
        for (chunk, word) in round_key
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(&words[round * 4..round * 4 + 4])
        {
            chunk.copy_from_slice(word);
        }
    }
    round_keys
}

/// AES S-box (FIPS 197).
const AES_SBOX: [u8; 256] = [
    0x63, 0x7C, 0x77, 0x7B, 0xF2, 0x6B, 0x6F, 0xC5, 0x30, 0x01, 0x67, 0x2B, 0xFE, 0xD7, 0xAB, 0x76,
    0xCA, 0x82, 0xC9, 0x7D, 0xFA, 0x59, 0x47, 0xF0, 0xAD, 0xD4, 0xA2, 0xAF, 0x9C, 0xA4, 0x72, 0xC0,
    0xB7, 0xFD, 0x93, 0x26, 0x36, 0x3F, 0xF7, 0xCC, 0x34, 0xA5, 0xE5, 0xF1, 0x71, 0xD8, 0x31, 0x15,
    0x04, 0xC7, 0x23, 0xC3, 0x18, 0x96, 0x05, 0x9A, 0x07, 0x12, 0x80, 0xE2, 0xEB, 0x27, 0xB2, 0x75,
    0x09, 0x83, 0x2C, 0x1A, 0x1B, 0x6E, 0x5A, 0xA0, 0x52, 0x3B, 0xD6, 0xB3, 0x29, 0xE3, 0x2F, 0x84,
    0x53, 0xD1, 0x00, 0xED, 0x20, 0xFC, 0xB1, 0x5B, 0x6A, 0xCB, 0xBE, 0x39, 0x4A, 0x4C, 0x58, 0xCF,
    0xD0, 0xEF, 0xAA, 0xFB, 0x43, 0x4D, 0x33, 0x85, 0x45, 0xF9, 0x02, 0x7F, 0x50, 0x3C, 0x9F, 0xA8,
    0x51, 0xA3, 0x40, 0x8F, 0x92, 0x9D, 0x38, 0xF5, 0xBC, 0xB6, 0xDA, 0x21, 0x10, 0xFF, 0xF3, 0xD2,
    0xCD, 0x0C, 0x13, 0xEC, 0x5F, 0x97, 0x44, 0x17, 0xC4, 0xA7, 0x7E, 0x3D, 0x64, 0x5D, 0x19, 0x73,
    0x60, 0x81, 0x4F, 0xDC, 0x22, 0x2A, 0x90, 0x88, 0x46, 0xEE, 0xB8, 0x14, 0xDE, 0x5E, 0x0B, 0xDB,
    0xE0, 0x32, 0x3A, 0x0A, 0x49, 0x06, 0x24, 0x5C, 0xC2, 0xD3, 0xAC, 0x62, 0x91, 0x95, 0xE4, 0x79,
    0xE7, 0xC8, 0x37, 0x6D, 0x8D, 0xD5, 0x4E, 0xA9, 0x6C, 0x56, 0xF4, 0xEA, 0x65, 0x7A, 0xAE, 0x08,
    0xBA, 0x78, 0x25, 0x2E, 0x1C, 0xA6, 0xB4, 0xC6, 0xE8, 0xDD, 0x74, 0x1F, 0x4B, 0xBD, 0x8B, 0x8A,
    0x70, 0x3E, 0xB5, 0x66, 0x48, 0x03, 0xF6, 0x0E, 0x61, 0x35, 0x57, 0xB9, 0x86, 0xC1, 0x1D, 0x9E,
    0xE1, 0xF8, 0x98, 0x11, 0x69, 0xD9, 0x8E, 0x94, 0x9B, 0x1E, 0x87, 0xE9, 0xCE, 0x55, 0x28, 0xDF,
    0x8C, 0xA1, 0x89, 0x0D, 0xBF, 0xE6, 0x42, 0x68, 0x41, 0x99, 0x2D, 0x0F, 0xB0, 0x54, 0xBB, 0x16,
];

/// MD5 digest (RFC 1321), needed for vanilla's `nameUUIDFromBytes`.
fn md5_digest(data: &[u8]) -> [u8; 16] {
    const K: [u32; 64] = [
        0xd76a_a478,
        0xe8c7_b756,
        0x2420_70db,
        0xc1bd_ceee,
        0xf57c_0faf,
        0x4787_c62a,
        0xa830_4613,
        0xfd46_9501,
        0x6980_98d8,
        0x8b44_f7af,
        0xffff_5bb1,
        0x895c_d7be,
        0x6b90_1122,
        0xfd98_7193,
        0xa679_438e,
        0x49b4_0821,
        0xf61e_2562,
        0xc040_b340,
        0x265e_5a51,
        0xe9b6_c7aa,
        0xd62f_105d,
        0x0244_1453,
        0xd8a1_e681,
        0xe7d3_fbc8,
        0x21e1_cde6,
        0xc337_07d6,
        0xf4d5_0d87,
        0x455a_14ed,
        0xa9e3_e905,
        0xfcef_a3f8,
        0x676f_02d9,
        0x8d2a_4c8a,
        0xfffa_3942,
        0x8771_f681,
        0x6d9d_6122,
        0xfde5_380c,
        0xa4be_ea44,
        0x4bde_cfa9,
        0xf6bb_4b60,
        0xbebf_bc70,
        0x289b_7ec6,
        0xeaa1_27fa,
        0xd4ef_3085,
        0x0488_1d05,
        0xd9d4_d039,
        0xe6db_99e5,
        0x1fa2_7cf8,
        0xc4ac_5665,
        0xf429_2244,
        0x432a_ff97,
        0xab94_23a7,
        0xfc93_a039,
        0x655b_59c3,
        0x8f0c_cc92,
        0xffef_f47d,
        0x8584_5dd1,
        0x6fa8_7e4f,
        0xfe2c_e6e0,
        0xa301_4314,
        0x4e08_11a1,
        0xf753_7e82,
        0xbd3a_f235,
        0x2ad7_d2bb,
        0xeb86_d391,
    ];
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, //
        5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, //
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, //
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = data.to_vec();
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_le_bytes());

    let (mut a0, mut b0, mut c0, mut d0) = (
        0x6745_2301u32,
        0xefcd_ab89u32,
        0x98ba_dcfeu32,
        0x1032_5476u32,
    );
    for block in padded.as_chunks::<64>().0 {
        let mut m = [0u32; 16];
        for (i, word) in m.iter_mut().enumerate() {
            *word = u32::from_le_bytes(block[i * 4..i * 4 + 4].try_into().unwrap());
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let tmp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(S[i]));
            a = tmp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

/// Computes the standard Minecraft offline-mode UUID: vanilla
/// `UUID.nameUUIDFromBytes("OfflinePlayer:<username>")` — MD5 of the
/// bytes only (no namespace prefix), with version/variant bits set.
#[must_use]
pub fn offline_player_uuid(username: &str) -> Uuid {
    let input = format!("OfflinePlayer:{username}");
    let mut digest = md5_digest(input.as_bytes());
    digest[6] = (digest[6] & 0x0f) | 0x30;
    digest[8] = (digest[8] & 0x3f) | 0x80;
    Uuid::from_bytes(digest)
}

/// Computes Mojang's signed two's-complement SHA-1 hex digest used for
/// `sessionserver.mojang.com/session/minecraft/hasJoined`.
#[must_use]
pub fn mojang_server_hash(server_id: &str, shared_secret: &[u8], public_key_der: &[u8]) -> String {
    let mut hasher = Sha1::new();
    hasher.update(server_id.as_bytes());
    hasher.update(shared_secret);
    hasher.update(public_key_der);
    let mut digest: [u8; 20] = hasher.finalize().into();

    let negative = (digest[0] & 0x80) != 0;
    if negative {
        // Two's complement negate 160-bit big-endian integer.
        let mut carry = true;
        for byte in digest.iter_mut().rev() {
            *byte = !*byte;
            if carry {
                let (next, overflow) = byte.overflowing_add(1);
                *byte = next;
                carry = overflow;
            }
        }
    }

    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let trimmed = hex.trim_start_matches('0');
    let body = if trimmed.is_empty() { "0" } else { trimmed };

    if negative {
        format!("-{body}")
    } else {
        body.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aes_cfb8_roundtrip_streaming() {
        let secret = [0x42_u8; 16];
        let mut server = MinecraftCipher::new(&secret);
        let mut client = MinecraftCipher::new(&secret);

        let mut msg1 = *b"Hello ";
        let mut msg2 = *b"RadByte 26.3!";

        server.encrypt(&mut msg1);
        server.encrypt(&mut msg2);
        assert_ne!(&msg1, b"Hello ");

        client.decrypt(&mut msg1);
        client.decrypt(&mut msg2);
        assert_eq!(&msg1, b"Hello ");
        assert_eq!(&msg2, b"RadByte 26.3!");
    }

    #[test]
    fn aes_cfb8_batched_decrypt_matches_reference() {
        use cfb8::Decryptor;
        use cfb8::cipher::BlockDecryptMut;
        use cfb8::cipher::KeyIvInit;

        let secret = [0xA5_u8; 16];
        let mut enc = MinecraftCipher::new(&secret);
        let mut dec_fast = MinecraftCipher::new(&secret);
        let mut dec_ref = Decryptor::<Aes128>::new_from_slices(&secret, &secret).unwrap();

        for len in [0_usize, 1, 7, 15, 16, 17, 31, 32, 63, 64, 129] {
            let plain: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_mul(31)).collect();
            let mut cipher = plain.clone();
            enc.encrypt(&mut cipher);

            let mut fast_out = cipher.clone();
            dec_fast.decrypt(&mut fast_out);

            let mut ref_out = cipher;
            for b in &mut ref_out {
                dec_ref.decrypt_block_mut(core::slice::from_mut(b).into());
            }

            assert_eq!(fast_out, plain, "mismatch with plaintext at len={len}");
            assert_eq!(fast_out, ref_out, "mismatch with reference at len={len}");
        }
    }

    #[test]
    fn aes_cfb8_encrypt_matches_reference_on_all_paths() {
        use cfb8::Encryptor;
        use cfb8::cipher::BlockEncryptMut;
        use cfb8::cipher::KeyIvInit;
        // Only the x86_64 AES-NI branch below reads the reference IV state.
        #[cfg(target_arch = "x86_64")]
        use cfb8::cipher::IvState;

        let secret = [0x5A_u8; 16];
        for len in [0_usize, 1, 15, 16, 17, 1024, 65536] {
            let plain: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_mul(37)).collect();

            let mut expected = plain.clone();
            let mut reference = Encryptor::<Aes128>::new_from_slices(&secret, &secret).unwrap();
            for byte in &mut expected {
                reference.encrypt_block_mut(core::slice::from_mut(byte).into());
            }

            // Runtime-selected path (AES-NI on x86_64 when available).
            let mut selected = plain.clone();
            MinecraftCipher::new(&secret).encrypt(&mut selected);
            assert_eq!(selected, expected, "selected path mismatch at len={len}");

            // Portable fallback, explicitly.
            let mut portable = plain.clone();
            MinecraftCipher::new(&secret).encrypt_portable(&mut portable);
            assert_eq!(portable, expected, "portable path mismatch at len={len}");

            // AES-NI fast path, explicitly, when the CPU supports it.
            #[cfg(target_arch = "x86_64")]
            if std::is_x86_feature_detected!("aes") && std::is_x86_feature_detected!("sse2") {
                let cipher = MinecraftCipher::new(&secret);
                let mut iv = cipher.encrypt_iv;
                let mut accelerated = plain.clone();
                // SAFETY: AES-NI and SSE2 support was detected above.
                unsafe { encrypt_aesni(&cipher.round_keys, &mut iv, &mut accelerated) };
                assert_eq!(accelerated, expected, "AES-NI path mismatch at len={len}");
                assert_eq!(
                    &iv[..],
                    &reference.iv_state()[..],
                    "AES-NI IV mismatch at len={len}"
                );
            }
        }
    }

    #[test]
    fn cipher_state_debug_redacts_key() {
        let state = MinecraftCipherState {
            key: [0xAB; 16],
            encrypt_iv: [0x01; 16],
            decrypt_iv: [0x02; 16],
        };
        let debug = format!("{state:?}");
        assert!(debug.contains("[REDACTED]"), "{debug}");
        assert!(!debug.contains("171"), "raw key bytes leaked: {debug}");
    }

    #[test]
    fn offline_uuid_is_deterministic() {
        let u1 = offline_player_uuid("Steve");
        let u2 = offline_player_uuid("Steve");
        assert_eq!(u1, u2);
        assert_ne!(u1, offline_player_uuid("Alex"));
        // Vanilla `nameUUIDFromBytes("OfflinePlayer:Steve")` vectors
        // (MD5-only, no namespace prefix).
        assert_eq!(u1.to_string(), "5627dd98-e6be-3c21-b8a8-e92344183641");
        assert_eq!(
            offline_player_uuid("Notch").to_string(),
            "b50ad385-829d-3141-a216-7e7d7539ba7f"
        );
        // Raw MD5 self-check (RFC 1321 test suite values).
        assert_eq!(md5_digest(b"abc")[0], 0x90);
        assert_eq!(md5_digest(b"")[0], 0xd4);
    }

    #[test]
    fn mojang_hash_matches_known_vectors() {
        // Known Minecraft protocol test vector for "jeb_"
        let hash = mojang_server_hash("", b"jeb_", b"");
        assert_eq!(hash, "-7c9d5b0044c130109a5d7b5fb5c317c02b4e28c1");
        let hash_pos = mojang_server_hash("", b"Notch", b"");
        assert_eq!(hash_pos, "4ed1f46bbe04bc756bcb17c0c7ce3e4632f06a48");
    }
}
