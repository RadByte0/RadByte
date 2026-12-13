//! `keygen` / `pack` / `sign` / `verify` subcommands for `.radon` packages.
//!
//! These commands are the operator-facing side of the v2 package format
//! (`radon_abi::package`): packages are built, signed with an Ed25519
//! private key (64 hex chars = the 32-byte seed), and verified against
//! trusted `(signer_key_id, public_key)` pairs — the same format the
//! server config accepts as `trusted_radon_keys = ["<id>:<pubkey-hex>"]`.
//! The private key itself never leaves this process; `radon-abi` stays
//! crypto-free and only stores the signature bytes.
//!
//! Unsigned packages are supported for local experimentation: `pack`
//! without a key writes an unsigned v2 package and warns loudly, and
//! `verify` without `--trusted-key` reports the signature as UNVERIFIED
//! (a signature's mere presence proves nothing without a trust anchor).

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use ed25519_dalek::{Signer, SigningKey};
use radon_abi::package::{
    PayloadKind, RadonPackage, validate_signer_key_id,
};

/// Maximum payload size accepted by `pack` (mirrors the hosts' 32 MiB
/// `.wasm` file cap).
const MAX_PAYLOAD_BYTES: u64 = 32 * 1024 * 1024;
/// Maximum `.radon` file size read by `sign`/`verify`: the payload cap
/// plus headroom for the v2 header/integrity fields.
const MAX_PACKAGE_BYTES: u64 = MAX_PAYLOAD_BYTES + 1024 * 1024;

fn to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0F)] as char);
    }
    out
}

/// Parses exactly 64 hex characters (32 bytes) into a fixed-size array.
fn parse_hex32(text: &str, what: &str) -> Result<[u8; 32], String> {
    let text = text.trim();
    if text.len() != 64 {
        return Err(format!(
            "{what} must be exactly 64 hex chars (32 bytes), got {} chars",
            text.len()
        ));
    }
    let mut key = [0u8; 32];
    for (i, pair) in text.as_bytes().chunks(2).enumerate() {
        let hi = (pair[0] as char).to_digit(16).ok_or_else(|| {
            format!("{what} contains a non-hex character at position {}", i * 2)
        })?;
        let lo = (pair[1] as char).to_digit(16).ok_or_else(|| {
            format!(
                "{what} contains a non-hex character at position {}",
                i * 2 + 1
            )
        })?;
        key[i] = ((hi << 4) | lo) as u8;
    }
    Ok(key)
}

/// Parses one `--trusted-key` entry of the form `"<signer-id>:<pubkey-hex>"`
/// (split at the last `:`, like the server config parser, because signer
/// ids may themselves contain `:`).
fn parse_trusted_entry(entry: &str) -> Result<(String, [u8; 32]), String> {
    let (id, hex) = entry
        .trim()
        .rsplit_once(':')
        .ok_or_else(|| format!("invalid --trusted-key '{entry}': expected \"<signer-id>:<64 hex chars>\""))?;
    validate_signer_key_id(id)
        .map_err(|e| format!("invalid --trusted-key '{entry}': {e}"))?;
    let key = parse_hex32(hex, &format!("--trusted-key '{entry}' public key"))?;
    Ok((id.to_owned(), key))
}

/// Deterministic keypair derivation: validates `signer_id`, then derives
/// the Ed25519 public key for the 32-byte seed. Returns
/// `(public_key_hex, private_key_hex)` where the private key is the seed
/// itself in hex (the form `pack`/`sign` accept via `--key-hex` /
/// `--key-file`).
pub fn keypair_from_seed(
    signer_id: &str,
    seed: [u8; 32],
) -> Result<(String, String), String> {
    validate_signer_key_id(signer_id)
        .map_err(|e| format!("invalid signer id '{signer_id}': {e}"))?;
    let signing_key = SigningKey::from_bytes(&seed);
    Ok((
        to_hex(&signing_key.verifying_key().to_bytes()),
        to_hex(&seed),
    ))
}

