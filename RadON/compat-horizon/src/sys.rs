//! Guest-side system interface helpers for Horizon compatibility.
//!
//! This module is the single FFI boundary between the shim and the RadON WASM
//! host. The raw `extern "C"` declarations mirror exactly the host functions
//! registered by the RadON server host in the `"radbyte"` import namespace;
//! the safe wrappers below are what the rest of the crate (and the generated
//! guest glue) calls.
//!
//! The hook host set is deliberately small:
//!
//! | Import | Signature |
//! |---|---|
//! | `rad_get_username` | `(ptr: i32, max_len: i32) -> i32` |
//! | `rad_get_config` | `(ptr: i32, max_len: i32) -> i32` |
//! | `rad_send_chat` | `(ptr: i32, len: i32)` |
//! | `rad_broadcast_chat` | `(ptr: i32, len: i32)` |
//! | `rad_teleport_player` | `(x: f64, y: f64, z: f64)` |
//! | `rad_set_block` | `(x: i32, y: i32, z: i32, state_id: i32)` |
//!
//! Worldgen guests may additionally import
//! `rad_resolve_block(name_ptr: i32, name_len: i32) -> i32` (feature
//! `worldgen`). It is the *only* import the worldgen linker registers, so a
//! module that mixes it with the hook imports cannot register as a worldgen
//! guest.

/// Size of the stack buffer used to receive host strings.
const STRING_BUF_LEN: usize = 512;

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "radbyte")]
unsafe extern "C" {
    /// Writes the triggering player's username into guest memory.
    fn rad_get_username(ptr: i32, max_len: i32) -> i32;

    /// Writes the current radon's TOML config into guest memory.
    fn rad_get_config(ptr: i32, max_len: i32) -> i32;

    /// Sends a chat message to the triggering player.
    fn rad_send_chat(ptr: i32, len: i32);

    /// Broadcasts a chat message to every connected player.
    fn rad_broadcast_chat(ptr: i32, len: i32);

    /// Teleports the triggering player to absolute coordinates.
    fn rad_teleport_player(x: f64, y: f64, z: f64);

    /// Sets a block state at absolute coordinates.
    fn rad_set_block(x: i32, y: i32, z: i32, state_id: i32);

    /// Resolves a block name to its default state id (`-1` when unknown).
    /// Registered only by the worldgen linker.
    #[cfg(feature = "worldgen")]
    fn rad_resolve_block(name_ptr: i32, name_len: i32) -> i32;
}

/// Reads a host string with a caller-provided reader `(ptr, cap) -> written`.
fn read_string(reader: impl FnOnce(i32, i32) -> i32) -> String {
    let mut buf = [0u8; STRING_BUF_LEN];
    let written = reader(buf.as_mut_ptr() as i32, buf.len() as i32);
    if written <= 0 {
        return String::new();
    }
    let len = (written as usize).min(buf.len());
    String::from_utf8_lossy(&buf[..len]).into_owned()
}

/// Reads the triggering player's username (empty outside a player hook).
pub fn username() -> String {
    read_string(|ptr, cap| {
        #[cfg(target_arch = "wasm32")]
        // SAFETY: `ptr` points at a stack buffer of `cap` writable bytes in
        // guest linear memory for the duration of the host call.
        unsafe {
            rad_get_username(ptr, cap)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = (ptr, cap);
            0
        }
    })
}

/// Reads the current radon's TOML config (`radonfigs/<name>.toml`).
pub fn config() -> String {
    read_string(|ptr, cap| {
        #[cfg(target_arch = "wasm32")]
        // SAFETY: `ptr` points at a stack buffer of `cap` writable bytes in
        // guest linear memory for the duration of the host call.
        unsafe {
            rad_get_config(ptr, cap)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = (ptr, cap);
            0
        }
    })
}

/// Sends a chat message to the triggering player.
pub fn send_chat(text: &str) {
    #[cfg(target_arch = "wasm32")]
    // SAFETY: `text` is a live Rust slice, so its pointer is valid for
    // `text.len()` bytes in guest linear memory.
    unsafe {
        rad_send_chat(text.as_ptr() as i32, text.len() as i32);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = text;
    }
}

/// Broadcasts a chat message to every connected player.
pub fn broadcast_chat(text: &str) {
    #[cfg(target_arch = "wasm32")]
    // SAFETY: `text` is a live Rust slice, so its pointer is valid for
    // `text.len()` bytes in guest linear memory.
    unsafe {
        rad_broadcast_chat(text.as_ptr() as i32, text.len() as i32);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = text;
    }
}

/// Teleports the triggering player to absolute coordinates.
pub fn teleport_player(x: f64, y: f64, z: f64) {
    #[cfg(target_arch = "wasm32")]
    // SAFETY: plain numeric arguments; no pointers cross the FFI boundary.
    unsafe {
        rad_teleport_player(x, y, z);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (x, y, z);
    }
}

/// Sets a block state at absolute coordinates.
///
/// The host validates coordinates and state IDs and silently drops invalid
/// requests, so this returns no status.
pub fn set_block(x: i32, y: i32, z: i32, state_id: i32) {
    #[cfg(target_arch = "wasm32")]
    // SAFETY: plain integer arguments; no pointers cross the FFI boundary.
    unsafe {
        rad_set_block(x, y, z, state_id);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (x, y, z, state_id);
    }
}

/// Resolves a block name (for example `"minecraft:bedrock"`) to its default
/// state id, or `-1` when the name is unknown.
///
/// Only worldgen guests may call this: the hook linker does not register
/// `rad_resolve_block`, so a hook guest importing it fails instantiation.
#[cfg(feature = "worldgen")]
pub fn resolve_block(name: &str) -> i32 {
    #[cfg(target_arch = "wasm32")]
    // SAFETY: `name` is a live Rust slice, so its pointer is valid for
    // `name.len()` bytes in guest linear memory.
    unsafe {
        rad_resolve_block(name.as_ptr() as i32, name.len() as i32)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = name;
        -1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_string_helpers_are_empty_off_wasm() {
        assert!(username().is_empty());
        assert!(config().is_empty());
    }
}
