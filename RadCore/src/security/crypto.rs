//! Minecraft stream encryption (`AES-128-CFB8`) and offline UUID helpers.

use aes::Aes128;
use aes::cipher::{BlockCipherEncrypt, KeyInit};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use uuid::Uuid;

/// Serializable snapshot of [`MinecraftCipher`] for zero-disconnect binary upgrades.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MinecraftCipherState {
    /// 16-byte AES-128 encryption key (the shared secret in the legacy
    /// single-secret cipher; the `a_to_b` stream key in the 26.4+ cipher).
    pub key: [u8; 16],
    /// 16-byte AES-128 decryption key (`b_to_a` stream key in 26.4+).
    /// `None` in snapshots written before directional ciphers existed:
    /// decryption then uses `key`, matching the legacy cipher exactly.
    #[serde(default)]
    pub decrypt_key: Option<[u8; 16]>,
    /// 16-byte CFB-8 encryptor feedback shift register.
    pub encrypt_iv: [u8; 16],
    /// 16-byte CFB-8 decryptor feedback shift register.
    pub decrypt_iv: [u8; 16],
}

impl core::fmt::Debug for MinecraftCipherState {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("MinecraftCipherState")
            .field("key", &"[REDACTED]")
            .field("decrypt_key", &"[REDACTED]")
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
    encrypt_key: [u8; 16],
    decrypt_key: [u8; 16],
    encrypt_aes: Aes128,
    decrypt_aes: Aes128,
    /// AES-128 encryption round keys (`round_keys[r]` for rounds 0..=10) for
    /// the encryption direction, derived once for the x86_64 AES-NI fast path.
    encrypt_round_keys: [[u8; 16]; 11],
    decrypt_round_keys: [[u8; 16]; 11],
    encrypt_iv: [u8; 16],
    decrypt_iv: [u8; 16],
}

impl MinecraftCipher {
    /// Creates a new [`MinecraftCipher`] from the 16-byte `shared_secret`.
    #[must_use]
    pub fn new(shared_secret: &[u8; 16]) -> Self {
        Self::from_snapshot(MinecraftCipherState {
            key: *shared_secret,
            decrypt_key: None,
            encrypt_iv: *shared_secret,
            decrypt_iv: *shared_secret,
        })
    }

    /// Creates a directional cipher: independent encryption/decryption keys
    /// and IVs, as used by the 26.4+ (`778`/`779`) X25519 login flow where
    /// each direction has its own HKDF-derived stream key and IV.
    #[must_use]
    pub fn new_directional(
        encrypt_key: &[u8; 16],
        encrypt_iv: &[u8; 16],
        decrypt_key: &[u8; 16],
        decrypt_iv: &[u8; 16],
    ) -> Self {
        Self {
            encrypt_key: *encrypt_key,
            decrypt_key: *decrypt_key,
            encrypt_aes: Aes128::new_from_slice(encrypt_key)
                .expect("16-byte AES-128 key is always valid"),
            decrypt_aes: Aes128::new_from_slice(decrypt_key)
                .expect("16-byte AES-128 key is always valid"),
            encrypt_round_keys: aes128_round_keys(encrypt_key),
            decrypt_round_keys: aes128_round_keys(decrypt_key),
            encrypt_iv: *encrypt_iv,
            decrypt_iv: *decrypt_iv,
        }
    }

    /// Captures the exact AES-128-CFB8 keys and 16-byte feedback registers.
    #[must_use]
    pub fn snapshot(&self) -> MinecraftCipherState {
        MinecraftCipherState {
            key: self.encrypt_key,
            decrypt_key: Some(self.decrypt_key),
            encrypt_iv: self.encrypt_iv,
            decrypt_iv: self.decrypt_iv,
        }
    }

    /// Restores a [`MinecraftCipher`] from a previously captured [`MinecraftCipherState`].
    #[must_use]
    pub fn from_snapshot(state: MinecraftCipherState) -> Self {
        let decrypt_key = state.decrypt_key.unwrap_or(state.key);
        Self::new_directional(
            &state.key,
            &state.encrypt_iv,
            &decrypt_key,
            &state.decrypt_iv,
        )
    }