fn signing_key_from_hex(hex: &str) -> Result<SigningKey, String> {
    let seed = parse_hex32(hex, "private key")?;
    Ok(SigningKey::from_bytes(&seed))
}

/// Resolves the signing key from `--key-hex` / `--key-file` (mutually
/// exclusive). Both absent means "unsigned" (`Ok(None)`).
fn resolve_signing_key(
    key_hex: Option<&str>,
    key_file: Option<&str>,
) -> Result<Option<SigningKey>, String> {
    match (key_hex, key_file) {
        (Some(_), Some(_)) => {
            Err("specify only one of --key-hex and --key-file".to_owned())
        }
        (Some(hex), None) => Ok(Some(signing_key_from_hex(hex)?)),
        (None, Some(path)) => {
            eprintln!(
                "rad-tools: warning: reading the private key from a file on the command line is still sensitive; prefer a file with restricted permissions"
            );
            let text = std::fs::read_to_string(path)
                .map_err(|e| format!("cannot read key file {path}: {e}"))?;
            Ok(Some(signing_key_from_hex(text.trim())?))
        }
        (None, None) => Ok(None),
    }
}

/// Parsed subcommand arguments: positionals plus `--flag value` pairs
/// (a flag may repeat; `--flag=value` is also accepted).
#[derive(Debug, Default)]
struct ParsedArgs {
    positional: Vec<String>,
    values: HashMap<String, Vec<String>>,
}

impl ParsedArgs {
    /// All values supplied for `flag`, in order.
    fn get_all(&self, flag: &str) -> &[String] {
        self.values.get(flag).map_or(&[], Vec::as_slice)
    }

    /// Requires that `flag` was supplied at most once and returns its value.
    fn single(&self, flag: &str) -> Result<Option<&str>, String> {
        let values = self.get_all(flag);
        if values.len() > 1 {
            return Err(format!("{flag} may be given at most once"));
        }
        Ok(values.first().map(String::as_str))
    }

    /// Requires exactly one positional argument, described by `what`.
    fn require_positional(&self, what: &str) -> Result<&str, String> {
        match self.positional.as_slice() {
            [only] => Ok(only),
            _ => Err(format!(
                "expected exactly one {what} argument, got {}",
                self.positional.len()
            )),
        }
    }
}

/// Hand-rolled `--flag value` parser in the style of the `oracle-worldgen`
/// subcommand: unknown flags are an error, every known flag takes a value.
fn parse_args(args: &[OsString], value_flags: &[&str]) -> Result<ParsedArgs, String> {
    let mut parsed = ParsedArgs::default();
    let mut iter = args.iter().peekable();
    while let Some(token) = iter.next() {
        let token = token
            .to_str()
            .ok_or_else(|| "arguments must be UTF-8".to_owned())?;
        if token == "--" {
            for rest in iter.by_ref() {
                parsed
                    .positional
                    .push(rest.to_str().ok_or("arguments must be UTF-8")?.to_owned());
            }
            break;
        }
        if let Some(stripped) = token.strip_prefix("--") {
            let (flag, inline_value) = match stripped.split_once('=') {
                Some((name, value)) => (format!("--{name}"), Some(value.to_owned())),
                None => (token.to_owned(), None),
            };
            if !value_flags.contains(&flag.as_str()) {
                return Err(format!("unknown flag {flag:?}"));
            }
            let value = match inline_value {
                Some(value) => value,
                None => iter
                    .next()
                    .and_then(|value| value.to_str())
                    .ok_or_else(|| format!("missing value for {flag}"))?
                    .to_owned(),
            };
            parsed.values.entry(flag).or_default().push(value);
        } else {
            parsed.positional.push(token.to_owned());
        }
    }
    Ok(parsed)
}

fn parse_u32_flag(parsed: &ParsedArgs, flag: &str) -> Result<u32, String> {
    match parsed.single(flag)? {
        Some(value) => value
            .parse::<u32>()
            .map_err(|e| format!("invalid {flag} '{value}': {e}")),
        None => Ok(0),
    }
}

