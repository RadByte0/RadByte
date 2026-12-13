//! Minimal-dependency `#[repr(C)]` ABI contract for `RadON` plugins
//! (`sha2` only, for `.radon` package digests).
//!
//! Besides the `RadonHeader`/`*.radon` package contract below, this crate
//! hosts the native host contract ([`host`]: `RadonHost` handle/vtable,
//! capability bitflags, [`RadonPlugin`] lifecycle trait) and the WASM guest
//! SDK ([`wasm`]) moved here from the former `RadAPI` crate in Stage 1a of
//! the RadON consolidation. Layouts and the `"radbyte"` WASM import
//! signatures are unchanged.

#![warn(missing_docs)]

pub mod host;
pub mod package;
pub mod wasm;

pub use host::{
    RAD_API_VERSION, RADON_HOST_API_VERSION, RadonHost, RadonHostHandle, RadonHostVTable,
    RadonLifecycleVTable, RadonPlugin, RadonPluginDescriptor, RadonStrView, capabilities,
};

/// Legacy `v1` path shim mirroring the former `RadAPI` `v1` surface for the
/// host/wasm contracts that moved in Stage 1a (`radon_abi::v1::wasm`,
/// `radon_abi::v1::{RadonHost, capabilities, RAD_API_VERSION, API_VERSION}`),
/// so hosts migrating off `RadAPI` can mechanical-replace the path prefix.
/// The `ProxyRadon`/`ServerRadon` traits did *not* move here (Stage 1b):
/// `ProxyRadon` depends on `rad-core` packet types, which this
/// zero-dependency crate must not pull in.
pub mod v1 {
    pub use crate::host::{
        RAD_API_VERSION, RADON_HOST_API_VERSION, RadonHost, RadonHostHandle, RadonHostVTable,
        RadonLifecycleVTable, RadonPlugin, RadonPluginDescriptor, RadonStrView, capabilities,
    };
    pub use crate::wasm;

    /// Current legacy-v1 host API version (== [`RADON_HOST_API_VERSION`]).
    pub const API_VERSION: u32 = RADON_HOST_API_VERSION;
}

/// Current `RadON` C-ABI version.
pub const RADON_ABI_VERSION: u32 = 1;

/// Opaque 64-bit host/entity/player handle (never a raw internal pointer).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Handle(pub u64);

/// Non-owning immutable byte slice across the C ABI.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RadSlice {
    /// Pointer to bytes (may be null when `len == 0`).
    pub ptr: *const u8,
    /// Byte length.
    pub len: usize,
}

impl RadSlice {
    /// Creates a [`RadSlice`] from a Rust `&str`.
    #[must_use]
    pub const fn from_str(s: &str) -> Self {
        Self {
            ptr: s.as_ptr(),
            len: s.len(),
        }
    }

    /// Converts this slice to `&str` if non-null and valid UTF-8.
    ///
    /// Slices longer than `16 MiB` are treated as empty without being
    /// dereferenced, mirroring the `read_utf8_slice` sanity cap in the
    /// version-library ABI so a bogus claimed length cannot drive an
    /// out-of-bounds read.
    ///
    /// # Safety
    /// `self.ptr` must be valid for `self.len` bytes for the returned lifetime.
    #[must_use]
    pub unsafe fn as_str<'a>(&self) -> &'a str {
        if self.ptr.is_null() || self.len == 0 || self.len > 16 * 1024 * 1024 {
            return "";
        }
        let bytes = unsafe { std::slice::from_raw_parts(self.ptr, self.len) };
        std::str::from_utf8(bytes).unwrap_or("")
    }
}

/// Non-owning mutable byte slice across the C ABI.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RadMutSlice {
    /// Pointer to mutable bytes.
    pub ptr: *mut u8,
    /// Byte length.
    pub len: usize,
}

/// Control-flow decision returned by `RadON` packet/event hooks.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    /// Continue normal processing without modification.
    Pass = 0,
    /// Continue processing using the mutated buffer/state.
    Edit = 1,
    /// Cancel/drop the packet or event immediately.
    Stop = 2,
}

/// Bitmask of hooks implemented by a `RadON` plugin.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HookMask(pub u64);

impl HookMask {
    /// Inbound packet interceptor hook.
    pub const PACKET_INBOUND: Self = Self(1 << 0);
    /// Outbound packet interceptor hook.
    pub const PACKET_OUTBOUND: Self = Self(1 << 1);
    /// Cancellable block break hook.
    pub const BLOCK_BREAK: Self = Self(1 << 2);
    /// Cancellable block place hook.
    pub const BLOCK_PLACE: Self = Self(1 << 3);
    /// Cancellable entity damage hook.
    pub const ENTITY_DAMAGE: Self = Self(1 << 4);
    /// 20 TPS tick callback.
    pub const TICK: Self = Self(1 << 5);
    /// Custom chunk worldgen provider.
    pub const WORLDGEN: Self = Self(1 << 6);
}