    /// Encrypts `data` in place, advancing the CFB-8 stream state.
    pub fn encrypt(&mut self, data: &mut [u8]) {
        #[cfg(target_arch = "x86_64")]
        {
            if std::is_x86_feature_detected!("aes") && std::is_x86_feature_detected!("sse2") {
                // SAFETY: AES-NI and SSE2 support was detected at runtime.
                unsafe { encrypt_aesni(&self.encrypt_round_keys, &mut self.encrypt_iv, data) };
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
            self.encrypt_aes.encrypt_block(&mut block);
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

            self.decrypt_aes.encrypt_blocks(&mut blocks);
            for (j, byte) in chunk.iter_mut().enumerate() {
                *byte ^= blocks[j][0];
            }
            self.decrypt_iv = c;
        }

        for byte in remainder {
            let cipher_byte = *byte;
            let mut block = aes::Block::from(self.decrypt_iv);
            self.decrypt_aes.encrypt_block(&mut block);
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
            core::ptr::write_volatile(&mut self.encrypt_key, [0u8; 16]);
            core::ptr::write_volatile(&mut self.decrypt_key, [0u8; 16]);
            core::ptr::write_volatile(&mut self.encrypt_round_keys, [[0u8; 16]; 11]);
            core::ptr::write_volatile(&mut self.decrypt_round_keys, [[0u8; 16]; 11]);
            core::ptr::write_volatile(&mut self.encrypt_iv, [0u8; 16]);
            core::ptr::write_volatile(&mut self.decrypt_iv, [0u8; 16]);
        }
    }
}

/// X.509 SubjectPublicKeyInfo prefix for an X25519 key (OID 1.3.101.110
/// inside a SEQUENCE, then a BIT STRING header with 0 unused bits).
const X25519_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2A, 0x30, 0x05, 0x06, 0x03, 0x2B, 0x65, 0x6E, 0x03, 0x21, 0x00,
];

/// Encodes a raw 32-byte X25519 public key as SubjectPublicKeyInfo DER,
/// the wire format of the 26.4+ `key` login packets.
#[must_use]
pub fn x25519_public_key_der(raw: &[u8; 32]) -> [u8; 44] {
    let mut der = [0u8; 44];
    der[..12].copy_from_slice(&X25519_SPKI_PREFIX);
    der[12..].copy_from_slice(raw);
    der
}

/// Extracts the raw 32-byte key from an X25519 SubjectPublicKeyInfo DER
/// blob. Returns `None` for anything that is not exactly the 44-byte form.
#[must_use]
pub fn x25519_public_key_raw(der: &[u8]) -> Option<[u8; 32]> {
    let raw: &[u8; 32] = der.strip_prefix(&X25519_SPKI_PREFIX[..])?.try_into().ok()?;
    Some(*raw)
}

/// Derives the X25519 public-key DER for a raw 32-byte private key.
#[must_use]
pub fn x25519_public_key_der_from_private(private_raw: &[u8; 32]) -> [u8; 44] {
    let secret = x25519_dalek::StaticSecret::from(*private_raw);
    let mut basepoint = [0u8; 32];
    basepoint[0] = 9;
    let public = secret.diffie_hellman(&x25519_dalek::PublicKey::from(basepoint));
    x25519_public_key_der(public.as_bytes())
}

/// Computes the raw X25519 shared secret between `private_raw` and the
/// peer's DER-encoded public key. Returns `None` for malformed keys and
/// non-contributory (weak) peer keys.
#[must_use]
pub fn x25519_shared_secret(private_raw: &[u8; 32], peer_public_der: &[u8]) -> Option<[u8; 32]> {
    let peer_raw = x25519_public_key_raw(peer_public_der)?;
    let secret = x25519_dalek::StaticSecret::from(*private_raw);
    let shared = secret.diffie_hellman(&x25519_dalek::PublicKey::from(peer_raw));
    if shared.was_contributory() {
        Some(*shared.as_bytes())
    } else {
        None
    }
}

fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    let mut mac = <Hmac<Sha256>>::new_from_slice(key).expect("HMAC accepts any key length");
    for part in parts {
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

fn hkdf_sha256(ikm: &[u8], salt: &[u8], info: &[u8], out_len: usize) -> Vec<u8> {
    let prk = hmac_sha256(salt, &[ikm]);
    let mut out = Vec::with_capacity(out_len);
    let mut previous: Vec<u8> = Vec::new();
    let mut counter = 1u8;
    while out.len() < out_len {
        let block = hmac_sha256(&prk, &[&previous, info, &[counter]]);
        out.extend_from_slice(&block);
        previous = block.to_vec();
        counter += 1;
    }
    out.truncate(out_len);
    out
}

/// `java.util.Random` (48-bit LCG) reimplementation, needed to reproduce
/// the IV generation of the 26.4+ session crypto.
struct JavaRandom {
    seed: u64,
}

impl JavaRandom {
    fn new(seed: i64) -> Self {
        Self {
            seed: (seed as u64 ^ 0x5DEE_CE66D) & ((1u64 << 48) - 1),
        }
    }

    fn next(&mut self, bits: u32) -> u32 {
        self.seed = (self.seed.wrapping_mul(0x5DEE_CE66D).wrapping_add(0xB)) & ((1u64 << 48) - 1);
        (self.seed >> (48 - bits)) as u32
    }

    fn next_bytes_16(&mut self) -> [u8; 16] {
        let mut out = [0u8; 16];
        let mut i = 0;
        while i < out.len() {
            let mut rnd = self.next(32);
            let n = (out.len() - i).min(4);
            for _ in 0..n {
                out[i] = (rnd & 0xFF) as u8;
                rnd >>= 8;
                i += 1;
            }
        }
        out
    }
}

/// `java.util.Arrays.hashCode(byte[])`: `result = 31 * result + byte`
/// (sign-extended) starting from 1.
fn java_arrays_hash_code(bytes: &[u8]) -> i32 {
    let mut result: i32 = 1;
    for &b in bytes {
        result = result.wrapping_mul(31).wrapping_add(i32::from(b as i8));
    }
    result
}

/// Session keys derived by the 26.4+ (`778`/`779`) X25519 login flow.
/// Mirrors vanilla `SessionKeys` + `StreamCryptoUtils.IVGenerator`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionKeys264 {
    /// Server-to-client AES-128 stream key (`a_to_b`).
    pub stream_a_to_b: [u8; 16],
    /// Client-to-server AES-128 stream key (`b_to_a`).
    pub stream_b_to_a: [u8; 16],
    /// IV for the server-to-client stream.
    pub iv_server_to_client: [u8; 16],
    /// IV for the client-to-server stream.
    pub iv_client_to_server: [u8; 16],
    /// HMAC key for the Mojang authentication digest.
    pub auth_key: [u8; 32],
    /// HMAC key for the integrity digest.
    pub integrity_key: [u8; 32],
    /// Integrity digest the peer must prove knowledge of (32-byte signature).
    pub integrity_digest: [u8; 32],
    /// Base32-hex authentication digest sent to Mojang `hasJoined` as serverId.
    pub auth_digest: String,
}

