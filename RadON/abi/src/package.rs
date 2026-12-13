//! Self-contained `*.radon` binary package format.
//!
//! # Wire formats
//!
//! Both versions start with the same magic and the same fixed header, and
//! end with the payload followed by an 8-byte little-endian FNV-1a-64
//! checksum over every preceding byte. The FNV trailer is kept in v2 only
//! as a cheap accidental-corruption check (it is trivially recomputable by
//! an attacker, so it is *not* a security integrity mechanism); v2 security
//! integrity is the stored SHA-256 content digest plus an Ed25519 signature
//! verified by the host/tooling, never by this crate.
//!
//! ## v1 (legacy, [`RadonPackage::encode`])
//!
//! ```text
//! 0..4    magic "RADN"
//! 4..6    format_version u16 LE = 1
//! 6..10   abi_version u32 LE
//! 10..14  target_nodes u32 LE
//! 14..18  capabilities u32 LE
//! 18      payload_kind u8 (0 = Native, 1 = Wasm)
//! ..      id, version, target_os, target_arch:
//!         each u16 LE byte length + UTF-8 bytes
//! ..      payload_len u32 LE
//! ..      payload (payload_len bytes)
//! ..      fnv1a64 u64 LE (over all preceding bytes)
//! ```
//!
//! ## v2 ([`RadonPackage::try_encode_v2`])
//!
//! Same magic and fixed header, `format_version = 2`, `payload_kind` byte
//! semantics unchanged (0 = Native, 1 = Wasm, so v1 values carry over).
//! After `target_arch`, before `payload_len`:
//!
//! ```text
//! ..      signer_key_id: u16 LE byte length + UTF-8 bytes
//!         (0 = no signer; otherwise 1..=64 bytes, see
//!         MAX_SIGNER_KEY_ID_BYTES / validate_signer_key_id)
//! ..      content_sha256: 32 bytes, SHA-256 of the payload only
//! ..      signature_len u16 LE (0 = unsigned, 64 = present; any other
//!         value is rejected on decode)
//! ..      signature: signature_len bytes (an opaque Ed25519 signature
//!         over signing_payload(); exactly 64 bytes when present)
//! ..      payload_len u32 LE
//! ..      payload (payload_len bytes)
//! ..      fnv1a64 u64 LE (over all preceding bytes, as in v1)
//! ```
//!
//! A v2 package with a signature but no `signer_key_id` is rejected on
//! decode/encode: without a key id a verifier cannot select a public key.
//! An unsigned v2 package (`signer_key_id` may be set, `signature` absent)
//! is well-formed; deciding whether unsigned packages may run is host
//! policy, not parsing.
//!
//! # Crypto boundary (what this crate does and does not do)
//!
//! `radon-abi` is linked into wasm guests, so it stays format/parsing only:
//!
//! * It depends on the workspace `sha2` crate solely to compute the payload
//!   SHA-256 digest (`compute_content_sha256` /
//!   [`RadonPackage::computed_content_sha256`]). `sha2` is pure Rust and
//!   wasm-friendly, and is already in the workspace tree.
//! * It does **not** sign or verify Ed25519 and must not gain an
//!   `ed25519-dalek` dependency. Signature bytes are stored opaquely.
//!   Signers/verifiers in RadTools/RadCore (later stages) use dalek there,
//!   keyed by `signer_key_id`.
//! * [`RadonPackage::signing_payload`] returns the canonical bytes a
//!   signer must sign (and a verifier must reconstruct) so both sides agree
//!   byte-for-byte without signing the wire file (whose FNV trailer and
//!   signature field placement would be self-referential).
//!
//! Signing flow for later stages:
//!
//! 1. Build an unsigned package (set `signer_key_id` *before* this step:
//!    it is covered by [`RadonPackage::signing_payload`]).
//! 2. Sign `pkg.signing_payload()` with the private key for that id.
//! 3. Set `pkg.signature = Some(sig)` and encode with `try_encode_v2`.
//!
//! Verification flow for later stages: `decode`, check
//! `pkg.verify_content_sha256()`, look up the public key for
//! `pkg.signer_key_id`, and verify `pkg.signature` over
//! `pkg.signing_payload()`. `decode` itself only parses and checks the FNV
//! trailer; a stored SHA-256 mismatch is reported by
//! `computed_content_sha256()` vs the stored field (and
//! `verify_content_sha256()`), not hidden by `decode`, so hosts can apply
//! their own accept/reject policy and tests can observe the mismatch.

use sha2::{Digest, Sha256};

use crate::RADON_ABI_VERSION;

/// Magic header for `*.radon` package files (`"RADN"`).
pub const RADON_PACKAGE_MAGIC: [u8; 4] = *b"RADN";

/// Legacy v1 `*.radon` container format version.
///
/// Kept at `1` for compatibility: existing code comparing against this
/// constant meant "the v1 format". V2 is
/// [`RADON_PACKAGE_FORMAT_VERSION_V2`].
pub const RADON_PACKAGE_FORMAT_VERSION: u16 = 1;

/// v1 `*.radon` container format version (see module docs).
pub const RADON_PACKAGE_FORMAT_VERSION_V1: u16 = 1;

/// v2 `*.radon` container format version (SHA-256 + optional signature).
pub const RADON_PACKAGE_FORMAT_VERSION_V2: u16 = 2;

/// Format version written by the v2 encoder (`try_encode_v2` and
/// [`RadonPackageBuilder::build`]).
pub const RADON_PACKAGE_CURRENT_FORMAT_VERSION: u16 = RADON_PACKAGE_FORMAT_VERSION_V2;

/// Maximum `signer_key_id` length in bytes (a 64-char hex key fingerprint fits).
pub const MAX_SIGNER_KEY_ID_BYTES: usize = 64;

/// Maximum package `id` length in bytes.
pub const MAX_PACKAGE_ID_BYTES: usize = 64;

/// Length in bytes of an Ed25519 signature stored in a v2 package.
pub const RADON_PACKAGE_SIGNATURE_LEN: usize = 64;

/// Length in bytes of a stored SHA-256 content digest.
pub const RADON_PACKAGE_CONTENT_SHA256_LEN: usize = 32;