/// Reads a file, refusing anything over `max_bytes` (checked against the
/// metadata first so a huge file is not read into memory).
fn read_capped(path: &Path, max_bytes: u64) -> Result<Vec<u8>, String> {
    let len = std::fs::metadata(path)
        .map_err(|e| format!("cannot stat {}: {e}", path.display()))?
        .len();
    if len > max_bytes {
        return Err(format!(
            "{} is {len} bytes, exceeding the {max_bytes}-byte limit",
            path.display()
        ));
    }
    let bytes = std::fs::read(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if bytes.len() as u64 > max_bytes {
        return Err(format!(
            "{} grew past the {max_bytes}-byte limit while reading",
            path.display()
        ));
    }
    Ok(bytes)
}

fn read_package(path: &Path) -> Result<RadonPackage, String> {
    let bytes = read_capped(path, MAX_PACKAGE_BYTES)?;
    RadonPackage::decode(&bytes)
        .map_err(|e| format!("cannot decode {}: {e}", path.display()))
}

/// Generates a fresh Ed25519 signing keypair for `signer_id` from OS
/// randomness and prints it.
pub fn keygen(args: &[OsString]) -> Result<(), String> {
    let parsed = parse_args(args, &[])?;
    let signer_id = parsed.require_positional("signer-id")?;
    validate_signer_key_id(signer_id)
        .map_err(|e| format!("invalid signer id '{signer_id}': {e}"))?;

    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed)
        .map_err(|e| format!("failed to draw OS randomness for key generation: {e}"))?;
    let (public_hex, private_hex) = keypair_from_seed(signer_id, seed)?;
    // Best effort: do not leave the seed in this frame's stack copies.
    seed.fill(0);

    println!("Signer ID: {signer_id}");
    println!();
    println!("PUBLIC KEY (hex, safe to share and commit):");
    println!("{public_hex}");
    println!();
    println!(
        "Add this public key to the server config as a trusted radon key:"
    );
    println!("  trusted_radon_keys = [\"{signer_id}:{public_hex}\"]");
    println!();
    println!("PRIVATE KEY (hex seed, SECRET — treat like a password):");
    println!("{private_hex}");
    println!();
    eprintln!(
        "rad-tools: WARNING: store the private key above securely (e.g. \
         a restricted-permissions file passed via --key-file) and NEVER \
         commit it to version control or paste it into shared logs. \
         Anyone holding it can sign radons trusted by '{signer_id}'."
    );
    Ok(())
}

