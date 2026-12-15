//! Version-independent world storage and lighting for RadByte.
//!
//! Extracted from `rad-version-26-3` (Wave 16, spec §7 R-A1): the Anvil
//! `.mca` region/chunk codec ([`anvil`]), the stored-light relight engine
//! ([`light`]), and (Wave 19) the full seeded/vanilla world generation
//! ([`worldgen`]). The 26.3 version crate re-exports these behind its
//! historical `crate::world::*` paths, so existing call sites are unchanged.

#![warn(missing_docs)]

/// Anvil `.mca` region I/O, chunk storage codecs, and chunk packet encoding.
pub mod anvil;
/// Stored per-chunk sky/block light and growth helpers.
#[allow(missing_docs)]
pub mod light;
/// Version-independent world generation: dimension types, block-state
/// palettes, the seeded chunk generator, and the vanilla generators.
pub mod worldgen;

#[cfg(test)]
pub(crate) mod test_support;