/// Domain separator prefix of [`RadonPackage::signing_payload`] bytes.
pub const SIGNING_PAYLOAD_DOMAIN: &[u8] = b"RADONv2\0";

/// Payload kind embedded inside a `*.radon` package.
///
/// The discriminants are the on-wire bytes in both v1 and v2
/// (`Native = 0`, `Wasm = 1`); they must never change.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PayloadKind {
    /// Native shared library (`.so` / `.dll` / `.dylib`); target-specific,
    /// so `target_os`/`target_arch` should be set for native payloads.
    Native = 0,
    /// WebAssembly module (`.wasm`). Default for new packages.
    #[default]
    Wasm = 1,
}

impl PayloadKind {
    /// Maps an on-wire byte back to a kind (`0` = Native, `1` = Wasm).
    #[must_use]
    pub const fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Native),
            1 => Some(Self::Wasm),
            _ => None,
        }
    }
}

/// Self-contained `*.radon` package archive (v1 or v2, see module docs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RadonPackage {
    /// Container format version this package was decoded from, or the
    /// version [`RadonPackageBuilder`] stamps (`1` for v1 / legacy
    /// [`RadonPackage::encode`], `2` for v2). Encoding is explicit via
    /// `encode`/`encode_v1` vs `try_encode_v2` and does not depend on this
    /// field.
    pub format_version: u16,
    /// Target `RADON_ABI_VERSION`.
    pub abi_version: u32,
    /// Supported host node bitflags (`targets::*`).
    pub target_nodes: u32,
    /// Required host capability bitflags.
    pub capabilities: u32,
    /// Embedded payload kind.
    pub payload_kind: PayloadKind,
    /// Plugin identifier. Bounds: 1..=64 bytes, ASCII alphanumerics plus
    /// `-`, `_` (see [`validate_package_id`]); validated on decode and on
    /// v2 encode/builder.
    pub id: String,
    /// Plugin version string.
    pub version: String,
    /// Optional target OS filter (empty = any).
    pub target_os: String,
    /// Optional target arch filter (empty = any).
    pub target_arch: String,
    /// Raw native or WASM payload bytes.
    pub payload: Vec<u8>,
    /// Stored SHA-256 of `payload` (v2 only; v1 packages decode with
    /// `None` — call [`RadonPackage::computed_content_sha256`] to digest a
    /// v1 payload). This is the *stored* value from the wire; compare it
    /// against the computed digest before trusting the payload.
    pub content_sha256: Option<[u8; RADON_PACKAGE_CONTENT_SHA256_LEN]>,
    /// Opaque Ed25519 signature over [`RadonPackage::signing_payload`]
    /// (v2 only, exactly 64 bytes when present; `None` for v1 and for
    /// unsigned v2). This crate never verifies it.
    pub signature: Option<[u8; RADON_PACKAGE_SIGNATURE_LEN]>,
    /// Identifier of the signer key (v2 only; `None` on the wire is an
    /// empty string field). Bounds: 1..=64 bytes, ASCII alphanumerics
    /// plus `-`, `_`, `.`, `:` (see [`validate_signer_key_id`]).
    pub signer_key_id: Option<String>,
}

impl Default for RadonPackage {
    /// A v1-shaped empty package: current ABI version, Wasm payload kind,
    /// no integrity/signature fields. Prefer [`RadonPackage::builder`]
    /// for v2 packages.
    fn default() -> Self {
        Self {
            format_version: RADON_PACKAGE_FORMAT_VERSION_V1,
            abi_version: RADON_ABI_VERSION,
            target_nodes: 0,
            capabilities: 0,
            payload_kind: PayloadKind::default(),
            id: String::new(),
            version: String::new(),
            target_os: String::new(),
            target_arch: String::new(),
            payload: Vec::new(),
            content_sha256: None,
            signature: None,
            signer_key_id: None,
        }
    }
}

/// Computes the SHA-256 content digest stored in v2 packages.
#[must_use]
pub fn compute_content_sha256(payload: &[u8]) -> [u8; RADON_PACKAGE_CONTENT_SHA256_LEN] {
    Sha256::digest(payload).into()
}

/// Validates a `signer_key_id`: 1..=64 bytes of ASCII alphanumerics plus
/// `-`, `_`, `.`, `:` (covers key names like `radbyte-ci-2026` and hex
/// fingerprints, rejects whitespace/control/non-ASCII/path separators).
pub fn validate_signer_key_id(signer_key_id: &str) -> Result<(), &'static str> {
    if signer_key_id.is_empty() || signer_key_id.len() > MAX_SIGNER_KEY_ID_BYTES {
        return Err("invalid .radon signer_key_id length");
    }
    if !signer_key_id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
    {
        return Err("invalid .radon signer_key_id characters");
    }
    Ok(())
}

/// Validates a package `id`: 1..=64 bytes of ASCII alphanumerics plus
/// `-` and `_`. This is the same alphabet the `materialize_payload` file
/// name uses, so path separators (and therefore `..` traversal), dots,
/// whitespace, control characters, and non-ASCII ids are all rejected.
pub fn validate_package_id(id: &str) -> Result<(), &'static str> {
    if id.is_empty() || id.len() > MAX_PACKAGE_ID_BYTES {
        return Err("invalid .radon package id length");
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err("invalid .radon package id characters");
    }
    Ok(())
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn push_str(out: &mut Vec<u8>, s: &str) {
    let len = u16::try_from(s.len()).unwrap_or(u16::MAX);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&s.as_bytes()[..usize::from(len)]);
}

fn read_str<'a>(slice: &mut &'a [u8]) -> Result<&'a str, &'static str> {
    if slice.len() < 2 {
        return Err("truncated string length in .radon package");
    }
    let len = u16::from_le_bytes([slice[0], slice[1]]) as usize;
    *slice = &slice[2..];
    if slice.len() < len {
        return Err("truncated string body in .radon package");
    }
    let s = std::str::from_utf8(&slice[..len]).map_err(|_| "invalid UTF-8 in .radon package")?;
    *slice = &slice[len..];
    Ok(s)
}

