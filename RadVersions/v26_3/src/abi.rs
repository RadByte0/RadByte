//! C ABI exports for the loadable Minecraft Java 26.3 (`protocol 777`) version library.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use rad_core::codec::RawPacket;
use rad_core::logic_abi::{
    ByteView, HostContext, LOGIC_ABI_VERSION, LOGIC_OK, LogicVTable, PlaySessionInit,
};
use rad_core::prelude::Decode;
use rad_core::version_package::{
    LoadedVersionPackage, RAD_VERSION_ABI_VERSION, RAD_VERSION_ERR_BUFFER_TOO_SMALL,
    RAD_VERSION_ERR_INTERNAL, RAD_VERSION_ERR_INVALID_ARG, RAD_VERSION_ERR_NOT_FOUND,
    RAD_VERSION_OK, RadServerStartOptions, RadVersionInfo,
};
use rad_version::MC_26_3;

static ACTIVE_PKG: OnceLock<Arc<LoadedVersionPackage>> = OnceLock::new();
static DLL_GAMEPLAY: Mutex<Option<crate::dll_gameplay::DllGameplayState>> = Mutex::new(None);
static DLL_CONFIG: OnceLock<crate::config::ServerConfig> = OnceLock::new();

/// Stored runtime configuration path (rad.properties) for manual update triggers.
static RUNTIME_CFG_PATH: OnceLock<PathBuf> = OnceLock::new();
/// Stored versions directory path for manual update triggers.
static RUNTIME_VERSIONS_DIR: OnceLock<PathBuf> = OnceLock::new();

fn dll_config() -> &'static crate::config::ServerConfig {
    DLL_CONFIG.get_or_init(|| {
        crate::config::ServerConfig::load_or_create(std::path::Path::new("server.toml"))
            .unwrap_or_else(|_| {
                crate::config::ServerConfig::from_file_struct(
                    toml::from_str("").expect("default ServerConfigFile"),
                )
                .expect("default ServerConfig")
            })
    })
}

pub(crate) fn set_active_package(pkg: Arc<LoadedVersionPackage>) {
    let _ = ACTIVE_PKG.set(pkg);
}

fn active_pkg() -> Option<&'static LoadedVersionPackage> {
    ACTIVE_PKG.get().map(Arc::as_ref)
}

/// Stores the runtime configuration path for use by console commands.
pub(crate) fn set_runtime_paths(cfg_path: &Path, versions_dir: &Path) {
    let _ = RUNTIME_CFG_PATH.set(cfg_path.to_owned());
    let _ = RUNTIME_VERSIONS_DIR.set(versions_dir.to_owned());
}

/// Returns the stored configuration path, if available.
pub(crate) fn runtime_cfg_path() -> Option<&'static PathBuf> {
    RUNTIME_CFG_PATH.get()
}

/// Returns the stored versions directory, if available.
pub(crate) fn runtime_versions_dir() -> Option<&'static PathBuf> {
    RUNTIME_VERSIONS_DIR.get()
}

fn write_fixed_cstr(dst: &mut [u8], s: &str) {
    dst.fill(0);
    let bytes = s.as_bytes();
    let n = bytes.len().min(dst.len().saturating_sub(1));
    dst[..n].copy_from_slice(&bytes[..n]);
}

/// Maximum byte length accepted by [`read_utf8_slice`] (`16 MiB`). Longer
/// inputs are rejected as `None` (callers map that to
/// `RAD_VERSION_ERR_INVALID_ARG`) before any bytes are dereferenced, so an
/// oversized claimed length can never drive an out-of-bounds read here.
const MAX_UTF8_SLICE_LEN: usize = 16 * 1024 * 1024;

unsafe fn read_utf8_slice<'a>(ptr: *const u8, len: usize) -> Option<&'a str> {
    if ptr.is_null() || len == 0 || len > MAX_UTF8_SLICE_LEN {
        return None;
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    std::str::from_utf8(slice).ok()
}

/// Runs an FFI entry-point body under `catch_unwind`, converting a panic
/// into `RAD_VERSION_ERR_INTERNAL` instead of unwinding across the C ABI
/// (which is undefined behaviour).
///
/// Interim note: if the panic occurs while a `DLL_GAMEPLAY` mutex guard is
/// held, the guard drops during unwinding and poisons the `std` mutex.
/// All lock sites in this module already recover via
/// `Err(poisoned) => poisoned.into_inner()`, so later calls keep working
/// (full poison-recovery policy is tracked separately).
fn ffi_guard<F: FnOnce() -> i32>(body: F) -> i32 {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
        Ok(code) => code,
        Err(_) => RAD_VERSION_ERR_INTERNAL,
    }
}

unsafe fn write_out_str(s: &str, out_ptr: *mut u8, out_cap: usize, out_len: *mut usize) -> i32 {
    let bytes = s.as_bytes();
    if !out_len.is_null() {
        unsafe { *out_len = bytes.len() };
    }
    if out_ptr.is_null() || out_cap < bytes.len() {
        return RAD_VERSION_ERR_BUFFER_TOO_SMALL;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_ptr, bytes.len());
    }
    RAD_VERSION_OK
}