/// Packs a payload file into a signed (or unsigned) v2 `.radon` package.
pub fn pack(args: &[OsString]) -> Result<(), String> {
    const FLAGS: &[&str] = &[
        "--id",
        "--version",
        "--kind",
        "--target-os",
        "--target-arch",
        "--signer-key-id",
        "--key-file",
        "--key-hex",
        "--out",
        "--capabilities",
        "--target-nodes",
    ];
    let parsed = parse_args(args, FLAGS)?;
    let payload_path = PathBuf::from(parsed.require_positional("payload-file")?);
    let id = parsed
        .single("--id")?
        .ok_or("--id is required")?
        .to_owned();
    let version = parsed
        .single("--version")?
        .ok_or("--version is required")?
        .to_owned();
    let out = PathBuf::from(
        parsed.single("--out")?.ok_or("--out is required")?,
    );
    let kind = match parsed.single("--kind")?.unwrap_or("wasm").to_ascii_lowercase().as_str() {
        "wasm" => PayloadKind::Wasm,
        "native" => PayloadKind::Native,
        other => return Err(format!("invalid --kind '{other}': expected wasm or native")),
    };
    let target_os = parsed.single("--target-os")?.unwrap_or("").to_owned();
    let target_arch = parsed.single("--target-arch")?.unwrap_or("").to_owned();
    let capabilities = parse_u32_flag(&parsed, "--capabilities")?;
    let target_nodes = parse_u32_flag(&parsed, "--target-nodes")?;
    let signer_key_id = parsed.single("--signer-key-id")?.map(str::to_owned);
    if let Some(signer) = &signer_key_id {
        validate_signer_key_id(signer)
            .map_err(|e| format!("invalid --signer-key-id '{signer}': {e}"))?;
    }
    let signing_key = resolve_signing_key(parsed.single("--key-hex")?, parsed.single("--key-file")?)?;
    if signing_key.is_some() && signer_key_id.is_none() {
        return Err(
            "signing requires --signer-key-id (the signature covers the signer id)"
                .to_owned(),
        );
    }

    let payload = read_capped(&payload_path, MAX_PAYLOAD_BYTES)?;

    let mut builder = RadonPackage::builder(id, version)
        .payload_kind(kind)
        .target_os(target_os)
        .target_arch(target_arch)
        .capabilities(capabilities)
        .target_nodes(target_nodes)
        .payload(payload);
    if let Some(signer) = &signer_key_id {
        builder = builder.signer_key_id(signer.clone());
    }
    let mut pkg = builder
        .build()
        .map_err(|e| format!("cannot build .radon package: {e}"))?;

    match &signing_key {
        Some(key) => {
            pkg.signature = Some(key.sign(&pkg.signing_payload()).to_bytes());
        }
        None => {
            eprintln!(
                "rad-tools: warning: writing an UNSIGNED .radon package; \
                 hosts that require trusted signatures will reject it \
                 (see `verify` with --trusted-key)"
            );
        }
    }

    let encoded = pkg
        .try_encode_v2()
        .map_err(|e| format!("cannot encode .radon package: {e}"))?;
    std::fs::write(&out, &encoded)
        .map_err(|e| format!("cannot write {}: {e}", out.display()))?;
    println!(
        "Wrote {} ({} bytes, kind {}, {})",
        out.display(),
        encoded.len(),
        match pkg.payload_kind {
            PayloadKind::Wasm => "wasm",
            PayloadKind::Native => "native",
        },
        if pkg.signature.is_some() {
            format!("signed by '{}'", signer_key_id.as_deref().unwrap_or_default())
        } else {
            "unsigned".to_owned()
        }
    );
    Ok(())
}

/// Signs an existing `.radon` file in place, upgrading v1 packages to v2.
pub fn sign(args: &[OsString]) -> Result<(), String> {
    const FLAGS: &[&str] = &["--signer-key-id", "--key-file", "--key-hex"];
    let parsed = parse_args(args, FLAGS)?;
    let path = PathBuf::from(parsed.require_positional(".radon file")?);
    let signer_key_id = parsed
        .single("--signer-key-id")?
        .ok_or("--signer-key-id is required")?
        .to_owned();
    validate_signer_key_id(&signer_key_id)
        .map_err(|e| format!("invalid --signer-key-id '{signer_key_id}': {e}"))?;
    let signing_key = resolve_signing_key(parsed.single("--key-hex")?, parsed.single("--key-file")?)
        .and_then(|key| key.ok_or_else(|| "signing requires --key-hex or --key-file".to_owned()))?;

    let mut pkg = read_package(&path)?;
    let was_v1 = pkg.format_version == radon_abi::package::RADON_PACKAGE_FORMAT_VERSION_V1;
    if !was_v1 {
        // Refuse to sign a tampered v2 package: the stored SHA-256 must
        // match the payload. (v1 has no stored digest; the FNV trailer
        // checked by decode is its only integrity signal, and re-encoding
        // as v2 stamps a fresh digest over the payload as-is.)
        pkg.verify_content_sha256().map_err(|e| {
            format!(
                "refusing to sign {}: content_sha256 does not match the payload ({e})",
                path.display()
            )
        })?;
    }

    pkg.signer_key_id = Some(signer_key_id.clone());
    pkg.signature = Some(signing_key.sign(&pkg.signing_payload()).to_bytes());
    pkg.format_version = radon_abi::package::RADON_PACKAGE_FORMAT_VERSION_V2;
    let encoded = pkg
        .try_encode_v2()
        .map_err(|e| format!("cannot encode .radon package: {e}"))?;

    // Write via a sibling temp file + rename so an interrupted sign never
    // leaves a truncated package behind.
    let tmp = path.with_extension(format!("radon.tmp-{}", std::process::id()));
    let write = std::fs::write(&tmp, &encoded)
        .and_then(|()| std::fs::rename(&tmp, &path))
        .map_err(|e| format!("cannot write {}: {e}", path.display()));
    let _ = std::fs::remove_file(&tmp);
    write?;
    println!(
        "Signed {} in place (signer '{}'{})",
        path.display(),
        signer_key_id,
        if was_v1 { ", upgraded v1 -> v2" } else { "" }
    );
    Ok(())
}

