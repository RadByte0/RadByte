//! Experimental synchronous logic ABI fixture, not connected to RadServer.

use rad_core::logic_abi::{ByteView, LOGIC_ABI_VERSION, LOGIC_OK, LogicVTable, OutputBuffer};
use rad_core::logic_abi::{HostContext, PlaySessionInit};
use std::ffi::c_void;

unsafe extern "C" fn on_load(_host: *const c_void) -> i32 {
    LOGIC_OK
}
unsafe extern "C" fn tick(_state: *mut c_void, _host: *const HostContext, _tick: u64) -> i32 {
    LOGIC_OK
}
unsafe extern "C" fn on_session_joined(
    _: *mut c_void,
    _: *const HostContext,
    _: *const PlaySessionInit,
) -> i32 {
    LOGIC_OK
}
unsafe extern "C" fn on_play_frame(
    _: *mut c_void,
    _: *const HostContext,
    _: u64,
    _: u64,
    _: ByteView,
) -> i32 {
    LOGIC_OK
}
unsafe extern "C" fn on_session_left(_: *mut c_void, _: *const HostContext, _: u64) -> i32 {
    LOGIC_OK
}
unsafe extern "C" fn handle_play_packet(
    _host: *mut c_void,
    _id: u64,
    _input: ByteView,
    _output: *mut OutputBuffer,
) -> i32 {
    LOGIC_OK
}
unsafe extern "C" fn on_unload(_host: *const c_void) -> i32 {
    LOGIC_OK
}
unsafe extern "C" fn checkpoint(_host: *const HostContext) -> i32 {
    LOGIC_OK
}

/// Writes the ABI descriptor into a host-owned, aligned buffer.
///
/// # Safety
/// `out` must point to a writable, properly aligned `LogicVTable` buffer of
/// at least `out_size` bytes. The caller must keep the library loaded while
/// any callback is used.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rad_logic_get_vtable(out: *mut LogicVTable, out_size: usize) -> i32 {
    if out.is_null() || out_size < std::mem::size_of::<LogicVTable>() {
        return -1;
    }
    let table = LogicVTable {
        abi_version: LOGIC_ABI_VERSION,
        struct_size: std::mem::size_of::<LogicVTable>() as u32,
        on_load: Some(on_load),
        tick: Some(tick),
        handle_play_packet: Some(handle_play_packet),
        on_unload: Some(on_unload),
        save_state: Some(checkpoint),
        restore_state: Some(checkpoint),
        on_session_joined: Some(on_session_joined),
        on_play_frame: Some(on_play_frame),
        on_session_left: Some(on_session_left),
    };
    // SAFETY: The caller promises an aligned, writable buffer of sufficient size.
    unsafe {
        out.write(table);
    }
    LOGIC_OK
}
