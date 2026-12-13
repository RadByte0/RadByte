//! Versioned C-ABI contract shared across `RadServer`, `RadProxy`, and `RadLimbo`.

use std::ffi::c_void;

/// Current stable `RadAPI` major version.
pub const RAD_API_VERSION: u32 = 1;

/// Host capability bitflags advertised by a `RadByte` launcher.
pub mod capabilities {
    /// Host is a `RadServer` instance.
    pub const SERVER: u32 = 1 << 0;
    /// Host is a `RadProxy` instance.
    pub const PROXY: u32 = 1 << 1;
    /// Host is a `RadLimbo` instance.
    pub const LIMBO: u32 = 1 << 2;
}

/// Opaque host handle passed to native `.so`/`.dll` Radons.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RadonHostHandle {
    /// Opaque host pointer.
    pub ptr: *mut c_void,
}

/// Non-owning UTF-8 string view across the C ABI.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RadonStrView {
    /// Pointer to UTF-8 bytes (may be null when `len == 0`).
    pub ptr: *const u8,
    /// Byte length.
    pub len: usize,
}

impl RadonStrView {
    /// Creates a [`RadonStrView`] from a Rust `&str`.
    #[must_use]
    pub const fn from_str(s: &str) -> Self {
        Self {
            ptr: s.as_ptr(),
            len: s.len(),
        }
    }

    /// Converts this view back to a `&str` if non-null and valid UTF-8.
    ///
    /// # Safety
    /// `self.ptr` must be valid for `self.len` bytes for the returned lifetime.
    #[must_use]
    pub unsafe fn as_str<'a>(&self) -> &'a str {
        // Sanity cap mirroring v26_3 `read_utf8_slice` / RadON abi:
        // a corrupt length must never form a huge slice (plan 3.10).
        const MAX_RADON_STR_VIEW_LEN: usize = 16 * 1024 * 1024;
        if self.ptr.is_null() || self.len == 0 || self.len > MAX_RADON_STR_VIEW_LEN {
            return "";
        }
        let bytes = unsafe { std::slice::from_raw_parts(self.ptr, self.len) };
        std::str::from_utf8(bytes).unwrap_or("")
    }
}

/// Versioned plugin metadata descriptor.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RadonPluginDescriptor {
    /// Size of this struct in bytes (`size_of::<Self>()`).
    pub struct_size: u32,
    /// Target `RadAPI` version (`RAD_API_VERSION`).
    pub api_version: u32,
    /// Required/supported host capability bitflags (`capabilities::*`).
    pub capabilities: u32,
    /// Plugin identifier.
    pub id: RadonStrView,
    /// Plugin semantic version string.
    pub version: RadonStrView,
}

/// Versioned host function table passed to native Radons.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RadonHostVTable {
    /// Size of this struct in bytes (`size_of::<Self>()`).
    pub struct_size: u32,
    /// Host `RadAPI` version (`RAD_API_VERSION`).
    pub api_version: u32,
    /// Host capability bitflags (`capabilities::*`).
    pub capabilities: u32,
    /// Sends a chat message to `player` (or broadcasts if `player.len == 0`).
    pub send_chat: Option<
        unsafe extern "C" fn(host: RadonHostHandle, player: RadonStrView, msg: RadonStrView),
    >,
    /// Kicks `player` with `reason`.
    pub kick_player: Option<
        unsafe extern "C" fn(host: RadonHostHandle, player: RadonStrView, reason: RadonStrView),
    >,
    /// Registers a chat command name with the host.
    pub register_command:
        Option<unsafe extern "C" fn(host: RadonHostHandle, command: RadonStrView)>,
    /// Reads `radonfigs/<name>.toml` into `out_buf`, returning bytes written (or 0 if missing).
    pub read_radonfig: Option<
        unsafe extern "C" fn(
            host: RadonHostHandle,
            name: RadonStrView,
            out_ptr: *mut u8,
            out_cap: usize,
        ) -> usize,
    >,
    /// Logs a message at `level` (`0 = info`, `1 = warn`, `2 = error`).
    pub log: Option<unsafe extern "C" fn(host: RadonHostHandle, level: u8, msg: RadonStrView)>,
}

/// Versioned lifecycle & event callback table exported by native Radons.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RadonLifecycleVTable {
    /// Size of this struct in bytes (`size_of::<Self>()`).
    pub struct_size: u32,
    /// Target `RadAPI` version (`RAD_API_VERSION`).
    pub api_version: u32,
    /// Called when the Radon is loaded.
    pub on_load:
        Option<unsafe extern "C" fn(host: RadonHostHandle, vtable: *const RadonHostVTable)>,
    /// Called on `reload` (`rp reload` / `rs reload` / `rl reload`).
    pub on_reload:
        Option<unsafe extern "C" fn(host: RadonHostHandle, vtable: *const RadonHostVTable)>,
    /// Called before the Radon is unloaded or the host shuts down.
    pub on_shutdown: Option<unsafe extern "C" fn(host: RadonHostHandle)>,
    /// Called when a player joins.
    pub on_player_join: Option<unsafe extern "C" fn(host: RadonHostHandle, username: RadonStrView)>,
    /// Called when a player leaves.
    pub on_player_leave:
        Option<unsafe extern "C" fn(host: RadonHostHandle, username: RadonStrView)>,
    /// Called when a player executes a chat command; return `true` if handled.
    pub on_chat_command: Option<
        unsafe extern "C" fn(
            host: RadonHostHandle,
            username: RadonStrView,
            command: RadonStrView,
        ) -> bool,
    >,
    /// Called on status ping.
    pub on_status_ping:
        Option<unsafe extern "C" fn(host: RadonHostHandle, remote_ip: RadonStrView)>,
}