/// Derives 26.4+ session keys from an X25519 shared secret. `server_*` is
/// side A and `client_*` is side B in vanilla terms; the names feed the
/// HKDF info strings exactly as vanilla builds them.
#[must_use]
#[allow(clippy::too_many_arguments)] // mirrors vanilla's positional SessionKeyExchange inputs
pub fn derive_session_keys_264(
    shared_secret: &[u8; 32],
    salt: i64,
    protocol_version: i32,
    authentication_requested: bool,
    server_name: &str,
    server_public_der: &[u8],
    client_name: &str,
    client_public_der: &[u8],
) -> SessionKeys264 {
    // HKDF salt: session salt followed by vanilla's static 24-byte salt
    // (three big-endian longs added via two `addSalt` calls, which concatenate).
    let mut hkdf_salt = Vec::with_capacity(32);
    hkdf_salt.extend_from_slice(&salt.to_be_bytes());
    for constant in [
        3195254534265565831i64,
        8302438179253405948i64,
        6794457759077931664i64,
    ] {
        hkdf_salt.extend_from_slice(&constant.to_be_bytes());
    }
    let connection_params = format!("a={server_name};b={client_name};protocol={protocol_version}");
    let auth_params = format!("a={server_name};b={client_name}");
    let expand = |info: String, len: usize| -> Vec<u8> {
        hkdf_sha256(shared_secret, &hkdf_salt, info.as_bytes(), len)
    };
    let stream_a_to_b: [u8; 16] = expand(format!("a_to_b;{connection_params}"), 16)
        .try_into()
        .expect("16-byte expand");
    let stream_b_to_a: [u8; 16] = expand(format!("b_to_a;{connection_params}"), 16)
        .try_into()
        .expect("16-byte expand");
    let auth_key: [u8; 32] = expand(format!("authenticate;{auth_params}"), 32)
        .try_into()
        .expect("32-byte expand");
    let integrity_key: [u8; 32] = expand(format!("verify;{auth_params}"), 32)
        .try_into()
        .expect("32-byte expand");

    let integrity_digest = hmac_sha256(
        &integrity_key,
        &[
            &protocol_version.to_be_bytes(),
            b"+",
            &salt.to_be_bytes(),
            b"+",
            &[if authentication_requested { 1 } else { 2 }],
            b"+",
            server_name.as_bytes(),
            b"+",
            server_public_der,
            b"+",
            client_name.as_bytes(),
            b"+",
            client_public_der,
        ],
    );

    let auth_mac = hmac_sha256(&auth_key, &[server_public_der, b"+", client_public_der]);
    let auth_digest = base32_hex_encode(&auth_mac[..25]);

    let mut random = JavaRandom::new(i64::from(java_arrays_hash_code(&integrity_digest)));
    let iv_server_to_client = random.next_bytes_16();
    let iv_client_to_server = random.next_bytes_16();

    SessionKeys264 {
        stream_a_to_b,
        stream_b_to_a,
        iv_server_to_client,
        iv_client_to_server,
        auth_key,
        integrity_key,
        integrity_digest,
        auth_digest,
    }
}

