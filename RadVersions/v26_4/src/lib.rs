//! Minecraft **26.4** version package skeleton (Wave 18).
//!
//! Layering contract (see `docs/plans/MULTIVERSION_DESIGN.md`): version
//! packages sit on top of `rad-world` (anvil/light/worldgen types) and
//! `rad-core` (wire protocol); the server loads the package matching
//! the negotiated protocol version. 26.3 (`rad-version-26-3`) remains
//! the production cdylib until the 26.4 packet/registry surface is
//! implemented from Mojang `--reports` data (Wave 11 provenance plan A)
//! and golden parity exists — this crate is deliberately a plain `lib`
//! until then (no cdylib/mimalloc surface to keep green prematurely).

/// Target Minecraft version string.
pub const MC_VERSION: &str = "26.4";
/// Java wire protocol of the target version (public version pin;
/// re-confirm from Mojang `--reports` before implementing packets).
pub const PROTOCOL_VERSION: i32 = 778;
/// Data version of the target release (public version pin; same caveat).
pub const DATA_VERSION: i32 = 5136;

/// Shared world infrastructure (anvil/light) used by every version package.
pub use rad_world::{anvil, light, worldgen};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skeleton_pins_and_reexports() {
        assert_eq!(MC_VERSION, "26.4");
        assert_eq!(PROTOCOL_VERSION, 778);
        // rad-world surface is reachable through the re-exports.
        let _ = core::any::TypeId::of::<crate::worldgen::DimensionId>();
    }
}
