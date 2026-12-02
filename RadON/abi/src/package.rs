//! Self-contained `*.radon` binary package format (pure Rust, zero external deps).

use crate::RADON_ABI_VERSION;

/// Magic header for `*.radon` package files (`"RADN"`).
pub const RADON_PACKAGE_MAGIC: [u8; 4] = *b"RADN";

/// Current `*.radon` container format version.
pub const RADON_PACKAGE_FORMAT_VERSION: u16 = 1;

/// Payload kind embedded inside a `*.radon` package.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayloadKind {
    /// Native shared library (`.so` / `.dll` / `.dylib`).
    Native = 0,
    /// WebAssembly module (`.wasm`).
    Wasm = 1,
}

/// Self-contained `*.radon` package archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RadonPackage {
    /// Target `RADON_ABI_VERSION`.
    pub abi_version: u32,
    /// Supported host node bitflags (`targets::*`).
    pub target_nodes: u32,
    /// Required host capability bitflags.
    pub capabilities: u32,
    /// Embedded payload kind.
    pub payload_kind: PayloadKind,
    /// Plugin identifier.
    pub id: String,
    /// Plugin version string.
    pub version: String,
    /// Optional target OS filter (empty = any).
    pub target_os: String,
    /// Optional target arch filter (empty = any).
    pub target_arch: String,
    /// Raw native or WASM payload bytes.
    pub payload: Vec<u8>,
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

impl RadonPackage {
    /// Encodes this package into a self-contained `*.radon` byte buffer with trailing FNV-1a checksum.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 + self.payload.len());
        out.extend_from_slice(&RADON_PACKAGE_MAGIC);
        out.extend_from_slice(&RADON_PACKAGE_FORMAT_VERSION.to_le_bytes());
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

    /// Decodes and checksum-verifies a `*.radon` package from `bytes`.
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
        if fmt_ver != RADON_PACKAGE_FORMAT_VERSION {
            return Err("unsupported .radon package format version");
        }
        let abi_version = u32::from_le_bytes([body[6], body[7], body[8], body[9]]);
        let target_nodes = u32::from_le_bytes([body[10], body[11], body[12], body[13]]);
        let capabilities = u32::from_le_bytes([body[14], body[15], body[16], body[17]]);
        let payload_kind = match body[18] {
            0 => PayloadKind::Native,
            1 => PayloadKind::Wasm,
            _ => return Err("unknown .radon payload kind"),
        };
        let mut rest = &body[19..];
        let id = read_str(&mut rest)?.to_owned();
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
            abi_version,
            target_nodes,
            capabilities,
            payload_kind,
            id,
            version,
            target_os,
            target_arch,
            payload: rest.to_vec(),
        })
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

    #[test]
    fn radon_package_roundtrip_and_checksum_validation() {
        let pkg = RadonPackage {
            abi_version: RADON_ABI_VERSION,
            target_nodes: targets::SERVER | targets::PROXY,
            capabilities: targets::SERVER,
            payload_kind: PayloadKind::Wasm,
            id: "custom-worldgen".into(),
            version: "0.1.0".into(),
            target_os: String::new(),
            target_arch: String::new(),
            payload: b"\0asm\x01\x00\x00\x00".to_vec(),
        };
        let encoded = pkg.encode();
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

        let mut corrupt = encoded;
        corrupt[0] = b'X';
        assert!(RadonPackage::decode(&corrupt).is_err());
    }
}