/// RFC 4648 base32hex encoding (alphabet `0-9A-V`), no padding. 25 input
/// bytes encode to exactly 40 characters.
fn base32_hex_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHIJKLMNOPQRSTUV";
    let mut out = String::with_capacity(data.len() * 8 / 5);
    for chunk in data.chunks(5) {
        let mut bits: u64 = 0;
        for &b in chunk {
            bits = (bits << 8) | u64::from(b);
        }
        let total_bits = chunk.len() * 8;
        let chars = total_bits.div_ceil(5);
        // Left-align the chunk bits in the emitted 5-bit groups.
        let padded = bits << (chars * 5 - total_bits);
        for i in (0..chars).rev() {
            let idx = ((padded >> (i * 5)) & 31) as usize;
            out.push(ALPHABET[idx] as char);
        }
    }
    out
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
                dec_ref.decrypt(core::slice::from_mut(b));
            }

            assert_eq!(fast_out, plain, "mismatch with plaintext at len={len}");
            assert_eq!(fast_out, ref_out, "mismatch with reference at len={len}");
        }
    }

    #[test]
    fn aes_cfb8_encrypt_matches_reference_on_all_paths() {
        use cfb8::Encryptor;
        #[cfg(target_arch = "x86_64")]
        use cfb8::cipher::IvState;
        use cfb8::cipher::KeyIvInit;
        // Only the x86_64 AES-NI branch below reads the reference IV state.

        let secret = [0x5A_u8; 16];
        for len in [0_usize, 1, 15, 16, 17, 1024, 65536] {
            let plain: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_mul(37)).collect();

            let mut expected = plain.clone();
            let mut reference = Encryptor::<Aes128>::new_from_slices(&secret, &secret).unwrap();
            for byte in &mut expected {
                reference.encrypt(core::slice::from_mut(byte));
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
                unsafe { encrypt_aesni(&cipher.encrypt_round_keys, &mut iv, &mut accelerated) };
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
            decrypt_key: Some([0xCD; 16]),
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

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len() / 2)
            .map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn x25519_and_session264_match_vanilla_jca_vectors() {
        // Vectors produced by the JDK 25 JCA APIs (KeyAgreement "XDH",
        // KDF "HKDF-SHA256", Mac "HmacSHA256", java.util.Random) following
        // vanilla 26.4.1 `SessionKeyExchange.createSessionKeys`.
        let server_priv: [u8; 32] =
            unhex("0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20")
                .try_into()
                .unwrap();
        let server_pub_der = x25519_public_key_der_from_private(&server_priv);
        assert_eq!(
            server_pub_der.as_slice(),
            unhex("302a300506032b656e03210007a37cbc142093c8b755dc1b10e86cb426374ad16aa853ed0bdfc0b2b86d1c7c").as_slice()
        );
        let client_pub_der = unhex(
            "302a300506032b656e0321005869aff450549732cbaaed5e5df9b30a6da31cb0e5742bad5ad4a1a768f1a67b",
        );
        let shared = x25519_shared_secret(&server_priv, &client_pub_der).expect("valid keys");
        assert_eq!(
            shared.as_slice(),
            unhex("a84dc7c3c8f058b1b2dc4cd1e9b5dc0a7987f88b6a9564cde3391fc421159e77").as_slice()
        );
        // Weak peer keys are rejected, never panicking on untrusted input.
        assert!(x25519_shared_secret(&server_priv, &x25519_public_key_der(&[0u8; 32])).is_none());
        assert!(x25519_shared_secret(&server_priv, b"garbage").is_none());

        let keys = derive_session_keys_264(
            &shared,
            0x0102030405060708,
            779,
            true,
            "server",
            &server_pub_der,
            "AnarchByte",
            &client_pub_der,
        );
        assert_eq!(
            keys.stream_a_to_b.as_slice(),
            unhex("3ca4ebf4c256c3e5f364d758db9f5edf").as_slice()
        );
        assert_eq!(
            keys.stream_b_to_a.as_slice(),
            unhex("32a1a3a95d55f738a671ebfe31252ccd").as_slice()
        );
        assert_eq!(
            keys.auth_key.as_slice(),
            unhex("22d2bf097b469cea716675879b20950ea55258cc4e20f5744e04eb077de58a05").as_slice()
        );
        assert_eq!(
            keys.integrity_key.as_slice(),
            unhex("b6aef10ef137303680d43b7fe0b112e72b60baf938c65af8350174073f79f23c").as_slice()
        );
        assert_eq!(
            keys.integrity_digest.as_slice(),
            unhex("de19cad17d0baeca81a4105a9a9b3bbdd2f00186dd4888ed9a6db5f7b0f71b77").as_slice()
        );
        assert_eq!(keys.auth_digest, "CTITUFTV7RAOAM32MPLJ36ACCQNANKINH2G4TMA5");
        assert_eq!(
            keys.iv_server_to_client.as_slice(),
            unhex("5341c71f4f4845f4dd4f440b2e43d0c1").as_slice()
        );
        assert_eq!(
            keys.iv_client_to_server.as_slice(),
            unhex("67ac5e144d1697babe3b4c156e2211cf").as_slice()
        );
    }

    #[test]
    fn directional_cipher_roundtrips_and_snapshot_compat() {
        let enc_key = [0x11u8; 16];
        let dec_key = [0x22u8; 16];
        let enc_iv = [0x33u8; 16];
        let dec_iv = [0x44u8; 16];
        let mut server = MinecraftCipher::new_directional(&enc_key, &enc_iv, &dec_key, &dec_iv);
        // Client mirrors with swapped directions.
        let mut client = MinecraftCipher::new_directional(&dec_key, &dec_iv, &enc_key, &enc_iv);
        let mut msg = b"hello directional world".to_vec();
        client.encrypt(&mut msg);
        server.decrypt(&mut msg);
        assert_eq!(msg, b"hello directional world");
        let mut reply = b"reply bytes here".to_vec();
        server.encrypt(&mut reply);
        client.decrypt(&mut reply);
        assert_eq!(reply, b"reply bytes here");

        // Snapshot round-trips directional keys.
        let mut a = MinecraftCipher::new_directional(&enc_key, &enc_iv, &dec_key, &dec_iv);
        let mut wire = b"state check".to_vec();
        a.encrypt(&mut wire);
        let restored = MinecraftCipher::from_snapshot(a.snapshot());
        assert_eq!(restored.snapshot(), a.snapshot());
        // Legacy snapshot without decrypt_key behaves like `new`.
        let legacy = MinecraftCipherState {
            key: enc_key,
            decrypt_key: None,
            encrypt_iv: enc_iv,
            decrypt_iv: enc_iv,
        };
        assert_eq!(
            MinecraftCipher::from_snapshot(legacy)
                .snapshot()
                .decrypt_key,
            Some(enc_key)
        );
    }
}
