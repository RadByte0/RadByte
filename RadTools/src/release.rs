use std::collections::HashMap;
use std::ffi::OsString;
use std::io::Read as _;
use std::path::Path;

use ed25519_dalek::{Signer as _, SigningKey};
use sha2::{Digest as _, Sha256};

struct TargetInfo {
    triple: &'static str,
    exe: &'static str,
    library: &'static str,
    ext: &'static str,
    label: &'static str,
}

const TARGETS: [TargetInfo; 8] = [
    TargetInfo {
        triple: "x86_64-pc-windows-msvc",
        exe: ".exe",
        library: "rad_version_26_3",
        ext: ".dll",
        label: "Windows x64 (MSVC)",
    },
    TargetInfo {
        triple: "aarch64-pc-windows-msvc",
        exe: ".exe",
        library: "rad_version_26_3",
        ext: ".dll",
        label: "Windows ARM64 (MSVC)",
    },
    TargetInfo {
        triple: "x86_64-unknown-linux-gnu",
        exe: "",
        library: "librad_version_26_3",
        ext: ".so",
        label: "Linux x64",
    },
    TargetInfo {
        triple: "aarch64-unknown-linux-gnu",
        exe: "",
        library: "librad_version_26_3",
        ext: ".so",
        label: "Linux ARM64",
    },
    TargetInfo {
        triple: "x86_64-unknown-linux-musl",
        exe: "",
        library: "librad_version_26_3",
        ext: ".so",
        label: "Linux x64 (musl)",
    },
    TargetInfo {
        triple: "aarch64-unknown-linux-musl",
        exe: "",
        library: "librad_version_26_3",
        ext: ".so",
        label: "Linux ARM64 (musl)",
    },
    TargetInfo {
        triple: "x86_64-apple-darwin",
        exe: "",
        library: "librad_version_26_3",
        ext: ".dylib",
        label: "macOS x64",
    },
    TargetInfo {
        triple: "aarch64-apple-darwin",
        exe: "",
        library: "librad_version_26_3",
        ext: ".dylib",
        label: "macOS ARM64",
    },
];

/// Names that must not appear in the release manifest: shared legal files
/// (uploaded once by CI), the manifest/signature itself, and any leftover
/// per-asset sidecars from older CI runs.
fn excluded_from_manifest(name: &str) -> bool {
    matches!(
        name,
        "LICENSE-MIT"
            | "LICENSE-APACHE"
            | "NOTICE"
            | "THIRD_PARTY_NOTICES.md"
            | "SHA256SUMS"
            | "SHA256SUMS.sig"
            | "SHA256S"
            | "SHA256S.sig"
    ) || name.ends_with(".sha256")
}

/// Rejects filenames that cannot be represented as one strict
/// `<64hex>  <filename>` line (the format the client parser accepts).
fn validate_manifest_filename(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.trim() != name
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.bytes().any(|b| b.is_ascii_control())
    {
        return Err(format!("Unsafe release asset filename: {name:?}"));
    }
    Ok(())
}

/// Builds a sha256sum-format manifest for every regular file in `assets_dir`.
///
/// Legal notices, `SHA256SUMS`/`SHA256SUMS.sig` and legacy `*.sha256`
/// sidecars are skipped. Lines are `<64 lowercase hex>  <filename>\n`,
/// sorted by filename so the output is deterministic. Files are hashed in
/// bounded 64 KiB chunks, so large release binaries never fit in memory.
/// An empty directory returns an empty string; callers that require hashes
/// must reject it themselves (the client refuses an empty manifest).
pub fn sha256sums_manifest(assets_dir: &Path) -> Result<String, String> {
    let entries = std::fs::read_dir(assets_dir).map_err(|e| e.to_string())?;
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        if !entry.file_type().map_err(|e| e.to_string())?.is_file() {
            continue;
        }
        let os_name = entry.file_name();
        let Some(name) = os_name.to_str() else {
            return Err(format!("Non-UTF-8 release asset filename: {os_name:?}"));
        };
        if excluded_from_manifest(name) {
            continue;
        }
        validate_manifest_filename(name)?;
        names.push(name.to_owned());
    }
    names.sort();

    let mut manifest = String::new();
    let mut buf = [0u8; 64 * 1024];
    for name in names {
        let mut file = std::fs::File::open(assets_dir.join(&name)).map_err(|e| e.to_string())?;
        let mut hasher = Sha256::new();
        loop {
            let read = file.read(&mut buf).map_err(|e| e.to_string())?;
            if read == 0 {
                break;
            }
            hasher.update(&buf[..read]);
        }
        for byte in hasher.finalize() {
            use std::fmt::Write as _;
            write!(manifest, "{byte:02x}").expect("writing to String cannot fail");
        }
        manifest.push_str("  ");
        manifest.push_str(&name);
        manifest.push('\n');
    }
    Ok(manifest)
}