/// Shared validation for the v2 encoder and builder: the package id must be
/// safe, every string must fit the u16 length prefix, the signer id must be
/// valid when present, and a signature requires a signer id.
fn validate_v2_fields(pkg: &RadonPackage) -> Result<(), &'static str> {
    validate_package_id(&pkg.id)?;
    for s in [&pkg.id, &pkg.version, &pkg.target_os, &pkg.target_arch] {
        if s.len() > usize::from(u16::MAX) {
            return Err("string too long for .radon v2 package");
        }
    }
    if let Some(signer_key_id) = &pkg.signer_key_id {
        validate_signer_key_id(signer_key_id)?;
    }
    if pkg.signature.is_some() && pkg.signer_key_id.is_none() {
        return Err(".radon signature without signer_key_id");
    }
    if pkg.payload.len() > usize::try_from(u32::MAX).unwrap_or(usize::MAX) {
        return Err(".radon payload too large for v2 package");
    }
    Ok(())
}

/// Builder for v2 [`RadonPackage`]s (later used by RadTools pack/sign).
///
/// Defaults: [`PayloadKind::Wasm`], current ABI version, no target nodes /
/// capabilities / OS / arch filters, empty payload, unsigned. The built
/// package has `format_version = 2` and `content_sha256` computed from the
/// payload; set `signer_key_id` before computing
/// [`RadonPackage::signing_payload`], then set `signature` and encode with
/// [`RadonPackage::try_encode_v2`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RadonPackageBuilder {
    abi_version: u32,
    target_nodes: u32,
    capabilities: u32,
    payload_kind: PayloadKind,
    id: String,
    version: String,
    target_os: String,
    target_arch: String,
    payload: Vec<u8>,
    signature: Option<[u8; RADON_PACKAGE_SIGNATURE_LEN]>,
    signer_key_id: Option<String>,
}

impl RadonPackageBuilder {
    /// Creates a builder for a Wasm (default) package with the given id
    /// and version strings.
    pub fn new(id: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            abi_version: RADON_ABI_VERSION,
            target_nodes: 0,
            capabilities: 0,
            payload_kind: PayloadKind::Wasm,
            id: id.into(),
            version: version.into(),
            target_os: String::new(),
            target_arch: String::new(),
            payload: Vec::new(),
            signature: None,
            signer_key_id: None,
        }
    }

    /// Sets the target `RADON_ABI_VERSION` (default: current).
    #[must_use]
    pub fn abi_version(mut self, abi_version: u32) -> Self {
        self.abi_version = abi_version;
        self
    }

    /// Sets supported host node bitflags (`targets::*`).
    #[must_use]
    pub fn target_nodes(mut self, target_nodes: u32) -> Self {
        self.target_nodes = target_nodes;
        self
    }

    /// Sets required host capability bitflags.
    #[must_use]
    pub fn capabilities(mut self, capabilities: u32) -> Self {
        self.capabilities = capabilities;
        self
    }

    /// Sets the payload kind (default [`PayloadKind::Wasm`]).
    #[must_use]
    pub fn payload_kind(mut self, payload_kind: PayloadKind) -> Self {
        self.payload_kind = payload_kind;
        self
    }

    /// Sets the optional target OS filter (empty = any).
    #[must_use]
    pub fn target_os(mut self, target_os: impl Into<String>) -> Self {
        self.target_os = target_os.into();
        self
    }

    /// Sets the optional target arch filter (empty = any).
    #[must_use]
    pub fn target_arch(mut self, target_arch: impl Into<String>) -> Self {
        self.target_arch = target_arch.into();
        self
    }

    /// Sets the raw payload bytes.
    #[must_use]
    pub fn payload(mut self, payload: impl Into<Vec<u8>>) -> Self {
        self.payload = payload.into();
        self
    }

    /// Sets the signer key id. Must be set before the package's
    /// `signing_payload()` is signed, as the id is covered by the signature.
    #[must_use]
    pub fn signer_key_id(mut self, signer_key_id: impl Into<String>) -> Self {
        self.signer_key_id = Some(signer_key_id.into());
        self
    }

    /// Sets the opaque Ed25519 signature (computed externally over
    /// `signing_payload()`; this crate never signs).
    #[must_use]
    pub fn signature(mut self, signature: [u8; RADON_PACKAGE_SIGNATURE_LEN]) -> Self {
        self.signature = Some(signature);
        self
    }

    /// Validates the fields and builds the package, computing
    /// `content_sha256` from the payload.
    pub fn build(self) -> Result<RadonPackage, &'static str> {
        let pkg = RadonPackage {
            format_version: RADON_PACKAGE_FORMAT_VERSION_V2,
            abi_version: self.abi_version,
            target_nodes: self.target_nodes,
            capabilities: self.capabilities,
            payload_kind: self.payload_kind,
            id: self.id,
            version: self.version,
            target_os: self.target_os,
            target_arch: self.target_arch,
            content_sha256: Some(compute_content_sha256(&self.payload)),
            payload: self.payload,
            signature: self.signature,
            signer_key_id: self.signer_key_id,
        };
        validate_v2_fields(&pkg)?;
        Ok(pkg)
    }
}

impl RadonPackage {
    /// Starts a v2 package builder (see [`RadonPackageBuilder`]).
    pub fn builder(id: impl Into<String>, version: impl Into<String>) -> RadonPackageBuilder {
        RadonPackageBuilder::new(id, version)
    }

