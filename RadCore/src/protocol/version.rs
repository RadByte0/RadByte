//! Minecraft protocol version registry and helpers.

use core::fmt;

use serde::{Deserialize, Serialize};

use crate::{MINECRAFT_VERSION, PROTOCOL_VERSION};

/// Describes a Minecraft target version separating network protocol, content tables, and world format.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameVersion {
    /// Human-readable Minecraft version (e.g. `"26.3"`).
    pub game_version: String,
    /// Network protocol ID (e.g. `777`).
    pub protocol_version: i32,
    /// RadByte version-package content schema version.
    pub content_version: u32,
    /// World Anvil/save data version.
    pub world_data_version: i32,
}

impl GameVersion {
    /// Returns the descriptor for Minecraft Java 26.3 (protocol `777`).
    #[must_use]
    pub fn v26_3() -> Self {
        Self {
            game_version: MINECRAFT_VERSION.to_owned(),
            protocol_version: PROTOCOL_VERSION,
            content_version: 1,
            world_data_version: 5023,
        }
    }

    /// Returns the descriptor for Minecraft Java 26.4 (protocol `778`).
    #[must_use]
    pub fn v26_4() -> Self {
        Self {
            game_version: "26.4".to_owned(),
            protocol_version: 778,
            content_version: 1,
            world_data_version: 5136,
        }
    }

    /// Returns the descriptor for Minecraft Java 26.4.1 (protocol `779`).
    #[must_use]
    pub fn v26_4_1() -> Self {
        Self {
            game_version: "26.4.1".to_owned(),
            protocol_version: 779,
            content_version: 1,
            world_data_version: 5141,
        }
    }
}

/// Represents a Minecraft Java Edition network protocol version.
///
/// Designed for forward compatibility: unknown or newer versions are preserved
/// as [`ProtocolVersion::Other`] so proxies and version adapters can inspect or
/// translate them cleanly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProtocolVersion {
    /// Minecraft Java Edition 26.3 (`777`).
    V26_3,
    /// Minecraft Java Edition 26.4 (`778`).
    V26_4,
    /// Minecraft Java Edition 26.4.1 (`779`).
    V26_4_1,
    /// Any other protocol version number.
    Other(i32),
}

impl ProtocolVersion {
    /// Returns the numeric wire protocol version ID.
    #[must_use]
    pub const fn id(self) -> i32 {
        match self {
            Self::V26_3 => PROTOCOL_VERSION,
            Self::V26_4 => 778,
            Self::V26_4_1 => 779,
            Self::Other(id) => id,
        }
    }

    /// Returns a human-readable version name when known.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::V26_3 => MINECRAFT_VERSION,
            Self::V26_4 => "26.4",
            Self::V26_4_1 => "26.4.1",
            Self::Other(_) => "unknown",
        }
    }

    /// Returns `true` if this version matches the native target version (`26.3`).
    #[must_use]
    pub const fn is_supported_native(self) -> bool {
        matches!(self, Self::V26_3)
    }

    /// Returns `true` if this version is recognized by RadByte (26.3–26.4.1).
    #[must_use]
    pub const fn is_known(self) -> bool {
        matches!(self, Self::V26_3 | Self::V26_4 | Self::V26_4_1)
    }
}

impl From<i32> for ProtocolVersion {
    #[inline]
    fn from(value: i32) -> Self {
        match value {
            PROTOCOL_VERSION => Self::V26_3,
            778 => Self::V26_4,
            779 => Self::V26_4_1,
            other => Self::Other(other),
        }
    }
}

impl From<ProtocolVersion> for i32 {
    #[inline]
    fn from(value: ProtocolVersion) -> Self {
        value.id()
    }
}

impl fmt::Display for ProtocolVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::V26_3 => write!(f, "{} ({})", MINECRAFT_VERSION, PROTOCOL_VERSION),
            Self::V26_4 => write!(f, "26.4 (778)"),
            Self::V26_4_1 => write!(f, "26.4.1 (779)"),
            Self::Other(id) => write!(f, "unknown ({id})"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_26_4_family() {
        assert_eq!(ProtocolVersion::from(777), ProtocolVersion::V26_3);
        assert_eq!(ProtocolVersion::from(778), ProtocolVersion::V26_4);
        assert_eq!(ProtocolVersion::from(779), ProtocolVersion::V26_4_1);
        assert_eq!(ProtocolVersion::V26_4.name(), "26.4");
        assert_eq!(ProtocolVersion::V26_4_1.name(), "26.4.1");
        assert_eq!(ProtocolVersion::V26_4.id(), 778);
        assert_eq!(ProtocolVersion::V26_4_1.id(), 779);
        assert!(ProtocolVersion::V26_4.is_known());
        assert!(ProtocolVersion::V26_4_1.is_known());
        assert!(!ProtocolVersion::V26_4.is_supported_native());
        assert!(!ProtocolVersion::Other(780).is_known());
        assert_eq!(ProtocolVersion::V26_4_1.to_string(), "26.4.1 (779)");
    }

    #[test]
    fn game_version_descriptors_match_protocols() {
        let v = GameVersion::v26_4();
        assert_eq!(v.protocol_version, 778);
        assert_eq!(v.world_data_version, 5136);
        let v = GameVersion::v26_4_1();
        assert_eq!(v.protocol_version, 779);
        assert_eq!(v.world_data_version, 5141);
    }
}
