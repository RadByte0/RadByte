//! Minimal native Radon guest (cdylib). Implements the RadON native ABI v1:
//! - `radon_native_init(host_vtable_ptr, handle)` — store the host handle & vtable.
//! - `radon_on_player_join(entity_id)` / `radon_on_player_chat(entity_id)` -> i32.
//!
//! Guest-side catch_unwind in every hook is mandatory: on Windows/MSVC an
//! unwinding extern "C" aborts the host process before any host-side
//! catch_unwind can observe it.

use radon_abi::host::{RadonHost, RadonHostHandle, RadonHostVTable};
use std::os::raw::c_void;
use std::panic::catch_unwind;
use std::sync::OnceLock;

const PANICKED: i32 = i32::MIN;

static STATE: OnceLock<(usize, usize)> = OnceLock::new();

fn with_host<F: FnOnce(&RadonHost) -> i32>(f: F) -> i32 {
    let (handle_ptr, vtable_ptr) = match STATE.get() {
        Some(s) => *s,
        None => return PANICKED,
    };
    // SAFETY: handle was obtained from the host at init time and points to a
    // live RadonHost; vtable is static for the guest lifetime.
    let handle = RadonHostHandle { ptr: handle_ptr as *mut c_void };
    let host = unsafe { RadonHost::from_raw(handle, vtable_ptr as *const RadonHostVTable) };
    f(&host)
}

#[unsafe(no_mangle)]
pub extern "C" fn radon_native_init(
    host_vtable: *const RadonHostVTable,
    handle: RadonHostHandle,
) -> i32 {
    let _ = STATE.set((handle.ptr as usize, host_vtable as usize));
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn radon_on_player_join(entity_id: i32) -> i32 {
    catch_unwind(|| {
        with_host(|host| {
            let _ = host.log_info(&format!(
                "[native radon] player joined: entity_id={entity_id}"
            ));
            0
        })
    })
    .unwrap_or(PANICKED)
}

#[unsafe(no_mangle)]
pub extern "C" fn radon_on_player_chat(entity_id: i32) -> i32 {
    catch_unwind(|| {
        with_host(|host| {
            let _ = host.log_info(&format!(
                "[native radon] player chat from entity_id={entity_id}"
            ));
            0
        })
    })
    .unwrap_or(PANICKED)
}

#[unsafe(no_mangle)]
pub extern "C" fn radon_on_player_quit(entity_id: i32) -> i32 {
    catch_unwind(|| {
        with_host(|host| {
            let _ = host.log_info(&format!(
                "[native radon] player quit: entity_id={entity_id}"
            ));
            0
        })
    })
    .unwrap_or(PANICKED)
}

#[unsafe(no_mangle)]
pub extern "C" fn radon_on_server_tick(tick: i64) -> i32 {
    catch_unwind(|| {
        with_host(|host| {
            let _ = host.log_info(&format!("[native radon] tick={tick}"));
            0
        })
    })
    .unwrap_or(PANICKED)
}

// Guest-side panic safety: every hook above must catch panics itself because,
// on Windows/MSVC an unwinding extern "C" aborts the host process before any
// host-side catch_unwind can observe it.

