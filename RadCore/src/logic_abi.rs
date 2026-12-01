//! Versioned C boundary for experimental synchronous hot-reloadable logic.
//!
//! Host state remains opaque: Rust structs, references and allocations must
//! never cross this boundary. Callbacks must not retain pointers after return.

use std::ffi::c_void;

/// Current experimental logic ABI version.
pub const LOGIC_ABI_VERSION: u32 = 6;
/// Successful callback result.
pub const LOGIC_OK: i32 = 0;

/// Borrowed host services available during a synchronous logic callback.
#[repr(C)]
pub struct HostContext {
    /// Opaque host-owned emitter state.
    pub ctx: *mut c_void,
    /// Copies an outbound packet into the recipient's queue. Returns false
    /// for unknown sessions, closed queues, or exhausted queue capacity.
    pub emit_packet: unsafe extern "C" fn(*mut c_void, u64, *const u8, usize) -> bool,
    /// Requests transport cancellation for a registered session.
    pub disconnect_session: unsafe extern "C" fn(*mut c_void, u64) -> bool,
    /// Copies a blob into caller-owned storage if capacity permits. Returns
    /// the required size, or `usize::MAX` for a missing or invalid key.
    pub get_state_blob: unsafe extern "C" fn(*mut c_void, ByteView, *mut u8, usize) -> usize,
    /// Copies or replaces a blob in host storage. Returns false on quota or invalid input.
    pub set_state_blob: unsafe extern "C" fn(*mut c_void, ByteView, ByteView) -> bool,
}

/// Borrowed metadata for a session entering Play.
#[repr(C)]
pub struct PlaySessionInit {
    /// Host-assigned session identifier.
    pub session_id: u64,
    /// UUID in network byte order.
    pub uuid: [u8; 16],
    /// UTF-8 username.
    pub username: ByteView,
}

/// Borrowed read-only bytes, valid only for the duration of a callback.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ByteView {
    /// First byte, or null when length is zero.
    pub ptr: *const u8,
    /// Number of bytes.
    pub len: usize,
}

/// A host-provided output buffer; the host owns its allocation.
#[repr(C)]
pub struct OutputBuffer {
    /// Writable memory owned by the host.
    pub ptr: *mut u8,
    /// Number of bytes already written.
    pub len: usize,
    /// Available capacity in bytes.
    pub capacity: usize,
}

/// Synchronous callbacks exported by a logic library.
///
/// The host must validate `abi_version` and `struct_size` before using the
/// callbacks and must ensure no call is running when the library is unloaded.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct LogicVTable {
    /// ABI version, checked before activation.
    pub abi_version: u32,
    /// Size of this structure, in bytes.
    pub struct_size: u32,
    /// Validates activation using a read-only host view.
    pub on_load: Option<unsafe extern "C" fn(*const c_void) -> i32>,
    /// Processes one synchronous server tick.
    pub tick: Option<unsafe extern "C" fn(*mut c_void, *const HostContext, u64) -> i32>,
    /// Processes one decrypted play frame into host-owned output.
    pub handle_play_packet:
        Option<unsafe extern "C" fn(*mut c_void, u64, ByteView, *mut OutputBuffer) -> i32>,
    /// Validates retirement using a read-only host view.
    pub on_unload: Option<unsafe extern "C" fn(*const c_void) -> i32>,
    /// Initializes a session entering Play.
    pub on_session_joined: Option<
        unsafe extern "C" fn(*mut c_void, *const HostContext, *const PlaySessionInit) -> i32,
    >,
    /// Dispatches one decrypted frame with a per-session sequence number.
    pub on_play_frame:
        Option<unsafe extern "C" fn(*mut c_void, *const HostContext, u64, u64, ByteView) -> i32>,
    /// Releases a closed session.
    pub on_session_left: Option<unsafe extern "C" fn(*mut c_void, *const HostContext, u64) -> i32>,
    /// Writes a checkpoint without changing the active module's live state.
    pub save_state: Option<unsafe extern "C" fn(*const HostContext) -> i32>,
    /// Validates and restores the checkpoint into the candidate module.
    pub restore_state: Option<unsafe extern "C" fn(*const HostContext) -> i32>,
}

/// Decodes a borrowed [`ByteView`] as UTF-8 (lossy), returning an empty string if null or empty.
///
/// # Safety
/// `view.ptr` must be valid for `view.len` bytes if non-null.
pub unsafe fn read_utf8_view(view: ByteView) -> String {
    if view.ptr.is_null() || view.len == 0 {
        return String::new();
    }
    let slice = unsafe { std::slice::from_raw_parts(view.ptr, view.len) };
    String::from_utf8_lossy(slice).into_owned()
}

/// Writes a state blob into the host's 256 MiB blob store.
///
/// # Safety
/// `host` must be valid for the duration of this call.
pub unsafe fn write_blob(host: &HostContext, key: &[u8], data: &[u8]) -> bool {
    let k = ByteView {
        ptr: key.as_ptr(),
        len: key.len(),
    };
    let v = ByteView {
        ptr: data.as_ptr(),
        len: data.len(),
    };
    unsafe { (host.set_state_blob)(host.ctx, k, v) }
}

/// Reads a state blob from the host's 256 MiB blob store.
///
/// # Safety
/// `host` must be valid for the duration of this call.
pub unsafe fn read_blob(host: &HostContext, key: &[u8]) -> Option<Vec<u8>> {
    let k = ByteView {
        ptr: key.as_ptr(),
        len: key.len(),
    };
    let size = unsafe { (host.get_state_blob)(host.ctx, k, std::ptr::null_mut(), 0) };
    if size == 0 || size == usize::MAX {
        return None;
    }
    let mut buf = vec![0u8; size];
    let copied = unsafe { (host.get_state_blob)(host.ctx, k, buf.as_mut_ptr(), size) };
    if copied == size { Some(buf) } else { None }
}