/// Target launcher node bitflags.
pub mod targets {
    /// `RadServer` launcher.
    pub const SERVER: u32 = 1 << 0;
    /// `RadProxy` launcher.
    pub const PROXY: u32 = 1 << 1;
    /// `RadLimbo` launcher.
    pub const LIMBO: u32 = 1 << 2;
}

/// Append-only `#[repr(C)]` metadata header exported by every `RadON` plugin.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RadonHeader {
    /// Target `RADON_ABI_VERSION`.
    pub abi_version: u32,
    /// `size_of::<RadonHeader>()` for append-only compatibility checks.
    pub struct_size: u32,
    /// Supported host node bitflags (`targets::*`).
    pub target_nodes: u32,
    /// Required host capability bitflags.
    pub capabilities: u32,
    /// Implemented hook bitflags (`HookMask`).
    pub hook_mask: HookMask,
    /// Optional target OS filter (empty = any).
    pub target_os: RadSlice,
    /// Optional target arch filter (empty = any).
    pub target_arch: RadSlice,
    /// Plugin identifier.
    pub id: RadSlice,
    /// Plugin version string.
    pub version: RadSlice,
}

/// Validates that `header` is compatible with the host node, capabilities, OS, and arch.
///
/// # Safety
/// `header.target_os` and `header.target_arch` must point to valid UTF-8 for this call.
pub unsafe fn check_compatibility(
    header: &RadonHeader,
    host_node: u32,
    host_caps: u32,
    host_os: &str,
    host_arch: &str,
) -> Result<(), &'static str> {
    if header.abi_version != RADON_ABI_VERSION {
        return Err("incompatible RadON ABI version");
    }
    if (header.struct_size as usize) < std::mem::size_of::<RadonHeader>() {
        return Err("incompatible RadonHeader struct_size");
    }
    if (header.target_nodes & host_node) == 0 {
        return Err("RadON does not target this launcher node");
    }
    if (header.capabilities & host_caps) != header.capabilities {
        return Err("host lacks required RadON capabilities");
    }
    let req_os = unsafe { header.target_os.as_str() };
    if !req_os.is_empty() && req_os != host_os {
        return Err("RadON target_os mismatch");
    }
    let req_arch = unsafe { header.target_arch.as_str() };
    if !req_arch.is_empty() && req_arch != host_arch {
        return Err("RadON target_arch mismatch");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_layout_and_offsets_are_stable() {
        assert_eq!(std::mem::offset_of!(RadonHeader, abi_version), 0);
        assert_eq!(std::mem::offset_of!(RadonHeader, struct_size), 4);
        assert_eq!(std::mem::offset_of!(RadonHeader, target_nodes), 8);
        assert_eq!(std::mem::offset_of!(RadonHeader, capabilities), 12);
        assert_eq!(std::mem::offset_of!(RadonHeader, hook_mask), 16);
    }

    #[test]
    fn check_compatibility_rejects_mismatched_node_os_or_arch() {
        let header = RadonHeader {
            abi_version: RADON_ABI_VERSION,
            struct_size: std::mem::size_of::<RadonHeader>() as u32,
            target_nodes: targets::SERVER,
            capabilities: targets::SERVER,
            hook_mask: HookMask::TICK,
            target_os: RadSlice::from_str("linux"),
            target_arch: RadSlice::from_str("x86_64"),
            id: RadSlice::from_str("demo"),
            version: RadSlice::from_str("0.1.0"),
        };
        unsafe {
            assert!(
                check_compatibility(&header, targets::SERVER, targets::SERVER, "linux", "x86_64")
                    .is_ok()
            );
            assert!(
                check_compatibility(&header, targets::PROXY, targets::PROXY, "linux", "x86_64")
                    .is_err()
            );
            assert!(
                check_compatibility(
                    &header,
                    targets::SERVER,
                    targets::SERVER,
                    "windows",
                    "x86_64"
                )
                .is_err()
            );
            assert!(
                check_compatibility(
                    &header,
                    targets::SERVER,
                    targets::SERVER,
                    "linux",
                    "aarch64"
                )
                .is_err()
            );
        }
    }

    #[test]
    fn slice_as_str_rejects_oversized_len_without_dereferencing() {
        let slice = RadSlice {
            ptr: b"x".as_ptr(),
            len: 16 * 1024 * 1024 + 1,
        };
        // SAFETY: the oversized length is rejected before any dereference.
        assert_eq!(unsafe { slice.as_str() }, "");
        let ok = RadSlice::from_str("demo");
        assert_eq!(unsafe { ok.as_str() }, "demo");
    }
}