/// Returns the C ABI version implemented by this Minecraft version library.
#[unsafe(no_mangle)]
pub extern "C" fn rad_version_abi_version() -> u32 {
    RAD_VERSION_ABI_VERSION
}

/// Returns the Minecraft network protocol version (`777`).
#[unsafe(no_mangle)]
pub extern "C" fn rad_version_protocol_version() -> i32 {
    MC_26_3.protocol_version
}

/// Writes version, protocol, and target metadata into `out`.
///
/// # Safety
/// `out` must be a valid, non-null, properly aligned pointer to [`RadVersionInfo`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rad_version_info(out: *mut RadVersionInfo) -> i32 {
    ffi_guard(|| unsafe { rad_version_info_inner(out) })
}

unsafe fn rad_version_info_inner(out: *mut RadVersionInfo) -> i32 {
    if out.is_null() {
        return RAD_VERSION_ERR_INVALID_ARG;
    }
    let mut info = RadVersionInfo {
        struct_size: std::mem::size_of::<RadVersionInfo>() as u32,
        abi_version: MC_26_3.abi_version,
        protocol_version: MC_26_3.protocol_version,
        world_data_version: MC_26_3.world_data_version,
        game_version: [0; 32],
        target_os: [0; 32],
        target_arch: [0; 32],
    };
    write_fixed_cstr(&mut info.game_version, MC_26_3.game_version);
    write_fixed_cstr(&mut info.target_os, std::env::consts::OS);
    write_fixed_cstr(&mut info.target_arch, std::env::consts::ARCH);
    unsafe { *out = info };
    RAD_VERSION_OK
}

/// Runs the Minecraft 26.3 (`protocol 777`) server from this version library.
///
/// # Safety
/// `opts` must be a valid, non-null pointer to [`RadServerStartOptions`] whose byte slices
/// remain valid for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rad_version_run_server(opts: *const RadServerStartOptions) -> i32 {
    if opts.is_null() {
        return RAD_VERSION_ERR_INVALID_ARG;
    }
    let opts = unsafe { &*opts };
    if opts.struct_size as usize != std::mem::size_of::<RadServerStartOptions>()
        || opts.abi_version != RAD_VERSION_ABI_VERSION
    {
        return RAD_VERSION_ERR_INVALID_ARG;
    }
    let Some(config_path) =
        (unsafe { read_utf8_slice(opts.config_path_ptr, opts.config_path_len) })
    else {
        return RAD_VERSION_ERR_INVALID_ARG;
    };
    let Some(versions_dir) =
        (unsafe { read_utf8_slice(opts.versions_dir_ptr, opts.versions_dir_len) })
    else {
        return RAD_VERSION_ERR_INVALID_ARG;
    };

    let result = std::panic::catch_unwind(|| {
        crate::run_server(&PathBuf::from(config_path), &PathBuf::from(versions_dir))
    });
    match result {
        Ok(code) => code,
        Err(_) => RAD_VERSION_ERR_INTERNAL,
    }
}

/// Resolves a Minecraft 26.3 item name (e.g. `"minecraft:stone"` or `"stone"`) to its numeric ID.
/// Returns `RAD_VERSION_ERR_NOT_FOUND` if unknown or `RAD_VERSION_ERR_INVALID_ARG` on invalid input.
///
/// # Safety
/// `name_ptr` must be valid for `name_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rad_version_item_id(name_ptr: *const u8, name_len: usize) -> i32 {
    ffi_guard(|| unsafe { rad_version_item_id_inner(name_ptr, name_len) })
}

unsafe fn rad_version_item_id_inner(name_ptr: *const u8, name_len: usize) -> i32 {
    let Some(name) = (unsafe { read_utf8_slice(name_ptr, name_len) }) else {
        return RAD_VERSION_ERR_INVALID_ARG;
    };
    active_pkg()
        .and_then(|pkg| pkg.item_id_by_name(name))
        .unwrap_or(RAD_VERSION_ERR_NOT_FOUND)
}

/// Resolves a numeric item ID to its namespaced name (e.g. `"minecraft:stone"`).
///
/// # Safety
/// `out_ptr` (if non-null) must be valid for `out_cap` bytes; `out_len` (if non-null) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rad_version_item_name(
    id: i32,
    out_ptr: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> i32 {
    ffi_guard(|| unsafe { rad_version_item_name_inner(id, out_ptr, out_cap, out_len) })
}

unsafe fn rad_version_item_name_inner(
    id: i32,
    out_ptr: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> i32 {
    let Some(name) = active_pkg().and_then(|pkg| pkg.item_name_by_id(id)) else {
        return RAD_VERSION_ERR_NOT_FOUND;
    };
    unsafe { write_out_str(name, out_ptr, out_cap, out_len) }
}

/// Resolves a Minecraft 26.3 block name to its default block state ID.
///
/// # Safety
/// `name_ptr` must be valid for `name_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rad_version_block_default_state(
    name_ptr: *const u8,
    name_len: usize,
) -> i32 {
    ffi_guard(|| unsafe { rad_version_block_default_state_inner(name_ptr, name_len) })
}

