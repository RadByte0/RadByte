//! ABI v6 host runtime for RadLimbo.

use std::collections::HashMap;
use std::ffi::c_void;
use std::time::Duration;

use bytes::Bytes;
use rad_core::logic_abi::{ByteView, HostContext, LOGIC_OK, LogicVTable, PlaySessionInit};
use tokio::sync::mpsc;
use tokio::time::{MissedTickBehavior, interval};

/// Pure byte-stream input events sent from RadLimbo connection tasks to the tick loop.
#[allow(dead_code)]
pub enum LimboTickInput {
    SessionJoined {
        session_id: u64,
        uuid: [u8; 16],
        username: String,
        tx: mpsc::Sender<Bytes>,
    },
    InboundFrame {
        session_id: u64,
        seq: u64,
        payload: Bytes,
    },
    SessionLeft {
        session_id: u64,
    },
}

struct LimboHostState {
    sessions: HashMap<u64, mpsc::Sender<Bytes>>,
    blobs: HashMap<Vec<u8>, Vec<u8>>,
}

unsafe extern "C" fn limbo_emit_packet(
    ctx: *mut c_void,
    session_id: u64,
    ptr: *const u8,
    len: usize,
) -> bool {
    if ctx.is_null() || ptr.is_null() {
        return false;
    }
    let state = unsafe { &*(ctx as *const LimboHostState) };
    let Some(tx) = state.sessions.get(&session_id) else {
        return false;
    };
    let bytes = Bytes::copy_from_slice(unsafe { std::slice::from_raw_parts(ptr, len) });
    tx.try_send(bytes).is_ok()
}

unsafe extern "C" fn limbo_disconnect_session(ctx: *mut c_void, session_id: u64) -> bool {
    if ctx.is_null() {
        return false;
    }
    let state = unsafe { &mut *(ctx as *mut LimboHostState) };
    state.sessions.remove(&session_id).is_some()
}

unsafe extern "C" fn limbo_get_state_blob(
    ctx: *mut c_void,
    key: ByteView,
    out: *mut u8,
    cap: usize,
) -> usize {
    if ctx.is_null() || key.ptr.is_null() {
        return usize::MAX;
    }
    let state = unsafe { &*(ctx as *const LimboHostState) };
    let k = unsafe { std::slice::from_raw_parts(key.ptr, key.len) };
    let Some(val) = state.blobs.get(k) else {
        return usize::MAX;
    };
    if !out.is_null() && cap >= val.len() {
        unsafe { std::ptr::copy_nonoverlapping(val.as_ptr(), out, val.len()) };
    }
    val.len()
}

unsafe extern "C" fn limbo_set_state_blob(ctx: *mut c_void, key: ByteView, val: ByteView) -> bool {
    if ctx.is_null() || key.ptr.is_null() || val.ptr.is_null() {
        return false;
    }
    let state = unsafe { &mut *(ctx as *mut LimboHostState) };
    let k = unsafe { std::slice::from_raw_parts(key.ptr, key.len) }.to_vec();
    let v = unsafe { std::slice::from_raw_parts(val.ptr, val.len) }.to_vec();
    state.blobs.insert(k, v);
    true
}

fn load_limbo_vtable() -> LogicVTable {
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
    let status = unsafe {
        rad_limbo_logic::rad_logic_get_vtable(&mut table, std::mem::size_of::<LogicVTable>())
    };
    assert_eq!(status, LOGIC_OK, "rad_limbo_logic vtable init failed");
    table
}

/// Spawns the 20 TPS synchronous ABI v6 tick loop for RadLimbo.
pub fn spawn_limbo_tick_loop(
    mut rx: mpsc::Receiver<LimboTickInput>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let table = load_limbo_vtable();
        if let Some(on_load) = table.on_load {
            unsafe { on_load(std::ptr::null()) };
        }
        let mut host_state = LimboHostState {
            sessions: HashMap::new(),
            blobs: HashMap::new(),
        };
        let mut ticker = interval(Duration::from_millis(50));
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut tick_num: u64 = 0;

        loop {
            ticker.tick().await;
            tick_num = tick_num.wrapping_add(1);
            let host = HostContext {
                ctx: (&mut host_state as *mut LimboHostState) as *mut c_void,
                emit_packet: limbo_emit_packet,
                disconnect_session: limbo_disconnect_session,
                get_state_blob: limbo_get_state_blob,
                set_state_blob: limbo_set_state_blob,
            };

            let batch = rx.len();
            for _ in 0..batch {
                let Ok(input) = rx.try_recv() else {
                    break;
                };
                match input {
                    LimboTickInput::SessionJoined {
                        session_id,
                        uuid,
                        username,
                        tx,
                    } => {
                        host_state.sessions.insert(session_id, tx);
                        if let Some(cb) = table.on_session_joined {
                            let init = PlaySessionInit {
                                session_id,
                                uuid,
                                username: ByteView {
                                    ptr: username.as_ptr(),
                                    len: username.len(),
                                },
                            };
                            unsafe { cb(std::ptr::null_mut(), &host, &init) };
                        }
                    }
                    LimboTickInput::InboundFrame {
                        session_id,
                        seq,
                        payload,
                    } => {
                        if let Some(cb) = table.on_play_frame {
                            let view = ByteView {
                                ptr: payload.as_ptr(),
                                len: payload.len(),
                            };
                            unsafe { cb(std::ptr::null_mut(), &host, session_id, seq, view) };
                        }
                    }
                    LimboTickInput::SessionLeft { session_id } => {
                        if let Some(cb) = table.on_session_left {
                            unsafe { cb(std::ptr::null_mut(), &host, session_id) };
                        }
                        host_state.sessions.remove(&session_id);
                    }
                }
            }

            if let Some(tick_cb) = table.tick {
                unsafe { tick_cb(std::ptr::null_mut(), &host, tick_num) };
            }
        }
    })
}
