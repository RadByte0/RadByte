//! Shared native logic loader and synchronous activation lifecycle.

use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::logic_abi::{
    ByteView, HostContext, LOGIC_ABI_VERSION, LOGIC_OK, LogicVTable, OutputBuffer, PlaySessionInit,
};
use libloading::Library;

static NEXT_SHADOW: AtomicU64 = AtomicU64::new(0);
type GetVTable = unsafe extern "C" fn(*mut LogicVTable, usize) -> i32;

fn validate(table: &LogicVTable) -> Result<(), String> {
    if table.abi_version != LOGIC_ABI_VERSION
        || table.struct_size as usize != std::mem::size_of::<LogicVTable>()
    {
        return Err(format!(
            "incompatible logic ABI: version {}, size {}",
            table.abi_version, table.struct_size
        ));
    }
    if table.on_load.is_none()
        || table.tick.is_none()
        || table.handle_play_packet.is_none()
        || table.on_unload.is_none()
        || table.on_session_joined.is_none()
        || table.on_play_frame.is_none()
        || table.on_session_left.is_none()
        || table.save_state.is_none()
        || table.restore_state.is_none()
    {
        return Err("logic ABI has missing callbacks".into());
    }
    Ok(())
}

/// A validated candidate. Dropping it unloads before removing its shadow file.
pub struct Candidate {
    library: Option<Library>,
    shadow: PathBuf,
    table: Box<LogicVTable>,
}

/// Experimental single-threaded logic lifecycle. Not attached to the server.
///
/// `&mut self` serializes callbacks and swaps; callers must also ensure that no
/// callback pointer escapes and that no other code calls the loaded module.
pub struct LogicHost {
    active: Candidate,
}

/// Borrowed input to synchronous Play dispatch.
pub enum PlayInput<'a> {
    /// A session has finished configuration.
    Joined(&'a PlaySessionInit),
    /// A decrypted, decompressed frame.
    Frame {
        /// Host-assigned destination and source session identifier.
        session_id: u64,
        /// Monotonic sequence within this session.
        seq: u64,
        /// Encoded Play frame bytes.
        payload: &'a [u8],
    },
    /// The session transport has closed.
    Left(u64),
}

impl LogicHost {
    /// Dispatches a Play event through the active module.
    ///
    /// # Safety
    /// The state pointer, host emitter, and any nested session metadata
    /// pointers must satisfy the trusted module's ABI for this call.
    pub unsafe fn dispatch_play(
        &mut self,
        state: *mut c_void,
        host: &HostContext,
        input: PlayInput<'_>,
    ) -> Result<(), String> {
        let table = &self.active.table;
        // SAFETY: The caller provides a valid host context and opaque state;
        // borrowed frame or metadata pointers remain valid until return.
        let status = unsafe {
            match input {
                PlayInput::Joined(meta) => {
                    (table.on_session_joined.expect("validated callback"))(state, host, meta)
                }
                PlayInput::Frame {
                    session_id,
                    seq,
                    payload,
                } => {
                    let bytes = ByteView {
                        ptr: payload.as_ptr(),
                        len: payload.len(),
                    };
                    (table.on_play_frame.expect("validated callback"))(
                        state, host, session_id, seq, bytes,
                    )
                }
                PlayInput::Left(session_id) => {
                    (table.on_session_left.expect("validated callback"))(state, host, session_id)
                }
            }
        };
        if status == LOGIC_OK {
            Ok(())
        } else {
            Err(format!("logic Play dispatch failed: {status}"))
        }
    }