    /// Encodes this package as a legacy v1 `*.radon` byte buffer with
    /// trailing FNV-1a checksum. Byte-identical to the historical encoder:
    /// the v2 fields (`content_sha256`, `signature`, `signer_key_id`) are
    /// dropped. Prefer [`RadonPackage::try_encode_v2`] for new packages;
    /// keep using this only for v1 compatibility. Unlike `decode`, this
    /// infallible legacy encoder does not validate the package id; v2
    /// encoding ([`RadonPackage::try_encode_v2`]) and every decoder do.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 + self.payload.len());
        out.extend_from_slice(&RADON_PACKAGE_MAGIC);
        out.extend_from_slice(&RADON_PACKAGE_FORMAT_VERSION_V1.to_le_bytes());
        out.extend_from_slice(&self.abi_version.to_le_bytes());
        out.extend_from_slice(&self.target_nodes.to_le_bytes());
        out.extend_from_slice(&self.capabilities.to_le_bytes());
        out.push(self.payload_kind as u8);
        push_str(&mut out, &self.id);
        push_str(&mut out, &self.version);
        push_str(&mut out, &self.target_os);
        push_str(&mut out, &self.target_arch);
        let payload_len = self.payload.len() as u32;
        out.extend_from_slice(&payload_len.to_le_bytes());
        out.extend_from_slice(&self.payload);
        let checksum = fnv1a_64(&out);
        out.extend_from_slice(&checksum.to_le_bytes());
        out
    }

    /// Explicit alias for the legacy v1 [`RadonPackage::encode`].
    #[must_use]
    pub fn encode_v1(&self) -> Vec<u8> {
        self.encode()
    }

    /// Encodes this package as a v2 `*.radon` byte buffer (see module
    /// docs for the layout). The stored `content_sha256` is recomputed
    /// from `payload` on encode (so a stale/missing stored field cannot
    /// leak into the wire); `signature`/`signer_key_id` are written as-is.
    ///
    /// # Errors
    ///
    /// Returns `Err` if the package id is unsafe (see
    /// [`validate_package_id`]), any string exceeds the u16 length prefix, the
    /// `signer_key_id` is invalid (see [`validate_signer_key_id`]), a
    /// signature is present without a `signer_key_id`, or the payload
    /// exceeds the u32 length prefix.
    pub fn try_encode_v2(&self) -> Result<Vec<u8>, &'static str> {
        validate_v2_fields(self)?;
        let content_sha256 = self.computed_content_sha256();
        let signature_len =
            u16::try_from(self.signature.map_or(0, |_| RADON_PACKAGE_SIGNATURE_LEN))
                .map_err(|_| "invalid .radon signature length")?;
        let mut out = Vec::with_capacity(128 + self.payload.len());
        out.extend_from_slice(&RADON_PACKAGE_MAGIC);
        out.extend_from_slice(&RADON_PACKAGE_FORMAT_VERSION_V2.to_le_bytes());
        out.extend_from_slice(&self.abi_version.to_le_bytes());
        out.extend_from_slice(&self.target_nodes.to_le_bytes());
        out.extend_from_slice(&self.capabilities.to_le_bytes());
        out.push(self.payload_kind as u8);
        push_str(&mut out, &self.id);
        push_str(&mut out, &self.version);
        push_str(&mut out, &self.target_os);
        push_str(&mut out, &self.target_arch);
        push_str(&mut out, self.signer_key_id.as_deref().unwrap_or(""));
        out.extend_from_slice(&content_sha256);
        out.extend_from_slice(&signature_len.to_le_bytes());
        if let Some(signature) = &self.signature {
            out.extend_from_slice(signature);
        }
        let payload_len =
            u32::try_from(self.payload.len()).map_err(|_| ".radon payload too large")?;
        out.extend_from_slice(&payload_len.to_le_bytes());
        out.extend_from_slice(&self.payload);
        let checksum = fnv1a_64(&out);
        out.extend_from_slice(&checksum.to_le_bytes());
        Ok(out)
    }

    /// Encodes this package as v2, panicking if [`RadonPackage::try_encode_v2`]
    /// would fail (invalid package fields). Hosts handling untrusted or
    /// partially-built packages should use `try_encode_v2`.
    #[must_use]
    pub fn encode_v2(&self) -> Vec<u8> {
        self.try_encode_v2()
            .expect("valid .radon v2 package fields")
    }

    /// Decodes and checksum-verifies a `*.radon` package from `bytes`,
    /// auto-detecting the format version from the header: v1 packages
    /// decode with `content_sha256`/`signature`/`signer_key_id = None`
    /// and their original `payload_kind`; v2 packages carry the stored
    /// fields. Only parsing and the FNV trailer are checked here (see
    /// module docs for the host-side SHA-256/signature policy helpers).
    ///
    /// There is intentionally no payload-size cap here, matching v1
    /// (the payload length must exactly match the remaining body);
    /// loaders that execute payloads apply their own caps (e.g. the
    /// 32 MiB wasm file cap in the hosts) before materializing.
    pub fn decode(bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.len() < 4 + 2 + 4 + 4 + 4 + 1 + 4 + 8 {
            return Err("truncated .radon package");
        }
        let (body, tail) = bytes.split_at(bytes.len() - 8);
        let expected_sum = u64::from_le_bytes(tail.try_into().map_err(|_| "bad checksum")?);
        if fnv1a_64(body) != expected_sum {
            return Err("corrupt .radon package checksum");
        }
        if body[..4] != RADON_PACKAGE_MAGIC {
            return Err("invalid .radon magic header");
        }
        let fmt_ver = u16::from_le_bytes([body[4], body[5]]);
        match fmt_ver {
            RADON_PACKAGE_FORMAT_VERSION_V1 => Self::decode_v1(body),
            RADON_PACKAGE_FORMAT_VERSION_V2 => Self::decode_v2(body),
            _ => Err("unsupported .radon package format version"),
        }
    }

    fn decode_v1(body: &[u8]) -> Result<Self, &'static str> {
        let abi_version = u32::from_le_bytes([body[6], body[7], body[8], body[9]]);
        let target_nodes = u32::from_le_bytes([body[10], body[11], body[12], body[13]]);
        let capabilities = u32::from_le_bytes([body[14], body[15], body[16], body[17]]);
        let payload_kind = PayloadKind::from_byte(body[18]).ok_or("unknown .radon payload kind")?;
        let mut rest = &body[19..];
        let id = read_str(&mut rest)?.to_owned();
        validate_package_id(&id)?;
        let version = read_str(&mut rest)?.to_owned();
        let target_os = read_str(&mut rest)?.to_owned();
        let target_arch = read_str(&mut rest)?.to_owned();
        if rest.len() < 4 {
            return Err("truncated .radon payload length");
        }
        let payload_len = u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
        rest = &rest[4..];
        if rest.len() != payload_len {
            return Err("mismatched .radon payload length");
        }
        Ok(Self {
            format_version: RADON_PACKAGE_FORMAT_VERSION_V1,
            abi_version,
            target_nodes,
            capabilities,
            payload_kind,
            id,
            version,
            target_os,
            target_arch,
            payload: rest.to_vec(),
            content_sha256: None,
            signature: None,
            signer_key_id: None,
        })
    }

    fn decode_v2(body: &[u8]) -> Result<Self, &'static str> {
        let abi_version = u32::from_le_bytes([body[6], body[7], body[8], body[9]]);
        let target_nodes = u32::from_le_bytes([body[10], body[11], body[12], body[13]]);
        let capabilities = u32::from_le_bytes([body[14], body[15], body[16], body[17]]);
        let payload_kind = PayloadKind::from_byte(body[18]).ok_or("unknown .radon payload kind")?;
        let mut rest = &body[19..];
        let id = read_str(&mut rest)?.to_owned();
        validate_package_id(&id)?;
        let version = read_str(&mut rest)?.to_owned();
        let target_os = read_str(&mut rest)?.to_owned();
        let target_arch = read_str(&mut rest)?.to_owned();
        let signer_raw = read_str(&mut rest)?;
        let signer_key_id = if signer_raw.is_empty() {
            None
        } else {
            validate_signer_key_id(signer_raw)?;
            Some(signer_raw.to_owned())
        };
        if rest.len() < RADON_PACKAGE_CONTENT_SHA256_LEN + 2 + 4 {
            return Err("truncated .radon v2 integrity fields");
        }
        let mut content_sha256 = [0u8; RADON_PACKAGE_CONTENT_SHA256_LEN];
        content_sha256.copy_from_slice(&rest[..RADON_PACKAGE_CONTENT_SHA256_LEN]);
        rest = &rest[RADON_PACKAGE_CONTENT_SHA256_LEN..];
        let signature_len = u16::from_le_bytes([rest[0], rest[1]]) as usize;
        rest = &rest[2..];
        let signature = match signature_len {
            0 => None,
            RADON_PACKAGE_SIGNATURE_LEN => {
                if rest.len() < RADON_PACKAGE_SIGNATURE_LEN {
                    return Err("truncated .radon signature");
                }
                let mut sig = [0u8; RADON_PACKAGE_SIGNATURE_LEN];
                sig.copy_from_slice(&rest[..RADON_PACKAGE_SIGNATURE_LEN]);
                rest = &rest[RADON_PACKAGE_SIGNATURE_LEN..];
                Some(sig)
            }
            _ => return Err("invalid .radon signature length"),
        };
        if signature.is_some() && signer_key_id.is_none() {
            return Err(".radon signature without signer_key_id");
        }
        if rest.len() < 4 {
            return Err("truncated .radon payload length");
        }
        let payload_len = u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
        rest = &rest[4..];
        if rest.len() != payload_len {
            return Err("mismatched .radon payload length");
        }
        Ok(Self {
            format_version: RADON_PACKAGE_FORMAT_VERSION_V2,
            abi_version,
            target_nodes,
            capabilities,
            payload_kind,
            id,
            version,
            target_os,
            target_arch,
            payload: rest.to_vec(),
            content_sha256: Some(content_sha256),
            signature,
            signer_key_id,
        })
    }

    /// Computes the SHA-256 digest of this package's payload. Compare
    /// against the stored [`RadonPackage::content_sha256`] field (see
    /// [`RadonPackage::verify_content_sha256`]).
    #[must_use]
    pub fn computed_content_sha256(&self) -> [u8; RADON_PACKAGE_CONTENT_SHA256_LEN] {
        compute_content_sha256(&self.payload)
    }

    /// Whether the stored `content_sha256` field is present and equals the
    /// computed payload digest. `false` for v1 packages (no stored field).
    #[must_use]
    pub fn content_sha256_matches(&self) -> bool {
        self.verify_content_sha256().is_ok()
    }

    /// Verifies the stored `content_sha256` field against the computed
    /// payload digest. Hosts must call this (and signature verification,
    /// which stays outside this crate) before materializing/executing a
    /// v2 payload; `decode` deliberately does not reject on mismatch so
    /// the stored value remains observable for policy/tests.
    pub fn verify_content_sha256(&self) -> Result<(), &'static str> {
        match &self.content_sha256 {
            None => Err("missing .radon content_sha256"),
            Some(stored) if stored == &self.computed_content_sha256() => Ok(()),
            Some(_) => Err(".radon content_sha256 mismatch"),
        }
    }

    /// Returns the canonical bytes an Ed25519 signer must sign (and a
    /// verifier must reconstruct) for this package. Layout:
    /// [`SIGNING_PAYLOAD_DOMAIN`], then `format_version = 2` u16 LE,
    /// `abi_version`/`target_nodes`/`capabilities` u32 LE, `payload_kind`
    /// u8, `id`/`version`/`target_os`/`target_arch`/`signer_key_id`
    /// (empty if none) as u16-length-prefixed strings, the *computed*
    /// content SHA-256 (32 bytes), `payload_len` u32 LE, and the payload.
    /// The signature itself, the stored SHA field, and the FNV trailer are
    /// excluded, so tampering with `signature` alone does not change these
    /// bytes — but changing the signer id, metadata, or payload does.
    /// Callers must apply the same validation as `try_encode_v2` (builder
    /// `build` does); oversized strings are truncated by the length prefix.
    #[must_use]
    pub fn signing_payload(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 + self.payload.len());
        out.extend_from_slice(SIGNING_PAYLOAD_DOMAIN);
        out.extend_from_slice(&RADON_PACKAGE_FORMAT_VERSION_V2.to_le_bytes());
        out.extend_from_slice(&self.abi_version.to_le_bytes());
        out.extend_from_slice(&self.target_nodes.to_le_bytes());
        out.extend_from_slice(&self.capabilities.to_le_bytes());
        out.push(self.payload_kind as u8);
        push_str(&mut out, &self.id);
        push_str(&mut out, &self.version);
        push_str(&mut out, &self.target_os);
        push_str(&mut out, &self.target_arch);
        push_str(&mut out, self.signer_key_id.as_deref().unwrap_or(""));
        out.extend_from_slice(&self.computed_content_sha256());
        let payload_len = self.payload.len() as u32;
        out.extend_from_slice(&payload_len.to_le_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    /// Validates that this package is compatible with the host node, capabilities, OS, and arch.
    pub fn check_compatibility(
        &self,
        host_node: u32,
        host_caps: u32,
        host_os: &str,
        host_arch: &str,
    ) -> Result<(), &'static str> {
        if self.abi_version != RADON_ABI_VERSION {
            return Err("incompatible RadON ABI version");
        }
        if (self.target_nodes & host_node) == 0 {
            return Err("RadON package does not target this launcher node");
        }
        if (self.capabilities & host_caps) != self.capabilities {
            return Err("host lacks required RadON capabilities");
        }
        if !self.target_os.is_empty() && self.target_os != host_os {
            return Err("RadON package target_os mismatch");
        }
        if !self.target_arch.is_empty() && self.target_arch != host_arch {
            return Err("RadON package target_arch mismatch");
        }
        Ok(())
    }

    /// Materializes the embedded native or WASM payload into `cache_dir` and returns its path.
    ///
    /// This performs no integrity/signature policy: callers executing the
    /// result must first apply `verify_content_sha256` and external
    /// signature verification (see module docs).
    pub fn materialize_payload(
        &self,
        cache_dir: &std::path::Path,
    ) -> std::io::Result<std::path::PathBuf> {
        std::fs::create_dir_all(cache_dir)?;
        let sanitize = |s: &str| -> String {
            s.chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect()
        };
        let id = sanitize(&self.id);
        let version = sanitize(&self.version);
        let ext = match self.payload_kind {
            PayloadKind::Wasm => "wasm",
            PayloadKind::Native => std::env::consts::DLL_EXTENSION,
        };
        let path = cache_dir.join(format!("{id}-{version}.{ext}"));
        std::fs::write(&path, &self.payload)?;
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::targets;

    /// Fixed fake signature for tests: real Ed25519 signing happens
    /// outside this crate (RadTools/RadCore stages with dalek).
    const FAKE_SIG: [u8; RADON_PACKAGE_SIGNATURE_LEN] = [0xA5; RADON_PACKAGE_SIGNATURE_LEN];

    fn v1_pkg(payload_kind: PayloadKind) -> RadonPackage {
        RadonPackage {
            format_version: RADON_PACKAGE_FORMAT_VERSION_V1,
            abi_version: RADON_ABI_VERSION,
            target_nodes: targets::SERVER | targets::PROXY,
            capabilities: targets::SERVER,
            payload_kind,
            id: "custom-worldgen".into(),
            version: "0.1.0".into(),
            target_os: String::new(),
            target_arch: String::new(),
            payload: b"\0asm\x01\x00\x00\x00".to_vec(),
            content_sha256: None,
            signature: None,
            signer_key_id: None,
        }
    }

    fn signed_v2_pkg(payload_kind: PayloadKind) -> RadonPackage {
        let mut pkg = RadonPackage::builder("custom-worldgen", "0.1.0")
            .target_nodes(targets::SERVER | targets::PROXY)
            .capabilities(targets::SERVER)
            .payload_kind(payload_kind)
            .signer_key_id("radbyte-ci-2026")
            .payload(b"\0asm\x01\x00\x00\x00".to_vec())
            .build()
            .expect("valid unsigned v2 package");
        // Signer (external, dalek in later stages) signs signing_payload();
        // here the signature is a fixed fake, set only after the payload
        // bytes were fixed with the signer id already in place.
        let _to_sign = pkg.signing_payload();
        pkg.signature = Some(FAKE_SIG);
        pkg
    }

    /// Hand-builds raw v2 wire bytes (with a correct FNV trailer) so tests
    /// can exercise decode-side validation the encoder would never emit.
    fn raw_v2_bytes(
        signer_key_id: &str,
        signature_len: u16,
        signature: &[u8],
        payload: &[u8],
    ) -> Vec<u8> {
        raw_v2_bytes_with_id("raw", signer_key_id, signature_len, signature, payload)
    }

    /// [`raw_v2_bytes`] with an explicit package id (for id validation
    /// tests the encoder would reject).
    fn raw_v2_bytes_with_id(
        id: &str,
        signer_key_id: &str,
        signature_len: u16,
        signature: &[u8],
        payload: &[u8],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&RADON_PACKAGE_MAGIC);
        out.extend_from_slice(&RADON_PACKAGE_FORMAT_VERSION_V2.to_le_bytes());
        out.extend_from_slice(&RADON_ABI_VERSION.to_le_bytes());
        out.extend_from_slice(&targets::SERVER.to_le_bytes());
        out.extend_from_slice(&targets::SERVER.to_le_bytes());
        out.push(PayloadKind::Wasm as u8);
        push_str(&mut out, id);
        push_str(&mut out, "0.1.0");
        push_str(&mut out, "");
        push_str(&mut out, "");
        push_str(&mut out, signer_key_id);
        out.extend_from_slice(&compute_content_sha256(payload));
        out.extend_from_slice(&signature_len.to_le_bytes());
        out.extend_from_slice(signature);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        let checksum = fnv1a_64(&out);
        out.extend_from_slice(&checksum.to_le_bytes());
        out
    }

    #[test]
    fn package_id_bounds_and_alphabet_are_enforced() {
        // Exactly 64 bytes is accepted; 65 is not.
        let ok_id = "a".repeat(MAX_PACKAGE_ID_BYTES);
        assert!(validate_package_id(&ok_id).is_ok());
        assert!(
            RadonPackage::builder(ok_id, "1.0.0")
                .payload(vec![1])
                .build()
                .is_ok()
        );
        let long_id = "a".repeat(MAX_PACKAGE_ID_BYTES + 1);
        assert!(validate_package_id(&long_id).is_err());
        assert!(
            RadonPackage::builder(long_id, "1.0.0")
                .payload(vec![1])
                .build()
                .is_err()
        );
        // Empty, traversal, path separators, dots, whitespace and non-ASCII
        // are all rejected.
        for bad in [
            "",
            "../server",
            "..",
            "a/b",
            "a\\b",
            "a.b",
            "has space",
            "ключ",
            "tab\tid",
        ] {
            assert!(validate_package_id(bad).is_err(), "{bad:?}");
            assert!(
                RadonPackage::builder(bad, "1.0.0")
                    .payload(vec![1])
                    .build()
                    .is_err(),
                "{bad:?}"
            );
        }
        // Plain alphanumerics, '-' and '_' are the whole allowed alphabet.
        for good in ["a", "custom-worldgen", "Radon_1", "A0-_z"] {
            assert!(validate_package_id(good).is_ok(), "{good:?}");
        }
    }

    #[test]
    fn unsafe_package_id_is_rejected_on_decode_and_encode() {
        // v1 decode: the infallible legacy encoder can write an unsafe id,
        // but the decoder rejects it.
        let mut v1 = v1_pkg(PayloadKind::Wasm);
        v1.id = "../server".into();
        assert_eq!(
            RadonPackage::decode(&v1.encode()),
            Err("invalid .radon package id characters")
        );

        // v2 decode: raw wire bytes with a traversal id and correct FNV.
        let raw = raw_v2_bytes_with_id("../server", "signer-1", 0, &[], b"payload");
        assert!(RadonPackage::decode(&raw).is_err());
        // ...while the same bytes with a safe id decode.
        let raw = raw_v2_bytes_with_id("server", "signer-1", 0, &[], b"payload");
        assert_eq!(
            RadonPackage::decode(&raw).expect("safe id decodes").id,
            "server"
        );

        // v2 encode: both the builder and try_encode_v2 reject it.
        let mut pkg = v1_pkg(PayloadKind::Wasm);
        pkg.format_version = RADON_PACKAGE_FORMAT_VERSION_V2;
        pkg.id = "../server".into();
        assert!(pkg.try_encode_v2().is_err());
        pkg.id = "server".into();
        assert!(pkg.try_encode_v2().is_ok());
    }

    #[test]
    fn radon_package_roundtrip_and_checksum_validation() {
        let pkg = v1_pkg(PayloadKind::Wasm);
        let encoded = pkg.encode();
        assert_eq!(encoded, pkg.encode_v1());
        assert_eq!(
            u16::from_le_bytes([encoded[4], encoded[5]]),
            RADON_PACKAGE_FORMAT_VERSION_V1
        );
        let decoded = RadonPackage::decode(&encoded).expect("valid package");
        assert_eq!(decoded, pkg);
        assert!(
            decoded
                .check_compatibility(targets::SERVER, targets::SERVER, "linux", "x86_64")
                .is_ok()
        );
        assert!(
            decoded
                .check_compatibility(targets::LIMBO, targets::LIMBO, "linux", "x86_64")
                .is_err()
        );

        let mut corrupt = encoded.clone();
        corrupt[0] = b'X';
        assert!(RadonPackage::decode(&corrupt).is_err());
        // Flipping a payload byte is caught by the FNV trailer on decode.
        let mut tampered = encoded;
        let last_payload = tampered.len() - 9;
        tampered[last_payload] ^= 0xFF;
        assert!(RadonPackage::decode(&tampered).is_err());
    }

    #[test]
    fn v1_fixture_still_decodes_both_payload_kinds() {
        for kind in [PayloadKind::Wasm, PayloadKind::Native] {
            let pkg = v1_pkg(kind);
            let decoded = RadonPackage::decode(&pkg.encode()).expect("v1 must decode");
            assert_eq!(decoded.format_version, RADON_PACKAGE_FORMAT_VERSION_V1);
            assert_eq!(decoded.payload_kind, kind);
            assert_eq!(decoded.content_sha256, None);
            assert_eq!(decoded.signature, None);
            assert_eq!(decoded.signer_key_id, None);
            assert!(!decoded.content_sha256_matches());
            assert!(decoded.verify_content_sha256().is_err());
            // The digest helper still works on a v1 payload.
            assert_eq!(
                decoded.computed_content_sha256(),
                compute_content_sha256(&decoded.payload)
            );
        }
    }

    #[test]
    fn v2_roundtrip_wasm_and_native() {
        for kind in [PayloadKind::Wasm, PayloadKind::Native] {
            let pkg = signed_v2_pkg(kind);
            let encoded = pkg.try_encode_v2().expect("valid v2 package encodes");
            assert_eq!(encoded, pkg.encode_v2());
            assert_eq!(
                u16::from_le_bytes([encoded[4], encoded[5]]),
                RADON_PACKAGE_FORMAT_VERSION_V2
            );
            let decoded = RadonPackage::decode(&encoded).expect("valid v2 package");
            assert_eq!(decoded, pkg);
            assert_eq!(decoded.format_version, RADON_PACKAGE_FORMAT_VERSION_V2);
            assert_eq!(decoded.payload_kind, kind);
            assert_eq!(decoded.content_sha256, Some(pkg.computed_content_sha256()));
            assert_eq!(decoded.signature, Some(FAKE_SIG));
            assert_eq!(decoded.signer_key_id.as_deref(), Some("radbyte-ci-2026"));
            assert!(decoded.content_sha256_matches());
            assert!(decoded.verify_content_sha256().is_ok());
        }
    }

    #[test]
    fn v2_encode_recomputes_stored_sha() {
        let mut pkg = v1_pkg(PayloadKind::Wasm);
        pkg.format_version = RADON_PACKAGE_FORMAT_VERSION_V2;
        pkg.signer_key_id = Some("radbyte-ci-2026".into());
        pkg.signature = Some(FAKE_SIG);
        assert_eq!(pkg.content_sha256, None);
        let decoded =
            RadonPackage::decode(&pkg.try_encode_v2().expect("encodes")).expect("decodes");
        assert_eq!(
            decoded.content_sha256,
            Some(compute_content_sha256(&pkg.payload))
        );
    }

    #[test]
    fn v2_unsigned_and_default_kind() {
        // Builder defaults to Wasm; unsigned v2 (no signature) is well-formed.
        let pkg = RadonPackage::builder("demo", "1.0.0")
            .target_nodes(targets::SERVER)
            .payload(vec![1, 2, 3])
            .build()
            .expect("builds");
        assert_eq!(pkg.payload_kind, PayloadKind::Wasm);
        assert_eq!(pkg.signature, None);
        assert_eq!(pkg.signer_key_id, None);
        let decoded =
            RadonPackage::decode(&pkg.try_encode_v2().expect("encodes")).expect("decodes");
        assert_eq!(decoded, pkg);
    }

    #[test]
    fn tampered_payload_sha_mismatch_is_detectable() {
        let mut decoded =
            RadonPackage::decode(&signed_v2_pkg(PayloadKind::Wasm).try_encode_v2().unwrap())
                .expect("decodes");
        assert!(decoded.content_sha256_matches());
        decoded.payload[0] ^= 0xFF;
        assert_ne!(
            decoded.computed_content_sha256(),
            decoded.content_sha256.unwrap()
        );
        assert!(!decoded.content_sha256_matches());
        assert!(decoded.verify_content_sha256().is_err());
    }

    #[test]
    fn tampered_signature_parses_but_signing_payload_is_unchanged() {
        // Abi stores the signature opaquely: a tampered signature field
        // still parses, and only an external verifier (later stage) would
        // reject it. The bytes it signed must not depend on the signature.
        let pkg = signed_v2_pkg(PayloadKind::Wasm);
        let original_signing_payload = pkg.signing_payload();
        let mut decoded = RadonPackage::decode(&pkg.try_encode_v2().unwrap()).expect("decodes");
        decoded.signature = Some([0x5A; RADON_PACKAGE_SIGNATURE_LEN]);
        assert_eq!(decoded.signature, Some([0x5A; RADON_PACKAGE_SIGNATURE_LEN]));
        assert_eq!(decoded.signing_payload(), original_signing_payload);
        // ...but signer id and metadata ARE covered by the signature.
        let mut different_signer = decoded.clone();
        different_signer.signer_key_id = Some("someone-else".into());
        assert_ne!(different_signer.signing_payload(), original_signing_payload);
        let mut different_caps = decoded.clone();
        different_caps.capabilities = targets::PROXY;
        assert_ne!(different_caps.signing_payload(), original_signing_payload);
    }

    #[test]
    fn truncated_v2_is_err() {
        let encoded = signed_v2_pkg(PayloadKind::Wasm)
            .try_encode_v2()
            .expect("encodes");
        assert!(RadonPackage::decode(&[]).is_err());
        assert!(RadonPackage::decode(&encoded[..1]).is_err());
        assert!(RadonPackage::decode(&encoded[..encoded.len() / 2]).is_err());
        assert!(RadonPackage::decode(&encoded[..encoded.len() - 1]).is_err());
        assert!(RadonPackage::decode(&encoded[..encoded.len() - 8]).is_err());
    }

    #[test]
    fn signer_key_id_bounds_are_enforced() {
        // Exactly 64 bytes is accepted; 65 is not.
        let ok_id = "a".repeat(MAX_SIGNER_KEY_ID_BYTES);
        assert!(validate_signer_key_id(&ok_id).is_ok());
        assert!(
            RadonPackage::builder("demo", "1.0.0")
                .signer_key_id(ok_id)
                .build()
                .is_ok()
        );
        let long_id = "a".repeat(MAX_SIGNER_KEY_ID_BYTES + 1);
        assert!(validate_signer_key_id(&long_id).is_err());
        assert!(
            RadonPackage::builder("demo", "1.0.0")
                .signer_key_id(long_id)
                .build()
                .is_err()
        );
        // Empty, whitespace, path separators and non-ASCII are rejected.
        for bad in ["", "has space", "a/b", "a\\b", "ключ", "tab\tkey"] {
            assert!(validate_signer_key_id(bad).is_err(), "{bad:?}");
            assert!(
                RadonPackage::builder("demo", "1.0.0")
                    .signer_key_id(bad)
                    .build()
                    .is_err(),
                "{bad:?}"
            );
        }
        // Allowed alphabet: alphanumerics and - _ . :
        assert!(validate_signer_key_id("RadByte.CI-2026_key:1").is_ok());
        // A signature without a signer id cannot be built or encoded.
        assert!(
            RadonPackage::builder("demo", "1.0.0")
                .signature(FAKE_SIG)
                .build()
                .is_err()
        );
        let mut pkg = signed_v2_pkg(PayloadKind::Wasm);
        pkg.signer_key_id = None;
        assert!(pkg.try_encode_v2().is_err());
        // Wire-level: oversized signer id is rejected on decode.
        let raw = raw_v2_bytes(&"a".repeat(MAX_SIGNER_KEY_ID_BYTES + 1), 0, &[], b"payload");
        assert!(RadonPackage::decode(&raw).is_err());
    }

    #[test]
    fn v2_decode_rejects_bad_signature_lengths() {
        // signature_len other than 0 or 64 is rejected on decode...
        let raw = raw_v2_bytes("signer-1", 63, &[0xA5; 63], b"payload");
        assert!(RadonPackage::decode(&raw).is_err());
        // ...as is a 64-byte signature with no signer_key_id...
        let raw = raw_v2_bytes("", 64, &FAKE_SIG, b"payload");
        assert!(RadonPackage::decode(&raw).is_err());
        // ...while a raw unsigned v2 package and a raw signed one decode.
        let raw = raw_v2_bytes("signer-1", 0, &[], b"payload");
        let decoded = RadonPackage::decode(&raw).expect("unsigned raw decodes");
        assert_eq!(decoded.signature, None);
        assert!(decoded.verify_content_sha256().is_ok());
        let raw = raw_v2_bytes("signer-1", 64, &FAKE_SIG, b"payload");
        let decoded = RadonPackage::decode(&raw).expect("signed raw decodes");
        assert_eq!(decoded.signature, Some(FAKE_SIG));
    }
}