/// Structured facts about a decoded package, plus the trust verdict when
/// trusted keys were supplied.
#[derive(Debug, Clone, PartialEq)]
pub struct PackageInspection {
    /// Container format version (1 or 2).
    pub format_version: u16,
    /// `"wasm"` or `"native"`.
    pub kind: &'static str,
    /// Plugin identifier.
    pub id: String,
    /// Plugin version string.
    pub version: String,
    /// Target OS filter (empty = any).
    pub target_os: String,
    /// Target arch filter (empty = any).
    pub target_arch: String,
    /// Signer key id, when present.
    pub signer_key_id: Option<String>,
    /// Whether a signature is present.
    pub signature_present: bool,
    /// Whether a stored content SHA-256 is present (v2 only).
    pub content_sha256_present: bool,
    /// Whether the stored digest matches the payload.
    pub content_sha256_matches: bool,
    /// Stored digest / computed digest, hex, for display.
    pub stored_sha256_hex: Option<String>,
    /// Computed payload digest, hex.
    pub computed_sha256_hex: String,
    /// `None` when no trusted keys were supplied (UNVERIFIED);
    /// `Some(Ok(signer))` / `Some(Err(reason))` after verification.
    pub trusted_verdict: Option<Result<String, String>>,
}

/// Inspects a decoded package and, when `trusted` is non-empty, verifies
/// it with [`rad_core::wasm_host::verify_radon_package`].
#[must_use]
pub fn inspect_package(
    pkg: &RadonPackage,
    trusted: &[(String, [u8; 32])],
) -> PackageInspection {
    let trusted_verdict = if trusted.is_empty() {
        None
    } else {
        Some(rad_core::wasm_host::verify_radon_package(pkg, trusted))
    };
    PackageInspection {
        format_version: pkg.format_version,
        kind: match pkg.payload_kind {
            PayloadKind::Wasm => "wasm",
            PayloadKind::Native => "native",
        },
        id: pkg.id.clone(),
        version: pkg.version.clone(),
        target_os: pkg.target_os.clone(),
        target_arch: pkg.target_arch.clone(),
        signer_key_id: pkg.signer_key_id.clone(),
        signature_present: pkg.signature.is_some(),
        content_sha256_present: pkg.content_sha256.is_some(),
        content_sha256_matches: pkg.content_sha256_matches(),
        stored_sha256_hex: pkg.content_sha256.map(|digest| to_hex(&digest)),
        computed_sha256_hex: to_hex(&pkg.computed_content_sha256()),
        trusted_verdict,
    }
}