    /// Dispatches a decrypted Play frame and returns the initialized output.
    ///
    /// # Safety
    /// The host pointer must satisfy the active module's contract. The module
    /// must honor the buffer bounds and may only borrow these pointers.
    pub unsafe fn handle_play_packet<'a>(
        &mut self,
        host: *mut c_void,
        session_id: u64,
        payload: &[u8],
        output: &'a mut [u8],
    ) -> Result<&'a [u8], String> {
        let input = ByteView {
            ptr: payload.as_ptr(),
            len: payload.len(),
        };
        let mut buffer = OutputBuffer {
            ptr: output.as_mut_ptr(),
            len: 0,
            capacity: output.len(),
        };
        // SAFETY: Both slices stay live and the caller guarantees the module contract.
        let status = unsafe {
            (self
                .active
                .table
                .handle_play_packet
                .expect("validated callback"))(host, session_id, input, &mut buffer)
        };
        if status != LOGIC_OK {
            return Err(format!("logic Play packet failed: {status}"));
        }
        output
            .get(..buffer.len)
            .ok_or_else(|| "logic Play packet reported output beyond capacity".into())
    }

    /// Activates an already validated library.
    ///
    /// # Safety
    /// `host` must satisfy the loaded library's host ABI and remain valid for
    /// the callback. The native library must be trusted and obey the ABI.
    pub unsafe fn start(active: Candidate, host: *const c_void) -> Result<Self, String> {
        // SAFETY: Caller supplies a valid host and a trusted library.
        let status = unsafe { (active.table.on_load.expect("validated callback"))(host) };
        if status != LOGIC_OK {
            return Err(format!("logic on_load failed: {status}"));
        }
        Ok(Self { active })
    }

    /// Invokes one synchronous tick through the current library.
    ///
    /// # Safety
    /// `host` must satisfy the active library's host ABI for the call.
    pub unsafe fn tick(
        &mut self,
        host: *mut c_void,
        context: *const HostContext,
        tick: u64,
    ) -> Result<(), String> {
        // SAFETY: Caller guarantees the host and module contract.
        let status =
            unsafe { (self.active.table.tick.expect("validated callback"))(host, context, tick) };
        if status != LOGIC_OK {
            return Err(format!("logic tick failed: {status}"));
        }
        Ok(())
    }

    /// Swaps to a prevalidated candidate after the caller has stopped all calls.
    ///
    /// Lifecycle callbacks inspect host state without modifying it.
    ///
    /// # Safety
    /// The host view must remain valid throughout both callbacks and both
    /// trusted libraries must obey the read-only lifecycle contract.
    pub unsafe fn swap(&mut self, candidate: Candidate, host: *const c_void) -> Result<(), String> {
        // SAFETY: The caller supplies the same guarantees required by exchange.
        unsafe { self.exchange(candidate, host) }
            .map(drop)
            .map_err(|(error, _rejected)| error)
    }

    /// Exchanges the active library and returns the retired library for deferred cleanup.
    /// A failed exchange returns the rejected candidate with its diagnostic.
    ///
    /// # Safety
    /// The host view must remain valid and both trusted libraries must obey
    /// the read-only lifecycle contract.
    pub unsafe fn exchange(
        &mut self,
        candidate: Candidate,
        host: *const c_void,
    ) -> Result<Candidate, (String, Candidate)> {
        unsafe { self.exchange_with_checkpoint(candidate, host, None) }
    }

    /// Exchanges modules using an isolated host checkpoint context.
    ///
    /// # Safety
    /// The lifecycle view and checkpoint context must be valid for the calls.
    /// Modules must honor the ABI and leave the active state unchanged on failure.
    pub unsafe fn exchange_with_checkpoint(
        &mut self,
        candidate: Candidate,
        host: *const c_void,
        checkpoint: Option<&HostContext>,
    ) -> Result<Candidate, (String, Candidate)> {
        // SAFETY: The caller supplies a valid view and trusted libraries.
        let load = unsafe { (candidate.table.on_load.expect("validated callback"))(host) };
        if load != LOGIC_OK {
            return Err((format!("candidate on_load failed: {load}"), candidate));
        }
        if let Some(context) = checkpoint {
            let saved =
                unsafe { (self.active.table.save_state.expect("validated callback"))(context) };
            if saved != LOGIC_OK {
                return Err((format!("logic checkpoint save failed: {saved}"), candidate));
            }
            let restored =
                unsafe { (candidate.table.restore_state.expect("validated callback"))(context) };
            if restored != LOGIC_OK {
                return Err((
                    format!("logic checkpoint restore failed: {restored}"),
                    candidate,
                ));
            }
        }
        // SAFETY: No other calls into the active library are in progress.
        let unload = unsafe { (self.active.table.on_unload.expect("validated callback"))(host) };
        if unload != LOGIC_OK {
            return Err((format!("old logic on_unload failed: {unload}"), candidate));
        }
        Ok(std::mem::replace(&mut self.active, candidate))
    }
}

impl Drop for Candidate {
    fn drop(&mut self) {
        drop(self.library.take());
        let _ = fs::remove_file(&self.shadow);
    }
}