unsafe fn rad_version_block_default_state_inner(name_ptr: *const u8, name_len: usize) -> i32 {
    let Some(name) = (unsafe { read_utf8_slice(name_ptr, name_len) }) else {
        return RAD_VERSION_ERR_INVALID_ARG;
    };
    active_pkg()
        .and_then(|pkg| pkg.block_by_name(name))
        .map(|b| i32::from(b.default_state))
        .unwrap_or(RAD_VERSION_ERR_NOT_FOUND)
}

/// Resolves a block state ID to its namespaced block name.
///
/// # Safety
/// `out_ptr` (if non-null) must be valid for `out_cap` bytes; `out_len` (if non-null) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rad_version_block_name_by_state(
    state_id: u16,
    out_ptr: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> i32 {
    ffi_guard(|| unsafe {
        rad_version_block_name_by_state_inner(state_id, out_ptr, out_cap, out_len)
    })
}

unsafe fn rad_version_block_name_by_state_inner(
    state_id: u16,
    out_ptr: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> i32 {
    let Some(name) = active_pkg().and_then(|pkg| pkg.block_name_by_state(state_id)) else {
        return RAD_VERSION_ERR_NOT_FOUND;
    };
    unsafe { write_out_str(name, out_ptr, out_cap, out_len) }
}

/// Resolves a Minecraft 26.3 entity type name to its numeric ID.
///
/// # Safety
/// `name_ptr` must be valid for `name_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rad_version_entity_id(name_ptr: *const u8, name_len: usize) -> i32 {
    ffi_guard(|| unsafe { rad_version_entity_id_inner(name_ptr, name_len) })
}

unsafe fn rad_version_entity_id_inner(name_ptr: *const u8, name_len: usize) -> i32 {
    let Some(name) = (unsafe { read_utf8_slice(name_ptr, name_len) }) else {
        return RAD_VERSION_ERR_INVALID_ARG;
    };
    active_pkg()
        .and_then(|pkg| pkg.entity_id_by_name(name))
        .unwrap_or(RAD_VERSION_ERR_NOT_FOUND)
}

/// Resolves a Minecraft 26.3 menu/screen type name to its numeric ID.
///
/// # Safety
/// `name_ptr` must be valid for `name_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rad_version_menu_id(name_ptr: *const u8, name_len: usize) -> i32 {
    ffi_guard(|| unsafe { rad_version_menu_id_inner(name_ptr, name_len) })
}

unsafe fn rad_version_menu_id_inner(name_ptr: *const u8, name_len: usize) -> i32 {
    let Some(name) = (unsafe { read_utf8_slice(name_ptr, name_len) }) else {
        return RAD_VERSION_ERR_INVALID_ARG;
    };
    active_pkg()
        .and_then(|pkg| pkg.menu_id_by_name(name))
        .unwrap_or(RAD_VERSION_ERR_NOT_FOUND)
}

/// Formats a Minecraft 26.3 (`protocol 777`) Server List Ping JSON payload.
///
/// # Safety
/// `motd_ptr` must be valid for `motd_len` bytes; `out_ptr`/`out_len` must be valid if non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rad_version_format_status_json(
    motd_ptr: *const u8,
    motd_len: usize,
    online: i32,
    max_players: i32,
    out_ptr: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> i32 {
    ffi_guard(|| unsafe {
        rad_version_format_status_json_inner(
            motd_ptr,
            motd_len,
            online,
            max_players,
            out_ptr,
            out_cap,
            out_len,
        )
    })
}