/// Renders an inspection as human-readable `key: value` lines.
#[must_use]
pub fn format_inspection(inspection: &PackageInspection) -> Vec<String> {
    let mut lines = vec![
        format!("Format version: {}", inspection.format_version),
        format!("Kind: {}", inspection.kind),
        format!("ID: {}", inspection.id),
        format!("Version: {}", inspection.version),
        format!(
            "Target OS: {}",
            if inspection.target_os.is_empty() { "(any)" } else { &inspection.target_os }
        ),
        format!(
            "Target arch: {}",
            if inspection.target_arch.is_empty() {
                "(any)"
            } else {
                &inspection.target_arch
            }
        ),
        format!(
            "Signer key ID: {}",
            inspection.signer_key_id.as_deref().unwrap_or("(none)")
        ),
    ];
    if inspection.content_sha256_present {
        lines.push(format!(
            "Content SHA-256: {} ({})",
            inspection.stored_sha256_hex.as_deref().unwrap_or_default(),
            if inspection.content_sha256_matches {
                "matches payload"
            } else {
                "MISMATCH vs computed payload digest"
            }
        ));
        lines.push(format!(
            "Computed SHA-256: {}",
            inspection.computed_sha256_hex
        ));
    } else {
        lines.push(format!(
            "Content SHA-256: absent (v{} package) — computed payload digest: {}",
            inspection.format_version, inspection.computed_sha256_hex
        ));
    }
    match &inspection.trusted_verdict {
        None => lines.push(format!(
            "Signature: {} — UNVERIFIED (no --trusted-key supplied; presence alone proves nothing)",
            if inspection.signature_present { "present" } else { "absent" }
        )),
        Some(Ok(signer)) => lines.push(format!(
            "Signature: present — VALID (verified for signer '{signer}')"
        )),
        Some(Err(reason)) => lines.push(format!(
            "Signature: INVALID ({reason})"
        )),
    }
    lines
}

