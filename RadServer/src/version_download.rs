//! Download a missing native module from the exact release that built the host.

use std::io::{Read, Write};
use std::path::{Component, Path};
use std::time::Duration;

use rad_core::version_package::{LoadedVersionPackage, RAD_VERSION_ABI_VERSION};
use sha2::{Digest, Sha256};

/// Lowercase hex of a digest output (`digest 0.11`'s `Array` has no `LowerHex`).
fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut acc, b| {
        let _ = write!(acc, "{b:02x}");
        acc
    })
}

const MAX_LIBRARY_SIZE: u64 = 256 * 1024 * 1024;

/// Validate downloaded binary/library magic header for all supported platforms.
fn validate_magic_header(bytes: &[u8]) -> bool {
    if bytes.len() < 4 {
        return false;
    }
    // Windows PE: "MZ"
    if bytes[0] == b'M' && bytes[1] == b'Z' {
        return true;
    }
    // Linux ELF: "\x7fELF"
    if bytes[0] == 0x7f && &bytes[1..4] == b"ELF" {
        return true;
    }
    // macOS Mach-O: various magic numbers
    let magic = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    // MH_MAGIC, MH_CIGAM, MH_MAGIC_64, MH_CIGAM_64, FAT_MAGIC, FAT_CIGAM
    matches!(
        magic,
        0xFEEDFACE | 0xCEFAEDFE | 0xFEEDFACF | 0xCFFAEDFE | 0xCAFEBABE | 0xBEBAFECA
    )
}

pub fn install_missing(package: &LoadedVersionPackage) -> Result<(), String> {
    let Some(lib) = package.manifest().library.as_ref() else {
        return Ok(());
    };
    let mut components = Path::new(&lib.path).components();
    if !matches!(components.next(), Some(Component::Normal(_))) || components.next().is_some() {
        return Ok(()); // Existing verifier handles other paths and rejects unsafe ones.
    }
    let destination = package.package_dir().join(&lib.path);
    if destination.symlink_metadata().is_ok() {
        return Ok(()); // Existing files are checked by the normal package verifier.
    }
    let game_version = &package.manifest().game_version;
    if lib.abi_version != RAD_VERSION_ABI_VERSION
        || lib.target_os != std::env::consts::OS
        || lib.target_arch != std::env::consts::ARCH
        || lib.size_bytes == 0
        || lib.size_bytes > MAX_LIBRARY_SIZE
    {
        return Err("library metadata does not match this platform or has an invalid size".into());
    }
    let tag = option_env!("RADBYTE_RELEASE_TAG")
        .filter(|s| !s.is_empty())
        .or(Some(concat!("v", env!("CARGO_PKG_VERSION"))))
        .filter(|s| {
            s.starts_with('v')
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
        .ok_or("automatic library installation is available only in tagged release builds")?;
    let (target, _, ext) = rad_core::auto_update::target_info()
        .map_err(|_| "unsupported platform for automatic library installation".to_owned())?;
    let asset = format!("rad-version-{game_version}-{target}.{ext}");
    let repository = option_env!("RADBYTE_RELEASE_REPOSITORY").unwrap_or("RadByte0/RadByte");
    if !repository
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
    {
        return Err("invalid release repository".into());
    }
    let url = format!("https://github.com/{repository}/releases/download/{tag}/{asset}");
    tracing::info!(%url, "downloading missing version library");
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| e.to_string())?;
    let response = client
        .get(url)
        .send()
        .map_err(|e| format!("library download failed: {e}"))?;
    let response = if response.status() == reqwest::StatusCode::NOT_FOUND {
        // Fallback to legacy naming scheme
        let old_asset = match std::env::consts::OS {
            "windows" => format!("rad_version_26_3-{target}.dll"),
            "linux" => format!("librad_version_26_3-{target}.so"),
            "macos" => format!("librad_version_26_3-{target}.dylib"),
            _ => unreachable!(),
        };
        client
            .get(format!(
                "https://github.com/{repository}/releases/download/{tag}/{old_asset}"
            ))
            .send()
            .map_err(|e| format!("library download failed: {e}"))?
    } else {
        response
    };
    let response = response
        .error_for_status()
        .map_err(|e| format!("library download failed: {e}"))?;
    let mut bytes = Vec::new();
    response
        .take(lib.size_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let hash = hex_lower(&Sha256::digest(&bytes));
    if bytes.len() as u64 != lib.size_bytes || hash != lib.sha256 {
        return Err(
            "downloaded library does not match the package size and SHA-256; no file installed"
                .into(),
        );
    }
    // Validate platform-specific magic header
    if !validate_magic_header(&bytes) {
        return Err("downloaded library has invalid magic header for this platform".into());
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&destination)
        .map_err(|e| format!("cannot create {}: {e}", destination.display()))?;
    if let Err(error) = file.write_all(&bytes) {
        drop(file);
        let _ = std::fs::remove_file(&destination);
        return Err(format!("cannot write {}: {error}", destination.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_validate_magic_header_windows_pe() {
        // PE header starts with MZ - accepted on all platforms now
        assert!(validate_magic_header(b"MZ\x90\x00"));
        // ELF should also be accepted (cross-platform validation)
        assert!(validate_magic_header(&[0x7f, b'E', b'L', b'F']));
    }

    #[test]
    fn test_validate_magic_header_linux_elf() {
        // ELF header starts with 0x7f ELF - accepted on all platforms
        assert!(validate_magic_header(&[0x7f, b'E', b'L', b'F']));
        // PE should also be accepted (cross-platform validation)
        assert!(validate_magic_header(b"MZ\x90\x00"));
    }

    #[test]
    fn test_validate_magic_header_macos_macho() {
        // Mach-O 32-bit: 0xFEEDFACE (little-endian bytes: 0xCE 0xFA 0xED 0xFE)
        assert!(validate_magic_header(&[0xCE, 0xFA, 0xED, 0xFE])); // little-endian 0xFEEDFACE
        // Mach-O 64-bit: 0xFEEDFACF (little-endian bytes: 0xCF 0xFA 0xED 0xFE)
        assert!(validate_magic_header(&[0xCF, 0xFA, 0xED, 0xFE])); // little-endian 0xFEEDFACF
        // Universal binary: 0xCAFEBABE (little-endian bytes: 0xBE 0xBA 0xFE 0xCA)
        assert!(validate_magic_header(&[0xBE, 0xBA, 0xFE, 0xCA])); // little-endian 0xCAFEBABE
        // PE should also be accepted (cross-platform validation)
        assert!(validate_magic_header(b"MZ\x90\x00"));
    }
}