#[allow(clippy::too_many_arguments)]
unsafe fn rad_version_format_status_json_inner(
    motd_ptr: *const u8,
    motd_len: usize,
    online: i32,
    max_players: i32,
    out_ptr: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> i32 {
    let motd = if motd_ptr.is_null() || motd_len == 0 {
        ""
    } else {
        let Some(s) = (unsafe { read_utf8_slice(motd_ptr, motd_len) }) else {
            return RAD_VERSION_ERR_INVALID_ARG;
        };
        s
    };
    let json = serde_json::json!({
        "version": { "name": MC_26_3.game_version, "protocol": MC_26_3.protocol_version },
        "players": { "max": max_players, "online": online, "sample": [] },
        "description": { "text": motd },
        "enforcesSecureChat": false
    })
    .to_string();
    unsafe { write_out_str(&json, out_ptr, out_cap, out_len) }
}

unsafe extern "C" fn v26_3_on_load(_host: *const std::ffi::c_void) -> i32 {
    ffi_guard(|| unsafe { v26_3_on_load_inner(_host) })
}

unsafe fn v26_3_on_load_inner(_host: *const std::ffi::c_void) -> i32 {
    let mut guard = match DLL_GAMEPLAY.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    if guard.is_some() {
        return LOGIC_OK;
    }
    if let Some(pkg) = ACTIVE_PKG.get().cloned() {
        let _cfg = dll_config();
        let world_dir = PathBuf::from("world");
        let world_gen = crate::world::worldgen::WorldGenerator::Flat;
        match crate::dll_gameplay::DllGameplayState::from_version_package(pkg, world_dir, world_gen)
        {
            Ok(state) => {
                *guard = Some(state);
                return LOGIC_OK;
            }
            Err(_) => return RAD_VERSION_ERR_INTERNAL,
        }
    }
    RAD_VERSION_ERR_INTERNAL
}

unsafe extern "C" fn v26_3_on_unload(_host: *const std::ffi::c_void) -> i32 {
    ffi_guard(|| unsafe { v26_3_on_unload_inner(_host) })
}

unsafe fn v26_3_on_unload_inner(_host: *const std::ffi::c_void) -> i32 {
    let mut guard = match DLL_GAMEPLAY.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    *guard = None;
    LOGIC_OK
}

unsafe extern "C" fn v26_3_tick(
    _state: *mut std::ffi::c_void,
    host: *const HostContext,
    tick_number: u64,
) -> i32 {
    ffi_guard(|| unsafe { v26_3_tick_inner(_state, host, tick_number) })
}

unsafe fn v26_3_tick_inner(
    _state: *mut std::ffi::c_void,
    host: *const HostContext,
    tick_number: u64,
) -> i32 {
    if host.is_null() {
        return RAD_VERSION_ERR_INVALID_ARG;
    }
    let host = unsafe { &*host };
    let mut guard = match DLL_GAMEPLAY.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    let Some(gameplay) = guard.as_mut() else {
        return RAD_VERSION_ERR_INTERNAL;
    };
    let probe_id = if tick_number.is_multiple_of(200) {
        Some(tick_number as i64)
    } else {
        None
    };
    match unsafe { gameplay.tick_keep_alive(host, Duration::from_millis(50), probe_id) } {
        Ok(()) => LOGIC_OK,
        Err(_) => RAD_VERSION_ERR_INTERNAL,
    }
}

unsafe extern "C" fn v26_3_on_session_joined(
    _state: *mut std::ffi::c_void,
    host: *const HostContext,
    init: *const PlaySessionInit,
) -> i32 {
    ffi_guard(|| unsafe { v26_3_on_session_joined_inner(_state, host, init) })
}

unsafe fn v26_3_on_session_joined_inner(
    _state: *mut std::ffi::c_void,
    host: *const HostContext,
    init: *const PlaySessionInit,
) -> i32 {
    if host.is_null() || init.is_null() {
        return RAD_VERSION_ERR_INVALID_ARG;
    }
    let host = unsafe { &*host };
    let init = unsafe { &*init };
    let Some(username) = (unsafe { read_utf8_slice(init.username.ptr, init.username.len) }) else {
        return RAD_VERSION_ERR_INVALID_ARG;
    };
    let cfg = dll_config();
    let entity_id = (init.session_id & 0x7FFF_FFFF) as i32;
    let uuid = uuid::Uuid::from_bytes(init.uuid);
    let player = crate::net::DllPlayerState::new_for_join(
        entity_id,
        uuid,
        username.to_string(),
        (cfg.spawn_x, cfg.spawn_y, cfg.spawn_z, 0.0, 0.0),
        crate::world::worldgen::DimensionId::Overworld,
        cfg.game_mode,
    );
    let mut guard = match DLL_GAMEPLAY.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    let Some(gameplay) = guard.as_mut() else {
        return RAD_VERSION_ERR_INTERNAL;
    };
    match unsafe { gameplay.handle_session_joined(host, init.session_id, player, cfg) } {
        Ok(true) => LOGIC_OK,
        Ok(false) | Err(_) => RAD_VERSION_ERR_INTERNAL,
    }
}

unsafe extern "C" fn v26_3_on_play_frame(
    _state: *mut std::ffi::c_void,
    host: *const HostContext,
    session_id: u64,
    seq: u64,
    frame: ByteView,
) -> i32 {
    ffi_guard(|| unsafe { v26_3_on_play_frame_inner(_state, host, session_id, seq, frame) })
}

unsafe fn v26_3_on_play_frame_inner(
    _state: *mut std::ffi::c_void,
    host: *const HostContext,
    session_id: u64,
    seq: u64,
    frame: ByteView,
) -> i32 {
    if host.is_null() || frame.ptr.is_null() {
        return RAD_VERSION_ERR_INVALID_ARG;
    }
    // Validate the claimed length before forming a slice (and before
    // decoding a VarInt from it): an empty frame is meaningless and an
    // oversized one must never be dereferenced.
    if frame.len == 0 || frame.len > crate::config::HARD_MAX_PACKET_SIZE_BYTES {
        return RAD_VERSION_ERR_INVALID_ARG;
    }
    let host = unsafe { &*host };
    let mut slice = unsafe { std::slice::from_raw_parts(frame.ptr, frame.len) };
    let Ok(id) = rad_core::types::VarInt::decode(&mut slice) else {
        return RAD_VERSION_ERR_INVALID_ARG;
    };
    let pkt = RawPacket {
        id: id.0,
        payload: bytes::Bytes::copy_from_slice(slice),
    };
    let cfg = dll_config();
    let mut guard = match DLL_GAMEPLAY.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    let Some(gameplay) = guard.as_mut() else {
        return RAD_VERSION_ERR_INTERNAL;
    };
    match unsafe { gameplay.handle_play_frame(host, session_id, seq, &pkt, cfg) } {
        Ok(true) => LOGIC_OK,
        Ok(false) | Err(_) => RAD_VERSION_ERR_INTERNAL,
    }
}

unsafe extern "C" fn v26_3_on_session_left(
    _state: *mut std::ffi::c_void,
    host: *const HostContext,
    session_id: u64,
) -> i32 {
    ffi_guard(|| unsafe { v26_3_on_session_left_inner(_state, host, session_id) })
}

unsafe fn v26_3_on_session_left_inner(
    _state: *mut std::ffi::c_void,
    host: *const HostContext,
    session_id: u64,
) -> i32 {
    if host.is_null() {
        return RAD_VERSION_ERR_INVALID_ARG;
    }
    let host = unsafe { &*host };
    let mut guard = match DLL_GAMEPLAY.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    let Some(gameplay) = guard.as_mut() else {
        return RAD_VERSION_ERR_INTERNAL;
    };
    match unsafe { gameplay.handle_session_left(host, session_id) } {
        Ok(()) => LOGIC_OK,
        Err(_) => RAD_VERSION_ERR_INTERNAL,
    }
}

unsafe extern "C" fn v26_3_save_state(host: *const HostContext) -> i32 {
    ffi_guard(|| unsafe { v26_3_save_state_inner(host) })
}

unsafe fn v26_3_save_state_inner(host: *const HostContext) -> i32 {
    if host.is_null() {
        return RAD_VERSION_ERR_INVALID_ARG;
    }
    let host = unsafe { &*host };
    let guard = match DLL_GAMEPLAY.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    let Some(gameplay) = guard.as_ref() else {
        return RAD_VERSION_ERR_INTERNAL;
    };
    match unsafe { gameplay.save_state(host) } {
        Ok(()) => LOGIC_OK,
        Err(_) => RAD_VERSION_ERR_INTERNAL,
    }
}

unsafe extern "C" fn v26_3_restore_state(host: *const HostContext) -> i32 {
    ffi_guard(|| unsafe { v26_3_restore_state_inner(host) })
}

unsafe fn v26_3_restore_state_inner(host: *const HostContext) -> i32 {
    if host.is_null() {
        return RAD_VERSION_ERR_INVALID_ARG;
    }
    let host = unsafe { &*host };
    let mut guard = match DLL_GAMEPLAY.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    let Some(gameplay) = guard.as_mut() else {
        return RAD_VERSION_ERR_INTERNAL;
    };
    match unsafe { gameplay.restore_state(host) } {
        Ok(()) => LOGIC_OK,
        Err(_) => RAD_VERSION_ERR_INTERNAL,
    }
}

/// Exports the ABI v6 `LogicVTable` for `RadVersions/v26_3`.
///
/// # Safety
/// `out` must be a valid, non-null, properly aligned pointer to [`LogicVTable`]
/// with `size == size_of::<LogicVTable>()`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rad_logic_get_vtable(out: *mut LogicVTable, size: usize) -> i32 {
    ffi_guard(|| unsafe { rad_logic_get_vtable_inner(out, size) })
}