/// Decodes a `.radon` file, prints its summary, and — when
/// `--trusted-key` entries are supplied — verifies the signature against
/// them (exit-invalid otherwise). Without trusted keys the verdict is
/// UNVERIFIED but a stored-digest mismatch still fails the command.
pub fn verify(args: &[OsString]) -> Result<(), String> {
    let parsed = parse_args(args, &["--trusted-key"])?;
    let path = PathBuf::from(parsed.require_positional(".radon file")?);
    let pkg = read_package(&path)?;

    let trusted = parsed
        .get_all("--trusted-key")
        .iter()
        .map(|entry| parse_trusted_entry(entry))
        .collect::<Result<Vec<_>, _>>()?;

    let inspection = inspect_package(&pkg, &trusted);
    for line in format_inspection(&inspection) {
        println!("{line}");
    }

    if inspection.content_sha256_present && !inspection.content_sha256_matches {
        return Err(format!(
            "{}: content SHA-256 mismatch (payload was tampered with or the package is corrupt)",
            path.display()
        ));
    }
    match &inspection.trusted_verdict {
        Some(Ok(signer)) => println!("Trust: VALID (signer '{signer}')"),
        Some(Err(reason)) => {
            return Err(format!(
                "{}: radon verification failed: {reason}",
                path.display()
            ));
        }
        None => println!(
            "Trust: UNVERIFIED ({} — supply --trusted-key <id:pubkey-hex> to verify)",
            if inspection.signature_present {
                "signature present but no trust anchor given"
            } else if inspection.signer_key_id.is_some() {
                "signer id present but package unsigned"
            } else {
                "unsigned package"
            }
        ),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::Verifier;

    const TEST_SIGNER: &str = "rad-tools-test";
    const TEST_SEED: [u8; 32] = [7u8; 32];

    fn test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "radtools_radon_{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn os_args(parts: &[&str]) -> Vec<OsString> {
        parts.iter().map(OsString::from).collect()
    }

    fn trusted_for(seed: [u8; 32]) -> (String, [u8; 32]) {
        let (public_hex, _) = keypair_from_seed(TEST_SIGNER, seed).unwrap();
        let public = parse_hex32(&public_hex, "public key").unwrap();
        (TEST_SIGNER.to_owned(), public)
    }

    #[test]
    fn keypair_from_seed_is_deterministic_and_signs() {
        let (public_hex, private_hex) = keypair_from_seed(TEST_SIGNER, TEST_SEED).unwrap();
        // Deterministic: same seed -> same pair, and the private hex is
        // the seed itself.
        assert_eq!(
            keypair_from_seed(TEST_SIGNER, TEST_SEED).unwrap(),
            (public_hex.clone(), private_hex.clone())
        );
        assert_eq!(private_hex, to_hex(&TEST_SEED));
        // Invalid signer ids are rejected.
        assert!(keypair_from_seed("has space", TEST_SEED).is_err());
        assert!(keypair_from_seed("", TEST_SEED).is_err());

        // The public key is exactly dalek's derivation from the seed,
        // and a signature made with the private hex verifies under it.
        let signing_key = signing_key_from_hex(&private_hex).unwrap();
        assert_eq!(
            public_hex,
            to_hex(&signing_key.verifying_key().to_bytes())
        );
        let public = parse_hex32(&public_hex, "public key").unwrap();
        let verifying = ed25519_dalek::VerifyingKey::from_bytes(&public).unwrap();
        let signature = signing_key.sign(b"roundtrip");
        assert!(verifying.verify(b"roundtrip", &signature).is_ok());
        assert!(verifying.verify(b"other", &signature).is_err());
        // Malformed private keys are rejected.
        assert!(signing_key_from_hex("abcd").is_err());
        assert!(signing_key_from_hex(&"zz".repeat(32)).is_err());
    }

    #[test]
    fn pack_then_verify_signed_roundtrip_and_tamper_fails() {
        let dir = test_dir("pack");
        let payload_path = dir.join("guest.wasm");
        std::fs::write(&payload_path, b"\0asm\x01\0\0\0payload").unwrap();
        let (public_hex, private_hex) = keypair_from_seed(TEST_SIGNER, TEST_SEED).unwrap();
        let out = dir.join("guest.radon");

        pack(&os_args(&[
            payload_path.to_str().unwrap(),
            "--id",
            "guest",
            "--version",
            "1.2.3",
            "--kind",
            "wasm",
            "--target-os",
            "linux",
            "--target-arch",
            "x86_64",
            "--signer-key-id",
            TEST_SIGNER,
            "--key-hex",
            &private_hex,
            "--out",
            out.to_str().unwrap(),
        ]))
        .unwrap();

        // Summary + trusted verification pass.
        let pkg = read_package(&out).unwrap();
        assert_eq!(pkg.format_version, 2);
        let inspection = inspect_package(&pkg, &[trusted_for(TEST_SEED)]);
        assert!(inspection.signature_present);
        assert!(inspection.content_sha256_matches);
        assert_eq!(
            inspection.trusted_verdict,
            Some(Ok(TEST_SIGNER.to_owned()))
        );
        let lines = format_inspection(&inspection).join("\n");
        assert!(lines.contains("VALID"), "{lines}");
        verify(&os_args(&[
            out.to_str().unwrap(),
            "--trusted-key",
            &format!("{TEST_SIGNER}:{public_hex}"),
        ]))
        .unwrap();

        // Tampering with the payload (then re-encoding, which restamps
        // the SHA-256) invalidates the signature: verification fails.
        let mut tampered = pkg.clone();
        tampered.payload[0] ^= 0xFF;
        let tampered_path = dir.join("tampered.radon");
        std::fs::write(&tampered_path, tampered.try_encode_v2().unwrap()).unwrap();
        assert!(
            verify(&os_args(&[
                tampered_path.to_str().unwrap(),
                "--trusted-key",
                &format!("{TEST_SIGNER}:{public_hex}"),
            ]))
            .is_err()
        );

        // Flipping a raw byte of the signed file is caught by decode.
        let mut raw = std::fs::read(&out).unwrap();
        let last = raw.len() - 9;
        raw[last] ^= 0xFF;
        let raw_path = dir.join("raw-flipped.radon");
        std::fs::write(&raw_path, &raw).unwrap();
        assert!(
            verify(&os_args(&[raw_path.to_str().unwrap()])).is_err(),
            "raw tamper must fail decode"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sign_upgrades_v1_package_to_verified_v2() {
        let dir = test_dir("sign-v1");
        let v1 = RadonPackage {
            format_version: radon_abi::package::RADON_PACKAGE_FORMAT_VERSION_V1,
            abi_version: radon_abi::RADON_ABI_VERSION,
            target_nodes: radon_abi::targets::SERVER,
            capabilities: 0,
            payload_kind: PayloadKind::Wasm,
            id: "legacy".to_owned(),
            version: "0.1.0".to_owned(),
            target_os: String::new(),
            target_arch: String::new(),
            payload: b"\0asm\x01\0\0\0legacy".to_vec(),
            content_sha256: None,
            signature: None,
            signer_key_id: None,
        };
        let path = dir.join("legacy.radon");
        std::fs::write(&path, v1.encode()).unwrap();
        assert_eq!(read_package(&path).unwrap().format_version, 1);

        let (_, private_hex) = keypair_from_seed(TEST_SIGNER, TEST_SEED).unwrap();
        // Signing via --key-file exercises the file path too.
        let key_path = dir.join("signer.key");
        std::fs::write(&key_path, format!("{private_hex}\n")).unwrap();
        sign(&os_args(&[
            path.to_str().unwrap(),
            "--signer-key-id",
            TEST_SIGNER,
            "--key-file",
            key_path.to_str().unwrap(),
        ]))
        .unwrap();

        let pkg = read_package(&path).unwrap();
        assert_eq!(pkg.format_version, 2);
        assert_eq!(pkg.signer_key_id.as_deref(), Some(TEST_SIGNER));
        assert!(pkg.content_sha256_matches());
        assert_eq!(
            rad_core::wasm_host::verify_radon_package(&pkg, &[trusted_for(TEST_SEED)]),
            Ok(TEST_SIGNER.to_owned())
        );
        verify(&os_args(&[
            path.to_str().unwrap(),
            "--trusted-key",
            &format!("{TEST_SIGNER}:{}", {
                let (public_hex, _) = keypair_from_seed(TEST_SIGNER, TEST_SEED).unwrap();
                public_hex
            }),
        ]))
        .unwrap();

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unsigned_pack_verifies_as_unverified_with_sha_ok() {
        let dir = test_dir("unsigned");
        let payload_path = dir.join("raw.bin");
        std::fs::write(&payload_path, b"unsigned-payload").unwrap();
        let out = dir.join("unsigned.radon");
        pack(&os_args(&[
            payload_path.to_str().unwrap(),
            "--id",
            "plain",
            "--version",
            "0.0.1",
            "--out",
            out.to_str().unwrap(),
        ]))
        .unwrap();

        let pkg = read_package(&out).unwrap();
        let inspection = inspect_package(&pkg, &[]);
        assert!(!inspection.signature_present);
        assert!(inspection.content_sha256_present);
        assert!(inspection.content_sha256_matches);
        assert_eq!(inspection.trusted_verdict, None);
        let lines = format_inspection(&inspection).join("\n");
        assert!(lines.contains("UNVERIFIED"), "{lines}");
        // No trusted keys: the command itself succeeds (nothing to check
        // the signature against) while reporting UNVERIFIED.
        verify(&os_args(&[out.to_str().unwrap()])).unwrap();
        // With a trusted key supplied, an unsigned package fails closed.
        assert!(
            verify(&os_args(&[
                out.to_str().unwrap(),
                "--trusted-key",
                &format!("{TEST_SIGNER}:{}", "00".repeat(32)),
            ]))
            .is_err()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_trusted_entry_splits_at_last_colon_and_validates() {
        let hex = "ab".repeat(32);
        let (id, key) = parse_trusted_entry(&format!("my:key:{hex}")).unwrap();
        assert_eq!(id, "my:key");
        assert_eq!(key, [0xAB; 32]);
        assert!(parse_trusted_entry("no-colon").is_err());
        assert!(parse_trusted_entry("bad id:").is_err());
        assert!(parse_trusted_entry(&format!("ok:{}", "zz".repeat(32))).is_err());
    }
}
