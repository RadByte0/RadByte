//! Host-side abstractions for Horizon guests.
//!
//! This module wraps the raw `rad_*` imports from [`crate::sys`] in a small,
//! safe Rust surface that the generated `horizon_mod!` glue and mod hooks call
//! into. It mirrors the host capabilities that RadON currently exposes to
//! WASM guests: chat, teleport, block placement, config reads and username
//! reads.

use crate::sys;

/// Server-side host handle exposed to Horizon guests.
///
/// The handle is zero-sized: RadON WASM host imports are module-global
/// functions, not calls through a per-instance vtable (the native ABI uses
/// [`crate::native`] instead). It is `Copy` so hooks can pass it around
/// freely.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ServerHost;

impl ServerHost {
    /// Creates a host handle.
    pub const fn new() -> Self {
        Self
    }

    /// Reads the username of the player that triggered the current hook
    /// (empty outside a player hook).
    pub fn username(&self) -> String {
        sys::username()
    }

    /// Reads the current radon's TOML config (`radonfigs/<name>.toml`).
    pub fn config(&self) -> String {
        sys::config()
    }

    /// Sends a chat message to the triggering player.
    pub fn send_chat(&self, text: &str) {
        sys::send_chat(text);
    }

    /// Broadcasts a chat message to every connected player.
    pub fn broadcast_chat(&self, text: &str) {
        sys::broadcast_chat(text);
    }

    /// Teleports the triggering player to absolute coordinates.
    pub fn teleport_player(&self, x: f64, y: f64, z: f64) {
        sys::teleport_player(x, y, z);
    }

    /// Sets a block state at absolute coordinates.
    ///
    /// The host validates coordinates and state ids and silently drops
    /// invalid requests, so there is no status to report.
    pub fn set_block(&self, x: i32, y: i32, z: i32, state_id: i32) {
        sys::set_block(x, y, z, state_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Off-wasm the imports are inert stubs, so every wrapper must return
    /// defaults without panicking.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn host_wrappers_are_safe_no_ops_off_wasm() {
        let host = ServerHost::new();
        assert!(host.username().is_empty());
        assert!(host.config().is_empty());
        host.send_chat("hello");
        host.broadcast_chat("hello everyone");
        host.teleport_player(0.5, 64.0, 0.5);
        host.set_block(0, 64, 0, 1);
    }
}