unsafe fn rad_logic_get_vtable_inner(out: *mut LogicVTable, size: usize) -> i32 {
    if out.is_null() || size != std::mem::size_of::<LogicVTable>() {
        return RAD_VERSION_ERR_INVALID_ARG;
    }
    let table = LogicVTable {
        abi_version: LOGIC_ABI_VERSION,
        struct_size: std::mem::size_of::<LogicVTable>() as u32,
        on_load: Some(v26_3_on_load),
        tick: Some(v26_3_tick),
        handle_play_packet: None,
        on_unload: Some(v26_3_on_unload),
        on_session_joined: Some(v26_3_on_session_joined),
        on_play_frame: Some(v26_3_on_play_frame),
        on_session_left: Some(v26_3_on_session_left),
        save_state: Some(v26_3_save_state),
        restore_state: Some(v26_3_restore_state),
    };
    unsafe { *out = table };
    LOGIC_OK
}

#[cfg(test)]
mod boundary_tests {
    use super::*;

    #[test]
    fn rejects_null_pointers_and_invalid_start_options() {
        unsafe {
            assert_eq!(
                rad_version_info(std::ptr::null_mut()),
                RAD_VERSION_ERR_INVALID_ARG
            );
            assert_eq!(
                rad_version_run_server(std::ptr::null()),
                RAD_VERSION_ERR_INVALID_ARG
            );
            assert_eq!(
                rad_version_item_id(std::ptr::null(), 0),
                RAD_VERSION_ERR_INVALID_ARG
            );
            let opts = RadServerStartOptions {
                struct_size: 0,
                abi_version: RAD_VERSION_ABI_VERSION,
                config_path_ptr: std::ptr::null(),
                config_path_len: 0,
                versions_dir_ptr: std::ptr::null(),
                versions_dir_len: 0,
            };
            assert_eq!(rad_version_run_server(&opts), RAD_VERSION_ERR_INVALID_ARG);
        }
    }

