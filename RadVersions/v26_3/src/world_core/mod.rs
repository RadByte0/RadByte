//! Inlined world storage, lighting and generation for the 26.3 package.
//!
//! These modules used to live in the shared `rad-world` crate. Every
//! version package in `RadVersions/` is now fully self-contained, so
//! they live here as `crate::world_core::*`; `crate::world` re-exports
//! them behind their historical paths.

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
