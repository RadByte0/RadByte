//! Host-side abstractions for Horizon guests.
//!
//! This module wraps the raw `rad_*` imports from [`sys`] in a small, safe
//! Rust surface that the generated `horizon_mod!` glue calls into. It mirrors
//! the host capabilities that RadON currently exposes to WASM guests:
//! chat, teleport, block placement, config reads and logging.

use crate::sys;

/// Result of a host call, mirroring the RadON action enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostResult {
    /// The host processed the request successfully.
    Ok,
    /// The guest requested denial of the action (used by cancellable hooks).
    Cancel,
}

/// Convert a RadON host return code into a host result.
pub fn from_i32(code: i32) -> HostResult {
    match code {
        0 => HostResult::Ok,
        _ => HostResult::Cancel,
    }
}

/// Wrapper around the raw host handle passed to `radon_native_init`.
#[derive(Debug, Clone, Copy)]
pub struct HostHandle(pub *const std::os::raw::c_void);

impl HostHandle {
    /// Create a new handle from an opaque pointer.
    pub fn new(ptr: *const std::os::raw::c_void) -> Self {
        Self(ptr)
    }

    /// Raw pointer value.
    pub fn as_ptr(self) -> *const std::os::raw::c_void {
        self.0
    }
}

impl Default for HostHandle {
    fn default() -> Self {
        Self(std::ptr::null())
    }
}

/// Server-side host handle exposed to Horizon guests.
///
/// This mirrors the subset of `RadonHost` that is safe to expose to WASM
/// guests: chat, teleport, block placement, config reads and logging.
#[derive(Debug, Clone, Copy)]
pub struct ServerHost {
    handle: HostHandle,
}

impl ServerHost {
    /// Create a new host handle from a raw pointer obtained via
    /// `radon_native_init`.
    pub fn new(handle: HostHandle) -> Self {
        Self { handle }
    }

    /// Send a chat message to a player (empty username = broadcast).
    pub fn broadcast_chat(&self, text: &str) {
        unsafe {
            crate::sys::rad_broadcast_chat(text.as_ptr(), text.len() as i32);
        }
    }

    /// Send a chat message to a specific player.
    pub fn tell(&self, player: &str, text: &str) {
        unsafe {
            crate::sys::rad_send_chat(
                player.as_ptr(),
                player.len() as i32,
                text.as_ptr(),
                text.len() as i32,
            );
        }
    }

    /// Set a block state at absolute coordinates.
    pub fn set_block(&self, x: i32, y: i32, z: i32, state_id: i32) -> i32 {
        unsafe { crate::sys::rad_set_block(x, y, z, state_id) }
    }

    /// Read a radon config value into a buffer.
    pub fn read_config(&self, name: &str, out: &mut [u8]) -> i32 {
        unsafe {
            crate::sys::rad_read_radonfig(
                name.as_ptr(),
                name.len() as i32,
                out.as_mut_ptr(),
                out.len() as i32,
            )
        }
    }

    /// Log a message through the host logger.
    pub fn log_info(&self, msg: &str) {
        unsafe {
            crate::sys::rad_log(0, msg.as_ptr(), msg.len() as i32);
        }
    }

    /// Log a warning through the host logger.
    pub fn log_warn(&self, msg: &str) {
        unsafe {
            crate::sys::rad_log(1, msg.as_ptr(), msg.len() as i32);
        }
    }

    /// Log an error message through the host logger.
    pub fn log_error(&self, msg: &str) {
        unsafe {
            crate::sys::rad_log(2, msg.as_ptr(), msg.len() as i32);
        }
    }
}

/// Shim host wrapper used by the `horizon_mod!` macro.
///
/// This is a thin wrapper around [`ServerHost`] that provides the same
/// interface but is `Clone` so it can be stored in `OnceLock` state within
/// guest modules.
#[derive(Clone, Copy)]
pub struct ShimHost {
    handle: HostHandle,
}

impl ShimHost {
    pub fn new(handle: HostHandle) -> Self {
        Self { handle }
    }

    pub fn broadcast_chat(&self, text: &str) {
        unsafe {
            crate::sys::rad_broadcast_chat(text.as_ptr(), text.len() as i32);
        }
    }

    pub fn tell(&self, player: &str, text: &str) {
        unsafe {
            crate::sys::rad_send_chat(
                player.as_ptr(),
                player.len() as i32,
                text.as_ptr(),
                text.len() as i32,
            );
        }
    }

    pub fn set_block(&self, x: i32, y: i32, z: i32, state_id: i32) -> i32 {
        unsafe { crate::sys::rad_set_block(x, y, z, state_id) }
    }

    pub fn log_info(&self, msg: &str) {
        unsafe {
            crate::sys::rad_log(0, msg.as_ptr(), msg.len() as i32);
        }
    }

    pub fn log_warn(&self, msg: &str) {
        unsafe {
            crate::sys::rad_log(1, msg.as_ptr(), msg.len() as i32);
        }
    }
}
