//! Guest-side system interface helpers for Horizon compatibility.
//!
//! This module contains the raw FFI declarations that bridge Horizon guest
//! code into the RadON host. It is intentionally thin: every function is an
//! `extern "C"` declaration against the `"radbyte"` import module, exactly as
//! the Horizon SDK expects its guest modules to link against the host.

use core::ffi::c_int;

// Radon state cookie, opaque to the guest.
pub type RadonHostHandle = *mut core::ffi::c_void;

unsafe extern "C" {
    /// Retrieve host configuration as a UTF-8 string.
    pub fn rad_get_config(name_ptr: *const u8, name_len: i32, out_ptr: *mut u8, out_cap: i32) -> i32;

    /// Send a chat message to a player (empty username = broadcast).
    pub fn rad_send_chat(player_ptr: *const u8, player_len: i32, msg_ptr: *const u8, msg_len: i32) -> i32;

    /// Broadcast chat to all players.
    pub fn rad_broadcast_chat(msg_ptr: *const u8, msg_len: i32) -> i32;

    /// Teleport a player to absolute coordinates.
    pub fn rad_teleport_player(x: f64, y: f64, z: f64) -> i32;

    /// Set a block state at coordinates.
    pub fn rad_set_block(x: i32, y: i32, z: i32, state_id: i32) -> i32;

    /// Resolve a block name to its default state id.
    pub fn rad_resolve_block(name_ptr: *const u8, name_len: i32) -> i32;

    /// Read a radon config file into the provided buffer.
    pub fn rad_read_radonfig(name_ptr: *const u8, name_len: i32, out_ptr: *mut u8, out_cap: i32) -> i32;

    /// Log a message through the host logger (level: 0 info, 1 warn, 2 error).
    pub fn rad_log(level: i32, msg_ptr: *const u8, msg_len: i32) -> i32;
}
