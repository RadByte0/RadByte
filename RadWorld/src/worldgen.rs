//! Minimal version-independent worldgen types shared by Anvil and light.
//!
//! Only the types the extracted Anvil/light code depends on live here:
//! [`DimensionId`] (moved verbatim from `rad-version-26-3`'s
//! `world::worldgen`, which re-exports it) and [`OVERWORLD_SECTIONS`]
//! (moved verbatim from `rad-version-26-3`'s `world` module, which also
//! re-exports it). Full terrain generation stays in the version crate —
//! see that crate's Wave 16 notes for the dependency evidence.

use serde::{Deserialize, Serialize};

/// Number of 16x16x16 sections in standard Overworld (`Y = -64..320`).
pub const OVERWORLD_SECTIONS: usize = 24;

/// Minecraft dimension identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum DimensionId {
    /// Standard Overworld (`minecraft:overworld`).
    #[default]
    Overworld = 0,
    /// The Nether (`minecraft:the_nether`).
    Nether = 1,
    /// The End (`minecraft:the_end`).
    End = 2,
}

impl DimensionId {
    /// Parses a dimension name (`overworld`, `nether`, `end`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "overworld" | "minecraft:overworld" | "0" => Some(Self::Overworld),
            "nether" | "the_nether" | "minecraft:the_nether" | "1" => Some(Self::Nether),
            "end" | "the_end" | "minecraft:the_end" | "2" => Some(Self::End),
            _ => None,
        }
    }

    /// Returns the Minecraft resource location for this dimension.
    #[must_use]
    pub const fn resource_name(self) -> &'static str {
        match self {
            Self::Overworld => "minecraft:overworld",
            Self::Nether => "minecraft:the_nether",
            Self::End => "minecraft:the_end",
        }
    }

    /// Returns the numeric `dimension_type` registry index matching `minimal_777_registries()`.
    #[must_use]
    pub const fn type_id(self) -> i32 {
        match self {
            Self::Overworld => 0,
            Self::Nether => 1,
            Self::End => 2,
        }
    }

    /// Lowest Y of this dimension's section window (Overworld `-64`,
    /// Nether/End `0`).
    #[must_use]
    pub const fn min_y(self) -> i32 {
        match self {
            Self::Overworld => -64,
            Self::Nether | Self::End => 0,
        }
    }

    /// Height in blocks of this dimension's section window (Overworld
    /// `384`, Nether/End `256`).
    #[must_use]
    pub const fn height(self) -> i32 {
        match self {
            Self::Overworld => 384,
            Self::Nether | Self::End => 256,
        }
    }

    /// Returns the Anvil subdirectory relative to `world_dir` (`None` for Overworld).
    #[must_use]
    pub const fn anvil_subdir(self) -> Option<&'static str> {
        match self {
            Self::Overworld => None,
            Self::Nether => Some("DIM-1"),
            Self::End => Some("DIM1"),
        }
    }
}
