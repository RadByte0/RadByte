//! Zero-disconnect binary self-upgrade (`UpgradeSnapshot` + live socket handoff).
#![allow(dead_code)]

use std::net::SocketAddr;

use rad_core::packet::login::GameProfileProperty;
use rad_core::security::crypto::MinecraftCipherState;
use serde::{Deserialize, Serialize};

/// Magic header for serialized `UpgradeSnapshot` payloads.
pub const UPGRADE_MAGIC: &[u8; 8] = b"RBPXUP01";

/// Hard cap on a serialized upgrade snapshot (contains the RSA key and
/// live cipher states; never let an untrusted local writer feed an
/// unbounded decode).
pub const MAX_SNAPSHOT_BYTES: usize = 128 * 1024 * 1024;

/// Unguessable 128-bit random token for handoff names, hex-encoded
/// (32 chars) from the OS CSPRNG. Handoff paths must never be
/// predictable (`radproxy-upgrade-<pid>`), or a same-host user can
/// plant/read them.
pub(crate) fn random_token() -> String {
    use std::fmt::Write as _;

    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("OS randomness unavailable for upgrade handoff token");
    let mut token = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(token, "{byte:02x}");
    }
    token
}

/// Snapshot of a bound listener socket.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ListenerSnapshot {
    pub addr: SocketAddr,
    pub raw_fd: i64,
    pub wsa_protocol_info: Vec<u8>,
}

/// Snapshot of an active encrypted/compressed Play session.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SessionSnapshot {
    pub peer_addr: SocketAddr,
    pub username: String,
    pub uuid: [u8; 16],
    /// Authenticated Mojang profile properties retained across a binary hot upgrade.
    #[serde(default)]
    pub properties: Vec<GameProfileProperty>,
    pub target_server: Option<String>,
    pub protocol_version: i32,
    pub client_compression_threshold: Option<i32>,
    pub backend_compression_threshold: Option<i32>,
    pub client_cipher: Option<MinecraftCipherState>,
    pub backend_cipher: Option<MinecraftCipherState>,
    pub client_buf: Vec<u8>,
    pub backend_buf: Vec<u8>,
    pub client_fd: i64,
    pub backend_fd: i64,
    pub client_wsa_protocol_info: Vec<u8>,
    pub backend_wsa_protocol_info: Vec<u8>,
    /// Wire state at export (`0`=Login, `1`=Configuration, `2`=Play).
    #[serde(default = "default_wire_state_play")]
    pub client_state: u8,
    #[serde(default = "default_wire_state_play")]
    pub backend_state: u8,
    /// Last known player position for restart-hold freezing.
    #[serde(default)]
    pub last_pos_x: f64,
    #[serde(default)]
    pub last_pos_y: f64,
    #[serde(default)]
    pub last_pos_z: f64,
    #[serde(default)]
    pub last_pos_yaw: f32,
    #[serde(default)]
    pub last_pos_pitch: f32,
    #[serde(default)]
    pub last_pos_valid: bool,
    /// Chat queued for delivery after the next PlayLogin.
    #[serde(default)]
    pub pending_chat: Option<String>,
    /// Fallback-server return target for auto-return.
    #[serde(default)]
    pub return_target: Option<(String, SocketAddr)>,
    /// Original handshake host/port for transfer fallbacks.
    #[serde(default)]
    pub handshake_host: String,
    #[serde(default)]
    pub handshake_port: u16,
}

const fn default_wire_state_play() -> u8 {
    2
}

/// Complete serialized state handed off across a `RadProxy` binary self-upgrade.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct UpgradeSnapshot {
    pub listeners: Vec<ListenerSnapshot>,
    pub sessions: Vec<SessionSnapshot>,
    #[serde(default)]
    pub rsa_pkcs8_der: Option<Vec<u8>>,
    #[serde(default)]
    pub favicon_data_uri: Option<String>,
}

impl UpgradeSnapshot {
    /// Serializes the snapshot with the `RBPXUP01` magic header.
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        let json = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        let mut out = Vec::with_capacity(UPGRADE_MAGIC.len() + json.len());
        out.extend_from_slice(UPGRADE_MAGIC);
        out.extend_from_slice(&json);
        Ok(out)
    }

    /// Validates the `RBPXUP01` magic header and deserializes the snapshot.
    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() > MAX_SNAPSHOT_BYTES {
            return Err("UpgradeSnapshot exceeds size cap".to_string());
        }
        let rest = bytes
            .strip_prefix(UPGRADE_MAGIC)
            .ok_or_else(|| "invalid UpgradeSnapshot magic".to_string())?;
        serde_json::from_slice(rest).map_err(|e| e.to_string())
    }
}

