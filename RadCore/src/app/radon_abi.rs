//! Versioned C-ABI contract shared across `RadServer`, `RadProxy`, and `RadLimbo`.
//!
//! Stage 1b dedupe: the `#[repr(C)]` structs that used to be defined here
//! now live in `radon_abi::host` (Stage 1a of the RadON consolidation).
//! This module is a thin re-export shim so existing
//! `crate::app::radon_abi::*` / `rad_core::radon_abi::*` paths keep working.

pub use radon_abi::host::{
    RAD_API_VERSION, RADON_HOST_API_VERSION, RadonHostHandle, RadonHostVTable,
    RadonLifecycleVTable, RadonPluginDescriptor, RadonStrView, capabilities,
};