/// Copies a trusted library to a unique path, loads it, and validates its ABI.
/// The currently active library is never touched by this operation.
///
/// # Safety
/// The source must be trusted native code and export the expected descriptor
/// signature. The shadow directory must be controlled by the host.
pub unsafe fn prepare(source: &Path, shadow_dir: &Path) -> Result<Candidate, String> {
    fs::create_dir_all(shadow_dir).map_err(|e| e.to_string())?;
    let extension = source
        .extension()
        .and_then(|s| s.to_str())
        .ok_or("library has no extension")?;
    let counter = NEXT_SHADOW.fetch_add(1, Ordering::Relaxed);
    let shadow = shadow_dir.join(format!(
        "rad_logic_{}_{}.{}",
        std::process::id(),
        counter,
        extension
    ));
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&shadow)
        .map_err(|error| format!("failed to create logic shadow copy: {error}"))?;
    let copy_result = (|| -> io::Result<()> {
        let mut input = File::open(source)?;
        io::copy(&mut input, &mut output)?;
        output.flush()?;
        Ok(())
    })();
    drop(output);
    if let Err(error) = copy_result {
        let _ = fs::remove_file(&shadow);
        return Err(format!("failed to create logic shadow copy: {error}"));
    }
    let load_result = (|| -> Result<Candidate, String> {
        // SAFETY: The source must be a trusted native library. Native constructors execute on load.
        let library = unsafe { Library::new(&shadow) }.map_err(|e| e.to_string())?;
        // SAFETY: The named export is required to implement the documented ABI.
        let get: libloading::Symbol<'_, GetVTable> =
            unsafe { library.get(b"rad_logic_get_vtable\0") }.map_err(|e| e.to_string())?;
        let mut table = LogicVTable {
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
        // SAFETY: table is aligned writable memory; the export is from a trusted library.
        let status = unsafe { get(&mut table, std::mem::size_of::<LogicVTable>()) };
        if status != LOGIC_OK {
            return Err(format!("logic descriptor returned status {status}"));
        }
        validate(&table)?;
        Ok(Candidate {
            library: Some(library),
            shadow: shadow.clone(),
            table: Box::new(table),
        })
    })();
    if load_result.is_err() {
        let _ = fs::remove_file(&shadow);
    }
    load_result
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" fn fixture_emit(_: *mut c_void, _: u64, _: *const u8, _: usize) -> bool {
        false
    }
    unsafe extern "C" fn fixture_disconnect(_: *mut c_void, _: u64) -> bool {
        false
    }
    unsafe extern "C" fn fixture_get(_: *mut c_void, _: ByteView, _: *mut u8, _: usize) -> usize {
        usize::MAX
    }
    unsafe extern "C" fn fixture_set(_: *mut c_void, _: ByteView, _: ByteView) -> bool {
        false
    }
    #[test]
    fn rejects_wrong_abi_and_missing_callbacks() {
        let table = LogicVTable {
            abi_version: LOGIC_ABI_VERSION + 1,
            struct_size: std::mem::size_of::<LogicVTable>() as u32,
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
        assert!(validate(&table).is_err());
        let table = LogicVTable {
            abi_version: LOGIC_ABI_VERSION,
            ..table
        };
        assert!(validate(&table).is_err());
    }

    #[test]
    fn shadow_loads_candidate_and_rejects_incompatible_abi_without_removing_source() {
        let unique = format!(
            "radbyte-logic-test-{}-{}",
            std::process::id(),
            NEXT_SHADOW.fetch_add(1, Ordering::Relaxed)
        );
        let dir = std::env::temp_dir().join(unique);
        fs::create_dir(&dir).unwrap();
        let source = dir.join("fixture.rs");
        let artifact = dir.join(format!("fixture.{}", std::env::consts::DLL_EXTENSION));
        let shadow_dir = dir.join("shadows");
        let fixture = r#"
use std::ffi::c_void;
#[repr(C)] struct View { ptr: *const u8, len: usize }
#[repr(C)] struct Buffer { ptr: *mut u8, len: usize, capacity: usize }
#[repr(C)] struct Table { version: u32, size: u32, load: Option<unsafe extern "C" fn(*const c_void)->i32>, tick: Option<unsafe extern "C" fn(*mut c_void,*const c_void,u64)->i32>, packet: Option<unsafe extern "C" fn(*mut c_void,u64,View,*mut Buffer)->i32>, unload: Option<unsafe extern "C" fn(*const c_void)->i32>, joined: Option<unsafe extern "C" fn(*mut c_void,*const c_void,*const c_void)->i32>, frame: Option<unsafe extern "C" fn(*mut c_void,*const c_void,u64,u64,View)->i32>, left: Option<unsafe extern "C" fn(*mut c_void,*const c_void,u64)->i32>, save: Option<unsafe extern "C" fn(*const c_void)->i32>, restore: Option<unsafe extern "C" fn(*const c_void)->i32> }
unsafe extern "C" fn load(_: *const c_void)->i32 { LOAD_STATUS }
unsafe extern "C" fn restore(_: *const c_void)->i32 { RESTORE_STATUS }
unsafe extern "C" fn lifecycle(_: *const c_void)->i32 { 0 }
unsafe extern "C" fn tick(state: *mut c_void,_:*const c_void,_:u64)->i32 {
  unsafe { *state.cast::<u64>() += INCREMENT; }
  0
}
unsafe extern "C" fn joined(_: *mut c_void,_:*const c_void,_:*const c_void)->i32 { 0 }
unsafe extern "C" fn frame(_: *mut c_void,_:*const c_void,_:u64,_:u64,_:View)->i32 { 0 }
unsafe extern "C" fn left(_: *mut c_void,_:*const c_void,_:u64)->i32 { 0 }
unsafe extern "C" fn packet(_: *mut c_void,_:u64,_:View,_:*mut Buffer)->i32 { 0 }
#[unsafe(no_mangle)] unsafe extern "C" fn rad_logic_get_vtable(out:*mut Table, size:usize)->i32 {
  if size < std::mem::size_of::<Table>() || out.is_null() { return -1; }
  unsafe { out.write(Table { version: VERSION, size: std::mem::size_of::<Table>() as u32, load: Some(load), tick: Some(tick), packet: Some(packet), unload: Some(lifecycle), joined: Some(joined), frame: Some(frame), left: Some(left), save: Some(lifecycle), restore: Some(restore) }); }
  0
}
"#;
        let build = |version: u32, increment: u64, load_status: i32, restore_status: i32| {
            fs::write(
                &source,
                fixture
                    .replace("VERSION", &version.to_string())
                    .replace("INCREMENT", &increment.to_string())
                    .replace("LOAD_STATUS", &load_status.to_string())
                    .replace("RESTORE_STATUS", &restore_status.to_string()),
            )
            .unwrap();
            let status = std::process::Command::new("rustc")
                .args(["--edition=2024", "--crate-type=cdylib"])
                .arg(&source)
                .arg("-o")
                .arg(&artifact)
                .status()
                .unwrap();
            assert!(status.success());
        };
        build(LOGIC_ABI_VERSION, 1, 0, 0);
        // SAFETY: The test builds the fixture and controls its shadow directory.
        let active = unsafe { prepare(&artifact, &shadow_dir) }.unwrap();
        assert_eq!(active.table.abi_version, LOGIC_ABI_VERSION);
        assert!(active.shadow.exists());
        // Rebuilding the original succeeds while its shadow remains loaded.
        let old_shadow = active.shadow.clone();
        let mut ticks = 0u64;
        // SAFETY: Both fixture versions use this live u64 as their host state.
        let mut host = unsafe { LogicHost::start(active, (&ticks as *const u64).cast()) }.unwrap();
        unsafe { host.tick((&mut ticks as *mut u64).cast(), std::ptr::null(), 1) }.unwrap();
        build(LOGIC_ABI_VERSION + 1, 10, 0, 0);
        assert!(unsafe { prepare(&artifact, &shadow_dir) }.is_err());
        assert!(old_shadow.exists());
        unsafe { host.tick((&mut ticks as *mut u64).cast(), std::ptr::null(), 2) }.unwrap();
        assert_eq!(ticks, 2);
        build(LOGIC_ABI_VERSION, 10, -1, 0);
        let rejected = unsafe { prepare(&artifact, &shadow_dir) }.unwrap();
        assert!(unsafe { host.swap(rejected, (&ticks as *const u64).cast()) }.is_err());
        assert!(old_shadow.exists());
        unsafe { host.tick((&mut ticks as *mut u64).cast(), std::ptr::null(), 3) }.unwrap();
        assert_eq!(ticks, 3);
        let checkpoint = HostContext {
            ctx: std::ptr::null_mut(),
            emit_packet: fixture_emit,
            disconnect_session: fixture_disconnect,
            get_state_blob: fixture_get,
            set_state_blob: fixture_set,
        };
        build(LOGIC_ABI_VERSION, 10, 0, -7);
        let rejected = unsafe { prepare(&artifact, &shadow_dir) }.unwrap();
        let Err((error, rejected)) = (unsafe {
            host.exchange_with_checkpoint(rejected, std::ptr::null(), Some(&checkpoint))
        }) else {
            panic!("candidate should reject the checkpoint");
        };
        assert!(error.contains("checkpoint restore failed: -7"));
        drop(rejected);
        assert!(old_shadow.exists());
        unsafe { host.tick((&mut ticks as *mut u64).cast(), std::ptr::null(), 4) }.unwrap();
        assert_eq!(ticks, 4);

        build(LOGIC_ABI_VERSION, 10, 0, 0);
        let candidate = unsafe { prepare(&artifact, &shadow_dir) }.unwrap();
        let shadow_path = candidate.shadow.clone();
        let Ok(retired) = (unsafe {
            host.exchange_with_checkpoint(candidate, std::ptr::null(), Some(&checkpoint))
        }) else {
            panic!("compatible candidate should activate");
        };
        assert!(old_shadow.exists());
        std::thread::spawn(move || drop(retired)).join().unwrap();
        assert!(!old_shadow.exists());
        unsafe { host.tick((&mut ticks as *mut u64).cast(), std::ptr::null(), 3) }.unwrap();
        assert_eq!(ticks, 14);
        drop(host);
        assert!(!shadow_path.exists());
        assert!(artifact.exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