    #[test]
    fn status_size_probe_and_small_buffer_preserve_output_boundaries() {
        let motd = "Héllo \"player\"\n";
        let mut required = 0;
        unsafe {
            assert_eq!(
                rad_version_format_status_json(
                    motd.as_ptr(),
                    motd.len(),
                    1,
                    20,
                    std::ptr::null_mut(),
                    0,
                    &mut required
                ),
                RAD_VERSION_ERR_BUFFER_TOO_SMALL
            );
            let mut small = [0xAB; 8];
            assert_eq!(
                rad_version_format_status_json(
                    motd.as_ptr(),
                    motd.len(),
                    1,
                    20,
                    small.as_mut_ptr(),
                    small.len(),
                    &mut required
                ),
                RAD_VERSION_ERR_BUFFER_TOO_SMALL
            );
            assert_eq!(small, [0xAB; 8]);
            let mut output = vec![0xAB; required + 1];
            let capacity = required;
            assert_eq!(
                rad_version_format_status_json(
                    motd.as_ptr(),
                    motd.len(),
                    1,
                    20,
                    output.as_mut_ptr(),
                    capacity,
                    &mut required
                ),
                RAD_VERSION_OK
            );
            assert_eq!(output[required], 0xAB);
            let json: serde_json::Value = serde_json::from_slice(&output[..required]).unwrap();
            assert_eq!(json["description"]["text"], motd);
        }
    }

    #[test]
    fn invalid_utf8_is_rejected_without_writing_output() {
        let input = [0xFF];
        let mut output = [0xAB; 8];
        let mut written = 99;
        unsafe {
            assert_eq!(
                rad_version_format_status_json(
                    input.as_ptr(),
                    input.len(),
                    0,
                    20,
                    output.as_mut_ptr(),
                    output.len(),
                    &mut written
                ),
                RAD_VERSION_ERR_INVALID_ARG
            );
        }
        assert_eq!(output, [0xAB; 8]);
        assert_eq!(written, 99);
    }

    #[test]
    fn ffi_guard_converts_panics_to_internal_error() {
        assert_eq!(ffi_guard(|| 7), 7);
        assert_eq!(
            ffi_guard(|| panic!("simulated FFI panic")),
            RAD_VERSION_ERR_INTERNAL
        );
        // Wrapped entry points still surface their normal error codes.
        unsafe {
            assert_eq!(
                v26_3_tick(std::ptr::null_mut(), std::ptr::null(), 0,),
                RAD_VERSION_ERR_INVALID_ARG
            );
            assert_eq!(
                v26_3_save_state(std::ptr::null()),
                RAD_VERSION_ERR_INVALID_ARG
            );
        }
    }

    #[test]
    fn play_frame_length_bounds_are_rejected_before_slicing() {
        unsafe extern "C" fn unreachable_emit(
            _: *mut std::ffi::c_void,
            _: u64,
            _: *const u8,
            _: usize,
        ) -> bool {
            unreachable!("emit_packet must not be reached")
        }
        unsafe extern "C" fn unreachable_disconnect(_: *mut std::ffi::c_void, _: u64) -> bool {
            unreachable!("disconnect_session must not be reached")
        }
        unsafe extern "C" fn unreachable_get(
            _: *mut std::ffi::c_void,
            _: ByteView,
            _: *mut u8,
            _: usize,
        ) -> usize {
            unreachable!("get_state_blob must not be reached")
        }
        unsafe extern "C" fn unreachable_set(
            _: *mut std::ffi::c_void,
            _: ByteView,
            _: ByteView,
        ) -> bool {
            unreachable!("set_state_blob must not be reached")
        }
        let host = HostContext {
            ctx: std::ptr::null_mut(),
            emit_packet: unreachable_emit,
            disconnect_session: unreachable_disconnect,
            get_state_blob: unreachable_get,
            set_state_blob: unreachable_set,
        };
        let byte = 0u8;
        // Both bounds must be rejected from the length alone: the pointer is
        // valid but the claimed length is either zero or far past the real
        // allocation, so forming the slice would be pointless (and, for the
        // oversized case, UB).
        for len in [0, crate::config::HARD_MAX_PACKET_SIZE_BYTES + 1] {
            let frame = ByteView { ptr: &byte, len };
            assert_eq!(
                unsafe { v26_3_on_play_frame_inner(std::ptr::null_mut(), &host, 1, 1, frame) },
                RAD_VERSION_ERR_INVALID_ARG,
                "len {len}"
            );
        }
    }