/// Clears `FD_CLOEXEC` on a Unix file descriptor so it survives `exec`.
#[cfg(unix)]
#[allow(dead_code)]
pub fn clear_cloexec(fd: std::os::unix::io::RawFd) -> std::io::Result<()> {
    let rc = unsafe { libc::fcntl(fd, libc::F_SETFD, 0) };
    if rc < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Creates an anonymous memory-backed FD (`memfd_create` on Linux, unlinked temp file on macOS)
/// with `FD_CLOEXEC` cleared, writes `data` into it, and rewinds to offset 0.
#[cfg(unix)]
#[allow(dead_code)]
pub fn write_snapshot_memfd(data: &[u8]) -> std::io::Result<std::os::unix::io::RawFd> {
    use std::io::{Seek, SeekFrom, Write};
    use std::os::unix::io::IntoRawFd;

    #[cfg(target_os = "linux")]
    let mut file = {
        use std::os::unix::io::FromRawFd;
        let name = c"radproxy_upgrade";
        let fd = unsafe { libc::memfd_create(name.as_ptr(), 0) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        unsafe { std::fs::File::from_raw_fd(fd) }
    };

    #[cfg(not(target_os = "linux"))]
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt;
        // Random name + owner-only mode + create_new: a predictable
        // temp path could be pre-planted/symlinked by another local user.
        let mut opened = None;
        let mut last_err = None;
        for _ in 0..8 {
            let path = std::env::temp_dir().join(format!(
                "radproxy-upgrade-{}-{}.bin",
                std::process::id(),
                random_token()
            ));
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(f) => {
                    let _ = std::fs::remove_file(&path);
                    opened = Some(f);
                    break;
                }
                Err(e) => last_err = Some(e),
            }
        }
        opened.ok_or_else(|| last_err.expect("open attempts exhausted"))?
    };

    file.write_all(data)?;
    file.seek(SeekFrom::Start(0))?;
    let fd = file.into_raw_fd();
    clear_cloexec(fd)?;
    Ok(fd)
}

