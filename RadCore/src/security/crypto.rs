//! Minecraft stream encryption (`AES-128-CFB8`) and offline UUID helpers.

use aes::Aes128;
use aes::cipher::{BlockEncrypt, KeyInit};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use uuid::Uuid;

/// Serializable snapshot of [`MinecraftCipher`] for zero-disconnect binary upgrades.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MinecraftCipherState {
    /// 16-byte AES-128 key (shared secret).
    pub key: [u8; 16],
    /// 16-byte CFB-8 encryptor feedback shift register.
    pub encrypt_iv: [u8; 16],
    /// 16-byte CFB-8 decryptor feedback shift register.
    pub decrypt_iv: [u8; 16],
}

/// Minecraft `AES-128-CFB8` symmetric stream cipher pair.
///
/// In the Minecraft protocol, the 16-byte shared secret is used as both the AES-128 key
/// and the initial 16-byte IV. State is preserved across consecutive `encrypt` / `decrypt` calls.
#[derive(Clone)]
pub struct MinecraftCipher {
    key: [u8; 16],
    aes: Aes128,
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
            encrypt_iv: state.encrypt_iv,
            decrypt_iv: state.decrypt_iv,
        }
    }

    /// Encrypts `data` in place, advancing the CFB-8 stream state.
    pub fn encrypt(&mut self, data: &mut [u8]) {
        for byte in data {
            let mut block = aes::Block::from(self.encrypt_iv);
            self.aes.encrypt_block(&mut block);
            let cipher_byte = *byte ^ block[0];
            *byte = cipher_byte;
            self.encrypt_iv.copy_within(1..16, 0);
            self.encrypt_iv[15] = cipher_byte;
        }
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
