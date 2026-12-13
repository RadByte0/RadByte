use std::io::Read as _;
use std::path::Path;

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
}