    #[test]
    fn read_utf8_slice_rejects_oversized_len_without_dereferencing() {
        let input = b"stone";
        // The claimed length exceeds the cap, so the helper must reject it
        // before forming a slice from the (much shorter) real buffer.
        unsafe {
            assert!(read_utf8_slice(input.as_ptr(), MAX_UTF8_SLICE_LEN + 1).is_none());
            assert_eq!(
                rad_version_item_id(input.as_ptr(), MAX_UTF8_SLICE_LEN + 1),
                RAD_VERSION_ERR_INVALID_ARG
            );
            assert_eq!(read_utf8_slice(input.as_ptr(), input.len()), Some("stone"));
        }
    }

    /// Hot swap keeps the world state continuous and the pause bounded.
    ///
    /// The strict release budget is checked when `RADBYTE_HOT_SWAP_BUDGET_US` is
    /// set (e.g. `2000`); otherwise a generous bound guards against pathological
    /// regressions without failing on noisy CI runners.
    #[test]
    fn release_hot_swap_continuity_under_2ms() {
        use rad_core::logic_abi::{
            ByteView, HostContext, LOGIC_ABI_VERSION, LOGIC_OK, LogicVTable,
        };
        use rad_core::packet::play::{MovePlayerPos, SetCarriedItem};
        use rad_core::types::VarInt;
        use std::collections::HashMap;
        use std::ffi::c_void;
        use std::sync::Mutex;

        struct TestHost {
            blobs: Mutex<HashMap<Vec<u8>, Vec<u8>>>,
            emitted: Mutex<Vec<(u64, Vec<u8>)>>,
            disconnected: Mutex<Vec<u64>>,
        }

        unsafe extern "C" fn test_emit(
            ctx: *mut c_void,
            session_id: u64,
            ptr: *const u8,
            len: usize,
        ) -> bool {
            let host = unsafe { &*(ctx as *const TestHost) };
            let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
            host.emitted
                .lock()
                .unwrap()
                .push((session_id, bytes.to_vec()));
            true
        }

        unsafe extern "C" fn test_disconnect(ctx: *mut c_void, session_id: u64) -> bool {
            let host = unsafe { &*(ctx as *const TestHost) };
            host.disconnected.lock().unwrap().push(session_id);
            true
        }

        unsafe extern "C" fn test_get_blob(
            ctx: *mut c_void,
            key: ByteView,
            out: *mut u8,
            cap: usize,
        ) -> usize {
            let host = unsafe { &*(ctx as *const TestHost) };
            let k = unsafe { std::slice::from_raw_parts(key.ptr, key.len) };
            let blobs = host.blobs.lock().unwrap();
            let Some(val) = blobs.get(k) else {
                return usize::MAX;
            };
            if !out.is_null() && cap >= val.len() {
                unsafe { std::ptr::copy_nonoverlapping(val.as_ptr(), out, val.len()) };
            }
            val.len()
        }

        unsafe extern "C" fn test_set_blob(ctx: *mut c_void, key: ByteView, val: ByteView) -> bool {
            let host = unsafe { &*(ctx as *const TestHost) };
            let k = unsafe { std::slice::from_raw_parts(key.ptr, key.len) }.to_vec();
            let v = unsafe { std::slice::from_raw_parts(val.ptr, val.len) }.to_vec();
            host.blobs.lock().unwrap().insert(k, v);
            true
        }

        let mut vtable = LogicVTable {
            abi_version: 0,
            struct_size: 0,
            on_load: None,
            tick: None,
            handle_play_packet: None,
            on_unload: None,
            on_session_joined: None,
            on_play_frame: None,
            on_session_left: None,
            save_state: None,
            restore_state: None,
        };
        assert_eq!(
            unsafe { rad_logic_get_vtable(&mut vtable, std::mem::size_of::<LogicVTable>()) },
            LOGIC_OK
        );
        assert_eq!(vtable.abi_version, LOGIC_ABI_VERSION);

        let host_state = TestHost {
            blobs: Mutex::new(HashMap::new()),
            emitted: Mutex::new(Vec::new()),
            disconnected: Mutex::new(Vec::new()),
        };
        let host = HostContext {
            ctx: (&host_state as *const TestHost) as *mut c_void,
            emit_packet: test_emit,
            disconnect_session: test_disconnect,
            get_state_blob: test_get_blob,
            set_state_blob: test_set_blob,
        };

        struct NoopRegistryProvider;
        impl rad_core::registry_provider::RegistryProvider for NoopRegistryProvider {
            fn metadata(&self) -> rad_core::registry_provider::VersionMetadata {
                rad_core::registry_provider::VersionMetadata {
                    game_version: MC_26_3.game_version.into(),
                    protocol_version: MC_26_3.protocol_version,
                    world_data_version: MC_26_3.world_data_version,
                    is_synthetic_fixture: false,
                    source: "test".into(),
                }
            }
            fn block_by_name(
                &self,
                name: &str,
            ) -> Option<rad_core::registry_provider::BlockRegistryEntry> {
                Some(rad_core::registry_provider::BlockRegistryEntry {
                    name: name.to_string(),
                    block_id: 0,
                    default_state: 0,
                    min_state: 0,
                    max_state: 0,
                })
            }
            fn block_by_state(
                &self,
                _: u16,
            ) -> Option<rad_core::registry_provider::BlockRegistryEntry> {
                Some(rad_core::registry_provider::BlockRegistryEntry {
                    name: "minecraft:air".to_string(),
                    block_id: 0,
                    default_state: 0,
                    min_state: 0,
                    max_state: 0,
                })
            }
            fn item_by_name(&self, _: &str) -> Option<i32> {
                Some(0)
            }
            fn item_name_by_id(&self, _: i32) -> Option<&str> {
                None
            }
            fn entity_by_name(&self, _: &str) -> Option<i32> {
                Some(0)
            }
            fn menu_by_name(&self, _: &str) -> Option<i32> {
                Some(0)
            }
            fn block_tags(
                &self,
            ) -> Result<
                Vec<rad_core::registry_provider::TagDefinition>,
                rad_core::registry_provider::RegistryProviderError,
            > {
                Ok(Vec::new())
            }
            fn item_tags(
                &self,
            ) -> Result<
                Vec<rad_core::registry_provider::TagDefinition>,
                rad_core::registry_provider::RegistryProviderError,
            > {
                Ok(Vec::new())
            }
            fn core_registry_tags(
                &self,
            ) -> Result<
                Vec<rad_core::registry_provider::RegistryTagSet>,
                rad_core::registry_provider::RegistryProviderError,
            > {
                Ok(Vec::new())
            }
        }
        let reg = Arc::new(
            crate::registries::Version26_3Registries::from_provider(
                Arc::new(NoopRegistryProvider),
                true,
            )
            .unwrap(),
        );
        let mut dll1 = crate::dll_gameplay::DllGameplayState::new(
            crate::world::WorldState::new_with_registries(None, Arc::clone(&reg)),
            crate::world::containers::ContainerStore::default(),
        );
        let cfg = dll_config();
        let player = crate::net::DllPlayerState::new_for_join(
            1,
            uuid::Uuid::from_bytes([1; 16]),
            "BenchPlayer".into(),
            (0.0, 64.0, 0.0, 0.0, 0.0),
            crate::world::worldgen::DimensionId::Overworld,
            0,
        );
        assert!(unsafe { dll1.handle_session_joined(&host, 1, player, cfg) }.unwrap());

        for seq in 1..=20u64 {
            let mut buf = bytes::BytesMut::new();
            rad_core::codec::encode_packet(
                &MovePlayerPos {
                    x: seq as f64,
                    y: 64.0,
                    z: 0.0,
                    flags: 1,
                },
                &mut buf,
            )
            .unwrap();
            let mut slice = &buf[..];
            let _len = VarInt::decode(&mut slice).unwrap();
            let id = VarInt::decode(&mut slice).unwrap();
            let pkt = rad_core::codec::RawPacket {
                id: id.0,
                payload: bytes::Bytes::copy_from_slice(slice),
            };
            assert!(unsafe { dll1.handle_play_frame(&host, 1, seq, &pkt, cfg) }.unwrap());
        }

        let mut dll2 = crate::dll_gameplay::DllGameplayState::new(
            crate::world::WorldState::new_with_registries(None, reg),
            crate::world::containers::ContainerStore::default(),
        );
        let t0 = std::time::Instant::now();
        unsafe { dll1.save_state(&host) }.unwrap();
        unsafe { dll2.restore_state(&host) }.unwrap();
        let swap_elapsed = t0.elapsed();
        println!("HOT_SWAP_PAUSE_US={}", swap_elapsed.as_micros());

        for seq in 21..=40u64 {
            let mut buf = bytes::BytesMut::new();
            rad_core::codec::encode_packet(
                &SetCarriedItem {
                    slot: (seq % 9) as i16,
                },
                &mut buf,
            )
            .unwrap();
            let mut slice = &buf[..];
            let _len = VarInt::decode(&mut slice).unwrap();
            let id = VarInt::decode(&mut slice).unwrap();
            let pkt = rad_core::codec::RawPacket {
                id: id.0,
                payload: bytes::Bytes::copy_from_slice(slice),
            };
            assert!(unsafe { dll2.handle_play_frame(&host, 1, seq, &pkt, cfg) }.unwrap());
        }

        assert!(host_state.disconnected.lock().unwrap().is_empty());
        // The 2 ms target is a release-mode benchmark; debug/CI builds are far
        // slower, so they get a loose bound that still catches regressions.
        let default_budget = if cfg!(debug_assertions) {
            std::time::Duration::from_millis(25)
        } else {
            std::time::Duration::from_millis(2)
        };
        let budget = std::env::var("RADBYTE_HOT_SWAP_BUDGET_US")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .map_or(default_budget, std::time::Duration::from_micros);
        assert!(
            swap_elapsed < budget,
            "swap took {swap_elapsed:?} (budget {budget:?})"
        );
    }
}