/// Reads an `UpgradeSnapshot` from `--hot-upgrade-fd <fd>` and closes the FD.
#[cfg(unix)]
#[allow(dead_code)]
pub fn read_snapshot_memfd(fd: std::os::unix::io::RawFd) -> Result<UpgradeSnapshot, String> {
    use std::io::Read;
    use std::os::unix::io::FromRawFd;

    let file = unsafe { std::fs::File::from_raw_fd(fd) };
    let mut buf = Vec::new();
    file.take((MAX_SNAPSHOT_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    UpgradeSnapshot::decode(&buf)
}

/// Duplicates a WinSock2 socket for `target_pid` via `WSADuplicateSocketW`.
#[cfg(windows)]
#[allow(dead_code)]
pub fn duplicate_wsa_socket(
    sock: std::os::windows::io::RawSocket,
    target_pid: u32,
) -> std::io::Result<Vec<u8>> {
    use windows_sys::Win32::Networking::WinSock::{WSADuplicateSocketW, WSAPROTOCOL_INFOW};

    let mut info: WSAPROTOCOL_INFOW = unsafe { std::mem::zeroed() };
    let rc = unsafe { WSADuplicateSocketW(sock as usize, target_pid, &mut info) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let bytes = unsafe {
        std::slice::from_raw_parts(
            (&info as *const WSAPROTOCOL_INFOW).cast::<u8>(),
            std::mem::size_of::<WSAPROTOCOL_INFOW>(),
        )
    };
    Ok(bytes.to_vec())
}

/// Reconstructs a WinSock2 socket from `WSAPROTOCOL_INFOW` bytes via `WSASocketW`.
#[cfg(windows)]
#[allow(dead_code)]
pub fn adopt_wsa_socket(proto_bytes: &[u8]) -> std::io::Result<std::os::windows::io::RawSocket> {
    use windows_sys::Win32::Networking::WinSock::{
        FROM_PROTOCOL_INFO, INVALID_SOCKET, WSA_FLAG_OVERLAPPED, WSAPROTOCOL_INFOW, WSASocketW,
    };

    if proto_bytes.len() != std::mem::size_of::<WSAPROTOCOL_INFOW>() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid WSAPROTOCOL_INFOW size",
        ));
    }
    let mut info: WSAPROTOCOL_INFOW = unsafe { std::mem::zeroed() };
    unsafe {
        std::ptr::copy_nonoverlapping(
            proto_bytes.as_ptr(),
            (&mut info as *mut WSAPROTOCOL_INFOW).cast::<u8>(),
            proto_bytes.len(),
        );
    }
    let sock = unsafe {
        WSASocketW(
            FROM_PROTOCOL_INFO,
            FROM_PROTOCOL_INFO,
            FROM_PROTOCOL_INFO,
            &info,
            0,
            WSA_FLAG_OVERLAPPED,
        )
    };
    if sock == INVALID_SOCKET {
        return Err(std::io::Error::last_os_error());
    }
    Ok(sock as std::os::windows::io::RawSocket)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rad_core::security::crypto::MinecraftCipher;

    #[test]
    fn random_token_is_128_bit_hex_and_unique() {
        let a = random_token();
        let b = random_token();
        assert_eq!(a.len(), 32, "128-bit token hex-encodes to 32 chars");
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn upgrade_snapshot_preserves_aes_cfb8_and_compression_continuity() {
        let secret = [0x42u8; 16];
        let mut client_cipher = MinecraftCipher::new(&secret);
        let mut backend_cipher = MinecraftCipher::new(&secret);

        // Advance cipher state by encrypting/decrypting an odd-length chunk (19 bytes).
        let mut pre = b"hello-pre-upgrade!!".to_vec();
        client_cipher.encrypt(&mut pre);
        backend_cipher.decrypt(&mut pre);
        assert_eq!(&pre, b"hello-pre-upgrade!!");

        let snap = UpgradeSnapshot {
            listeners: vec![ListenerSnapshot {
                addr: "0.0.0.0:30000".parse().unwrap(),
                raw_fd: 3,
                wsa_protocol_info: Vec::new(),
            }],
            sessions: vec![SessionSnapshot {
                peer_addr: "127.0.0.1:55555".parse().unwrap(),
                username: "AnarchByte".into(),
                uuid: [1u8; 16],
                properties: vec![GameProfileProperty {
                    name: "textures".into(),
                    value: "profile-skin".into(),
                    signature: Some("profile-signature".into()),
                }],
                target_server: Some("mayak".into()),
                protocol_version: 777,
                client_compression_threshold: Some(256),
                backend_compression_threshold: Some(256),
                client_cipher: Some(client_cipher.snapshot()),
                backend_cipher: Some(backend_cipher.snapshot()),
                client_buf: vec![1, 2, 3],
                backend_buf: vec![4, 5],
                client_fd: 10,
                backend_fd: 11,
                client_wsa_protocol_info: Vec::new(),
                backend_wsa_protocol_info: Vec::new(),
                client_state: 2,
                backend_state: 2,
                last_pos_x: 1.5,
                last_pos_y: 64.0,
                last_pos_z: -2.5,
                last_pos_yaw: 90.0,
                last_pos_pitch: 0.0,
                last_pos_valid: true,
                pending_chat: Some("welcome back".into()),
                return_target: Some(("lobby".into(), "127.0.0.1:25566".parse().unwrap())),
                handshake_host: "play.example.com".into(),
                handshake_port: 25565,
            }],
            ..Default::default()
        };

        let encoded = snap.encode().unwrap();
        let decoded = UpgradeSnapshot::decode(&encoded).unwrap();
        assert_eq!(decoded, snap);

        // Restore ciphers in the new process and verify stream continuity.
        let mut new_client =
            MinecraftCipher::from_snapshot(decoded.sessions[0].client_cipher.unwrap());
        let mut new_backend =
            MinecraftCipher::from_snapshot(decoded.sessions[0].backend_cipher.unwrap());
        let mut post = b"post-upgrade-packet-payload".to_vec();
        new_client.encrypt(&mut post);
        new_backend.decrypt(&mut post);
        assert_eq!(&post, b"post-upgrade-packet-payload");
    }
}