/// Convenience writer for a `sha256sums` subcommand: hashes `assets_dir`
/// and writes the manifest to `out` (creating parent directories).
pub fn write_sha256sums(assets_dir: &Path, out: &Path) -> Result<(), String> {
    let manifest = sha256sums_manifest(assets_dir)?;
    if let Some(parent) = out.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(out, manifest).map_err(|e| e.to_string())
}

pub fn stage(target: &str, build: &Path, out: &Path) -> Result<(), String> {
    let info = TARGETS
        .iter()
        .find(|t| t.triple == target)
        .ok_or("Unsupported release target")?;
    let exe = info.exe;
    let library = info.library;
    let ext = info.ext;
    let mut files: Vec<(String, String)> = ["server", "proxy", "limbo"]
        .iter()
        .map(|service| {
            (
                format!("rad-{service}{exe}"),
                format!("rad-{service}-{target}{exe}"),
            )
        })
        .collect();
    files.push((
        format!("{library}{ext}"),
        format!("rad-version-26.3-{target}{ext}"),
    ));
    for (src, _) in &files {
        if !build.join(src).is_file() {
            return Err(format!(
                "Missing build output: {}",
                build.join(src).display()
            ));
        }
    }
    std::fs::create_dir_all(out).map_err(|e| e.to_string())?;
    for (src, dst) in files {
        std::fs::copy(build.join(src), out.join(dst)).map_err(|e| e.to_string())?;
    }
    // Binary distributions must carry the project's license and notice files.
    for name in [
        "LICENSE-MIT",
        "LICENSE-APACHE",
        "NOTICE",
        "THIRD_PARTY_NOTICES.md",
    ] {
        let source = std::path::Path::new(name);
        if source.is_file() {
            std::fs::copy(source, out.join(name)).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

pub fn notes(repository: &str, tag: &str, assets: &Path, output: &Path) -> Result<(), String> {
    if !repository
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
        || !tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err("Invalid repository or tag".into());
    }
    let base = format!("https://github.com/{repository}/releases/download/{tag}");
    let mut text = String::from(
        "Download the three launchers for your operating system and architecture.\nRadServer requires compatible, locally supplied version data; see the repository README.\n\n",
    );
    for (title, service) in [
        ("RadServer", "server"),
        ("RadProxy", "proxy"),
        ("RadLimbo", "limbo"),
    ] {
        text.push_str(&format!("<details>\n<summary>{title}</summary>\n\n"));
        for info in &TARGETS {
            let file = format!("rad-{service}-{}{}", info.triple, info.exe);
            if !assets.join(&file).is_file() {
                return Err(format!("Missing release asset: {file}"));
            }
            text.push_str(&format!(
                "- **{}:** [Download]({base}/{file})\n",
                info.label
            ));
        }
        text.push_str("\n</details>\n\n");
    }
    std::fs::write(output, text).map_err(|e| e.to_string())
}

/// OS-randomness CSPRNG for `SigningKey::generate`, backed by
/// `getrandom` (the workspace already depends on it; dalek's
/// `rand_core` feature only provides the trait, not an OS RNG).
struct OsRng;

impl rand_core::RngCore for OsRng {
    fn next_u32(&mut self) -> u32 {
        let mut bytes = [0u8; 4];
        self.fill_bytes(&mut bytes);
        u32::from_le_bytes(bytes)
    }

    fn next_u64(&mut self) -> u64 {
        let mut bytes = [0u8; 8];
        self.fill_bytes(&mut bytes);
        u64::from_le_bytes(bytes)
    }

    fn fill_bytes(&mut self, dest: &mut [u8]) {
        // `RngCore::fill_bytes` cannot return an error; OS randomness
        // failing is unrecoverable for key generation anyway.
        getrandom::fill(dest).expect("OS randomness unavailable for release key generation");
    }

    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand_core::Error> {
        getrandom::fill(dest).map_err(|e| rand_core::Error::new(e.to_string()))
    }
}

impl rand_core::CryptoRng for OsRng {}

/// Generates a fresh release signing keypair via
/// `ed25519_dalek::SigningKey::generate` over OS randomness.
fn generate_release_signing_key() -> SigningKey {
    let mut rng = OsRng;
    SigningKey::generate(&mut rng)
}

fn to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Parses exactly 64 hex characters (32 bytes) into a fixed-size array.
#[allow(clippy::chunks_exact_to_as_chunks)] // `as_chunks` is not stable here; mirrors RadCore's decode_hex32.
fn parse_hex32(text: &str, what: &str) -> Result<[u8; 32], String> {
    let text = text.trim();
    if text.len() != 64 {
        return Err(format!(
            "{what} must be exactly 64 hex chars (32 bytes), got {} chars",
            text.len()
        ));
    }
    let mut key = [0u8; 32];
    for (i, pair) in text.as_bytes().chunks_exact(2).enumerate() {
        let hi = char::from(pair[0])
            .to_digit(16)
            .ok_or_else(|| format!("{what} contains a non-hex character at position {}", i * 2))?;
        let lo = char::from(pair[1]).to_digit(16).ok_or_else(|| {
            format!(
                "{what} contains a non-hex character at position {}",
                i * 2 + 1
            )
        })?;
        key[i] = ((hi << 4) | lo) as u8;
    }
    Ok(key)
}

/// Formats a 32-byte public key as a Rust `[u8; 32]` array literal
/// (e.g. `[0xab, 0xcd, ...]`).
fn format_public_key_array_literal(public_key: &[u8; 32]) -> String {
    let mut out = String::from("[");
    for (i, byte) in public_key.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:#04x}");
    }
    out.push(']');
    out
}

/// Formats the paste-ready `RELEASE_VERIFYING_KEY` snippet for
/// `RadCore`'s `auto_update` module.
fn format_release_verifying_key_snippet(public_key: &[u8; 32]) -> String {
    format!(
        "pub const RELEASE_VERIFYING_KEY: Option<[u8; 32]> = Some({});",
        format_public_key_array_literal(public_key)
    )
}

/// Resolves the release signing key from the hex seed stored in the
/// environment variable `env_name` (64 hex chars = 32-byte seed).
/// The value itself is never included in error messages.
fn signing_key_from_env_var(env_name: &str) -> Result<SigningKey, String> {
    let value = std::env::var(env_name).map_err(|_| {
        format!("environment variable {env_name} is not set (expected a 64-char hex Ed25519 seed)")
    })?;
    let seed = parse_hex32(
        value.trim(),
        &format!("environment variable {env_name} signing key"),
    )?;
    Ok(SigningKey::from_bytes(&seed))
}

/// Parsed `release` subcommand arguments: positionals plus
/// `--flag value` pairs (a flag may repeat; `--flag=value` is accepted).
#[derive(Debug, Default)]
struct ParsedReleaseArgs {
    positional: Vec<String>,
    values: HashMap<String, Vec<String>>,
}

impl ParsedReleaseArgs {
    fn single(&self, flag: &str) -> Result<Option<&str>, String> {
        let values: &[String] = self.values.get(flag).map_or(&[], Vec::as_slice);
        if values.len() > 1 {
            return Err(format!("{flag} may be given at most once"));
        }
        Ok(values.first().map(String::as_str))
    }

    fn require_two_positionals(&self, usage: &str) -> Result<(&str, &str), String> {
        match self.positional.as_slice() {
            [a, b] => Ok((a, b)),
            _ => Err(usage.to_owned()),
        }
    }
}

/// Hand-rolled `--flag value` parser in the style of the `radon`
/// subcommands: unknown flags are an error, every known flag takes a value.
fn parse_release_args(
    args: &[OsString],
    value_flags: &[&str],
) -> Result<ParsedReleaseArgs, String> {
    let mut parsed = ParsedReleaseArgs::default();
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

/// `rad-tools release keygen`: generates a fresh Ed25519 keypair,
/// prints the private seed as 64-char hex (for the GitHub Secret
/// `RADBYTE_RELEASE_SIGNING_KEY`) and the public key as a Rust
/// `[u8; 32]` snippet for `RELEASE_VERIFYING_KEY`.
pub fn release_keygen(args: &[OsString]) -> Result<(), String> {
    let parsed = parse_release_args(args, &[])?;
    if !parsed.positional.is_empty() {
        return Err(
            "release keygen takes no arguments\nUsage: rad-tools release keygen".to_owned(),
        );
    }
    let signing_key = generate_release_signing_key();
    // `SigningKey::to_bytes` is the 32-byte seed itself.
    let private_hex = to_hex(&signing_key.to_bytes());
    let public_key = signing_key.verifying_key().to_bytes();

    println!("PRIVATE KEY seed (64-char hex, SECRET):");
    println!("{private_hex}");
    println!();
    println!(
        "Set the GitHub repository secret RADBYTE_RELEASE_SIGNING_KEY to the private key above."
    );
    println!();
    println!("PUBLIC KEY (Rust snippet for RadCore RELEASE_VERIFYING_KEY):");
    println!("{}", format_release_verifying_key_snippet(&public_key));
    println!("Public key (hex): {}", to_hex(&public_key));
    eprintln!(
        "rad-tools: WARNING: store the private key securely and NEVER commit it \
         or paste it into shared logs. Anyone holding it can sign release manifests."
    );
    Ok(())
}

/// `rad-tools release sign --key-env <ENV_VAR> <manifest> <sig-out>`:
/// signs the raw bytes of `<manifest>` with the hex seed read from
/// `<ENV_VAR>` and writes the 64-byte signature to `<sig-out>`.
pub fn release_sign(args: &[OsString]) -> Result<(), String> {
    const USAGE: &str = "Usage: rad-tools release sign --key-env <ENV_VAR> <manifest> <sig-out>";
    let parsed = parse_release_args(args, &["--key-env"])?;
    let env_name = parsed
        .single("--key-env")?
        .ok_or_else(|| format!("--key-env <ENV_VAR> is required\n{USAGE}"))?;
    let (manifest_path, sig_out) = parsed.require_two_positionals(USAGE)?;
    let signing_key = signing_key_from_env_var(env_name)?;
    let manifest = std::fs::read(manifest_path)
        .map_err(|e| format!("cannot read manifest {manifest_path}: {e}"))?;
    let signature = signing_key.sign(&manifest).to_bytes();
    std::fs::write(sig_out, signature)
        .map_err(|e| format!("cannot write signature {sig_out}: {e}"))?;
    println!(
        "Wrote {}-byte signature of {manifest_path} to {sig_out}",
        signature.len()
    );
    Ok(())
}

/// `rad-tools release verify (--public-key <hex32>|--key-env
/// <ENV_VAR>) <manifest> <sig>`: verifies the 64-byte signature over
/// the raw manifest bytes. With `--key-env`, the public key is derived
/// from the signing key in that environment variable (used by CI to
/// self-check a freshly produced signature). Returns `Ok` (exit 0) on
/// success and a clear `Err` (exit nonzero via `main`) otherwise.
pub fn release_verify(args: &[OsString]) -> Result<(), String> {
    const USAGE: &str = "Usage: rad-tools release verify (--public-key <hex32>|--key-env <ENV_VAR>) <manifest> <sig>";
    let parsed = parse_release_args(args, &["--public-key", "--key-env"])?;
    let public_key_hex = parsed.single("--public-key")?;
    let key_env = parsed.single("--key-env")?;
    let public_key = match (public_key_hex, key_env) {
        (Some(_), Some(_)) => {
            return Err(format!(
                "specify only one of --public-key and --key-env\n{USAGE}"
            ));
        }
        (Some(hex), None) => parse_hex32(hex, "--public-key")?,
        (None, Some(env_name)) => signing_key_from_env_var(env_name)?
            .verifying_key()
            .to_bytes(),
        (None, None) => {
            return Err(format!(
                "one of --public-key <hex32> or --key-env <ENV_VAR> is required\n{USAGE}"
            ));
        }
    };
    let (manifest_path, sig_path) = parsed.require_two_positionals(USAGE)?;
    let manifest = std::fs::read(manifest_path)
        .map_err(|e| format!("cannot read manifest {manifest_path}: {e}"))?;
    let signature =
        std::fs::read(sig_path).map_err(|e| format!("cannot read signature {sig_path}: {e}"))?;
    if signature.len() != 64 {
        return Err(format!(
            "signature verification FAILED for {manifest_path}: signature must be exactly 64 bytes, got {} bytes in {sig_path}",
            signature.len()
        ));
    }
    rad_core::auto_update::verify_release_signature(&manifest, &signature, public_key).map_err(
        |e| format!("signature verification FAILED for {manifest_path} against {sig_path}: {e}"),
    )?;
    println!("Signature OK: {sig_path} is a valid Ed25519 signature over {manifest_path}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_validates_target_and_copies_expected_artifacts() {
        let dir = std::env::temp_dir().join(format!(
            "radtools_stage_test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let build = dir.join("build");
        let out = dir.join("out");
        std::fs::create_dir_all(&build).unwrap();

        assert!(stage("unknown-target", &build, &out).is_err());
        assert!(stage("x86_64-pc-windows-msvc", &build, &out).is_err());

        for f in [
            "rad-server.exe",
            "rad-proxy.exe",
            "rad-limbo.exe",
            "rad_version_26_3.dll",
        ] {
            std::fs::write(build.join(f), b"bin").unwrap();
        }
        stage("x86_64-pc-windows-msvc", &build, &out).unwrap();
        assert!(out.join("rad-server-x86_64-pc-windows-msvc.exe").is_file());
        assert!(
            out.join("rad-version-26.3-x86_64-pc-windows-msvc.dll")
                .is_file()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn notes_rejects_invalid_inputs_and_renders_when_assets_present() {
        let dir = std::env::temp_dir().join(format!(
            "radtools_notes_test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let assets = dir.join("assets");
        let out = dir.join("notes.md");
        std::fs::create_dir_all(&assets).unwrap();

        assert!(notes("bad repo!", "v0.6.2", &assets, &out).is_err());
        assert!(notes("RadByte0/RadByte", "v0.6.2", &assets, &out).is_err());

        for info in &TARGETS {
            for svc in ["server", "proxy", "limbo"] {
                let name = format!("rad-{svc}-{}{}", info.triple, info.exe);
                std::fs::write(assets.join(name), b"ok").unwrap();
            }
        }
        notes("RadByte0/RadByte", "v0.6.2", &assets, &out).unwrap();
        let rendered = std::fs::read_to_string(&out).unwrap();
        assert!(rendered.contains("RadServer"));
        assert!(rendered.contains("rad-proxy-x86_64-unknown-linux-gnu"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn test_dir(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "radtools_{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn hex(bytes: impl AsRef<[u8]>) -> String {
        bytes.as_ref().iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn sha256sums_manifest_hashes_only_release_assets_and_sorts() {
        use sha2::Digest as _;

        let dir = test_dir("sha256sums_test");
        let assets = dir.join("assets");
        std::fs::create_dir_all(&assets).unwrap();

        let files: [(&str, &[u8]); 3] = [
            ("RadBridge-v0.6.2.jar", b"bridge"),
            ("rad-proxy-x86_64-unknown-linux-gnu", b"proxy"),
            ("rad-server-x86_64-unknown-linux-gnu", b"server"),
        ];
        for (name, bytes) in files {
            std::fs::write(assets.join(name), bytes).unwrap();
        }
        for name in [
            "LICENSE-MIT",
            "LICENSE-APACHE",
            "NOTICE",
            "THIRD_PARTY_NOTICES.md",
            "SHA256SUMS",
            "SHA256SUMS.sig",
            "SHA256S",
            "SHA256S.sig",
            "rad-old.sha256",
        ] {
            std::fs::write(assets.join(name), b"excluded").unwrap();
        }
        std::fs::create_dir_all(assets.join("subdir")).unwrap();

        let manifest = sha256sums_manifest(&assets).unwrap();
        let lines: Vec<&str> = manifest.lines().collect();
        assert_eq!(lines.len(), 3, "unexpected manifest: {manifest:?}");
        for (idx, (name, bytes)) in files.iter().enumerate() {
            assert_eq!(
                lines[idx],
                format!("{}  {name}", hex(Sha256::digest(bytes)))
            );
        }
        assert!(manifest.ends_with('\n'));
        for excluded in [
            "LICENSE",
            "NOTICE",
            "THIRD_PARTY",
            "SHA256SUMS",
            "SHA256S",
            ".sha256",
        ] {
            assert!(
                !manifest.contains(excluded),
                "leaked {excluded}: {manifest:?}"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sha256sums_manifest_empty_dir_yields_empty_string() {
        let dir = test_dir("sha256sums_empty_test");
        std::fs::create_dir_all(&dir).unwrap();

        assert_eq!(sha256sums_manifest(&dir).unwrap(), "");
        assert!(sha256sums_manifest(&dir.join("missing")).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sha256sums_manifest_rejects_unsafe_filenames() {
        for name in [
            "bad\nname",
            "bad\rname",
            "bad\tname",
            "bad\u{0001}name",
            "bad\\name",
            "..",
            " name",
            "name ",
        ] {
            assert!(validate_manifest_filename(name).is_err(), "{name:?}");
        }
        assert!(validate_manifest_filename("rad-server-x86_64-unknown-linux-gnu").is_ok());
    }

    #[test]
    fn write_sha256sums_creates_parent_and_writes_manifest() {
        use sha2::Digest as _;

        let dir = test_dir("write_sha256sums_test");
        let assets = dir.join("assets");
        let out = dir.join("nested/SHA256SUMS");
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::write(assets.join("rad-server-test"), b"abc").unwrap();

        write_sha256sums(&assets, &out).unwrap();
        assert_eq!(
            std::fs::read_to_string(&out).unwrap(),
            format!("{}  rad-server-test\n", hex(Sha256::digest(b"abc")))
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn os_args(parts: &[&str]) -> Vec<OsString> {
        parts.iter().map(OsString::from).collect()
    }

    #[test]
    fn release_public_key_snippet_is_a_rust_array_literal() {
        let mut public_key = [0u8; 32];
        public_key[0] = 0xAB;
        public_key[1] = 0x0C;
        public_key[31] = 0xFF;
        let snippet = format_release_verifying_key_snippet(&public_key);
        assert!(
            snippet.starts_with(
                "pub const RELEASE_VERIFYING_KEY: Option<[u8; 32]> = Some([0xab, 0x0c"
            ),
            "{snippet}"
        );
        assert!(snippet.ends_with("0xff]);"), "{snippet}");
        assert_eq!(snippet.matches(", ").count(), 31, "{snippet}");
        assert_eq!(
            format_public_key_array_literal(&public_key)
                .matches("0x")
                .count(),
            32
        );
    }

    #[test]
    fn release_generated_keypair_seed_derives_public_key() {
        let signing_key = generate_release_signing_key();
        let seed = signing_key.to_bytes();
        assert_eq!(to_hex(&seed).len(), 64);
        let derived = SigningKey::from_bytes(&seed);
        assert_eq!(
            derived.verifying_key().to_bytes(),
            signing_key.verifying_key().to_bytes()
        );
        let other = generate_release_signing_key();
        assert_ne!(other.to_bytes(), seed);
    }

    #[test]
    fn release_sign_then_verify_roundtrip_and_tamper_fails() {
        let dir = test_dir("release_sign_test");
        std::fs::create_dir_all(&dir).unwrap();
        let manifest_path = dir.join("SHA256S");
        let manifest = b"aabbccdd  rad-server-test\n11223344  rad-proxy-test\n";
        std::fs::write(&manifest_path, manifest).unwrap();
        let sig_path = dir.join("SHA256S.sig");

        // Fixed-seed test key (never a real key), exposed via a
        // test-unique env var exactly like CI does.
        let seed = [7u8; 32];
        let signing_key = SigningKey::from_bytes(&seed);
        let public_hex = to_hex(&signing_key.verifying_key().to_bytes());
        let private_hex = to_hex(&seed);
        let env_name = format!(
            "RADTOOLS_RELEASE_SIGN_TEST_KEY_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        );
        // SAFETY: test-unique variable name; no other test reads it.
        unsafe {
            std::env::set_var(&env_name, &private_hex);
        }

        let result = (|| -> Result<(), String> {
            release_sign(&os_args(&[
                "--key-env",
                &env_name,
                manifest_path.to_str().unwrap(),
                sig_path.to_str().unwrap(),
            ]))?;
            let signature = std::fs::read(&sig_path).unwrap();
            assert_eq!(signature.len(), 64);

            // Verify via --public-key and via --key-env (CI self-check).
            release_verify(&os_args(&[
                "--public-key",
                &public_hex,
                manifest_path.to_str().unwrap(),
                sig_path.to_str().unwrap(),
            ]))?;
            release_verify(&os_args(&[
                "--key-env",
                &env_name,
                manifest_path.to_str().unwrap(),
                sig_path.to_str().unwrap(),
            ]))?;

            // Wrong public key fails.
            let other_public = to_hex(
                &SigningKey::from_bytes(&[9u8; 32])
                    .verifying_key()
                    .to_bytes(),
            );
            assert!(
                release_verify(&os_args(&[
                    "--public-key",
                    &other_public,
                    manifest_path.to_str().unwrap(),
                    sig_path.to_str().unwrap(),
                ]))
                .is_err()
            );

            // Tampered manifest fails.
            let tampered_path = dir.join("SHA256S.tampered");
            let mut tampered = manifest.to_vec();
            tampered[0] ^= 0xFF;
            std::fs::write(&tampered_path, &tampered).unwrap();
            assert!(
                release_verify(&os_args(&[
                    "--public-key",
                    &public_hex,
                    tampered_path.to_str().unwrap(),
                    sig_path.to_str().unwrap(),
                ]))
                .is_err()
            );

            // Tampered signature fails.
            let bad_sig_path = dir.join("bad.sig");
            let mut bad_sig = signature.clone();
            bad_sig[3] ^= 0xFF;
            std::fs::write(&bad_sig_path, &bad_sig).unwrap();
            assert!(
                release_verify(&os_args(&[
                    "--public-key",
                    &public_hex,
                    manifest_path.to_str().unwrap(),
                    bad_sig_path.to_str().unwrap(),
                ]))
                .is_err()
            );

            // Wrong-length signature fails.
            let short_sig_path = dir.join("short.sig");
            std::fs::write(&short_sig_path, &signature[..63]).unwrap();
            let err = release_verify(&os_args(&[
                "--public-key",
                &public_hex,
                manifest_path.to_str().unwrap(),
                short_sig_path.to_str().unwrap(),
            ]))
            .unwrap_err();
            assert!(err.contains("exactly 64 bytes"), "{err}");

            // Missing-key env var and ambiguous flags fail.
            assert!(
                release_sign(&os_args(&[
                    "--key-env",
                    &format!("{env_name}_MISSING"),
                    manifest_path.to_str().unwrap(),
                    sig_path.to_str().unwrap(),
                ]))
                .is_err()
            );
            assert!(
                release_verify(&os_args(&[
                    "--public-key",
                    &public_hex,
                    "--key-env",
                    &env_name,
                    manifest_path.to_str().unwrap(),
                    sig_path.to_str().unwrap(),
                ]))
                .is_err()
            );
            assert!(release_keygen(&os_args(&["unexpected"])).is_err());
            Ok(())
        })();

        // SAFETY: same test-unique variable as above.
        unsafe {
            std::env::remove_var(&env_name);
        }
        result.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
