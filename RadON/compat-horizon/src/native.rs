//! Native (in-process) host helpers for Horizon-shaped mods.
//!
//! RadON's native ABI lives in `radon_abi::host`: the host passes a
//! [`RadonHostHandle`] plus a [`RadonHostVTable`] to `radon_native_init`, and
//! the guest calls back through [`RadonHost`]. This module re-exports that
//! surface so a Horizon-shaped mod can reach the native host without a
//! second dependency. It provides no Horizon client API (render, GUI, input):
//! RadON is a server-side host.

pub use radon_abi::Flow as NativeFlow;
pub use radon_abi::{RadonHost, RadonHostHandle, RadonHostVTable};

/// Wraps a raw host handle/vtable pair received by `radon_native_init`.
///
/// Returns `None` when the vtable is null, too small, or targets an
/// unsupported host API version.
///
/// # Safety
/// `vtable` (when non-null) must stay valid for the lifetime of the returned
/// wrapper, and the host behind `handle` must honour the `Send`/`Sync`
/// contract documented on [`RadonHost`].
#[must_use]
pub unsafe fn host_from_raw(
    handle: RadonHostHandle,
    vtable: *const RadonHostVTable,
) -> Option<RadonHost> {
    // SAFETY: the caller guarantees the vtable/handle contract above.
    unsafe { RadonHost::try_from_raw(handle, vtable) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    #[test]
    fn null_vtable_is_rejected() {
        let handle = RadonHostHandle {
            ptr: ptr::null_mut(),
        };
        // SAFETY: a null vtable is explicitly allowed by the contract.
        assert!(unsafe { host_from_raw(handle, ptr::null()) }.is_none());
    }
}
