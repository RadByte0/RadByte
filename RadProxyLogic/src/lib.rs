//! Synchronous ABI v6 logic module for RadProxy.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Mutex;

use bytes::BufMut;
use rad_core::logic_abi::{
    ByteView, HostContext, LOGIC_ABI_VERSION, LOGIC_OK, LogicVTable, PlaySessionInit,
};
use serde::{Deserialize, Serialize};

const CHECKPOINT_KEY: &[u8] = b"rad_proxy_checkpoint";
const MAGIC: &[u8] = b"RBPRXY01";
const LOGIC_ERR_INVALID_ARG: i32 = -1;
const LOGIC_ERR_INTERNAL: i32 = -2;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProxySessionMeta {
    pub session_id: u64,
    pub uuid: [u8; 16],
    pub username: String,
    pub backend: String,
    pub last_seq: u64,
}

#[derive(Default, Serialize, Deserialize)]
pub struct ProxyLogicState {
    pub routes: HashMap<String, String>,
    pub default_backend: String,
    pub motd: String,
    pub sessions: HashMap<u64, ProxySessionMeta>,
    pub rate_limits: HashMap<String, u32>,
    pub tick_count: u64,
}

static PROXY_STATE: Mutex<Option<ProxyLogicState>> = Mutex::new(None);

impl ProxyLogicState {
    /// Registers a proxied session with its selected backend.
    pub fn handle_session_joined(
        &mut self,
        session_id: u64,
        uuid: [u8; 16],
        username: String,
    ) -> bool {
        if self.sessions.contains_key(&session_id) {
            return false;
        }
        let backend = if self.default_backend.is_empty() {
            "default".to_string()
        } else {
            self.default_backend.clone()
        };
        self.sessions.insert(
            session_id,
            ProxySessionMeta {
                session_id,
                uuid,
                username,
                backend,
                last_seq: 0,
            },
        );
        true
    }

    /// Processes an inbound frame for a proxied session and forwards/rewrites it synchronously.
    ///
    /// # Safety
    /// `host` must be valid for the duration of this call.
    pub unsafe fn handle_play_frame(
        &mut self,
        host: &HostContext,
        session_id: u64,
        seq: u64,
        payload: &[u8],
    ) -> bool {
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return false;
        };
        session.last_seq = seq;
        unsafe { (host.emit_packet)(host.ctx, session_id, payload.as_ptr(), payload.len()) }
    }

    pub fn handle_session_left(&mut self, session_id: u64) {
        self.sessions.remove(&session_id);
    }

    pub fn tick(&mut self, tick_number: u64) {
        self.tick_count = tick_number;
        if tick_number.is_multiple_of(20) {
            self.rate_limits.clear();
        }
    }

    /// Serializes proxy routing, session mappings, and rate-limit counters into the host blob store.
    ///
    /// # Safety
    /// `host` must be valid for the duration of this call.
    pub unsafe fn save_state(&self, host: &HostContext) -> bool {
        let Ok(json) = serde_json::to_vec(self) else {
            return false;
        };
        let mut blob = Vec::with_capacity(MAGIC.len() + json.len());
        blob.put_slice(MAGIC);
        blob.put_slice(&json);
        let key = ByteView {
            ptr: CHECKPOINT_KEY.as_ptr(),
            len: CHECKPOINT_KEY.len(),
        };
        let val = ByteView {
            ptr: blob.as_ptr(),
            len: blob.len(),
        };
        unsafe { (host.set_state_blob)(host.ctx, key, val) }
    }

    /// Restores proxy state from the host blob store.
    ///
    /// # Safety
    /// `host` must be valid for the duration of this call.
    pub unsafe fn restore_state(&mut self, host: &HostContext) -> bool {
        let key = ByteView {
            ptr: CHECKPOINT_KEY.as_ptr(),
            len: CHECKPOINT_KEY.len(),
        };
        let size = unsafe { (host.get_state_blob)(host.ctx, key, std::ptr::null_mut(), 0) };
        if size == 0 || size == usize::MAX {
            return false;
        }
        let mut buf = vec![0u8; size];
        let copied = unsafe { (host.get_state_blob)(host.ctx, key, buf.as_mut_ptr(), size) };
        if copied != size {
            return false;
        }
        let Some(rest) = buf.strip_prefix(MAGIC) else {
            return false;
        };
        let Ok(restored) = serde_json::from_slice::<Self>(rest) else {
            return false;
        };
        *self = restored;
        true
    }
}

unsafe extern "C" fn proxy_on_load(_host: *const c_void) -> i32 {
    let mut guard = PROXY_STATE.lock().unwrap_or_else(|p| p.into_inner());
    if guard.is_none() {
        *guard = Some(ProxyLogicState::default());
    }
    LOGIC_OK
}

unsafe extern "C" fn proxy_on_unload(_host: *const c_void) -> i32 {
    let mut guard = PROXY_STATE.lock().unwrap_or_else(|p| p.into_inner());
    *guard = None;
    LOGIC_OK
}

unsafe extern "C" fn proxy_tick(_state: *mut c_void, _host: *const HostContext, tick: u64) -> i32 {
    let mut guard = PROXY_STATE.lock().unwrap_or_else(|p| p.into_inner());
    let Some(st) = guard.as_mut() else {
        return LOGIC_ERR_INTERNAL;
    };
    st.tick(tick);
    LOGIC_OK
}

unsafe extern "C" fn proxy_on_session_joined(
    _state: *mut c_void,
    _host: *const HostContext,
    init: *const PlaySessionInit,
) -> i32 {
    if init.is_null() {
        return LOGIC_ERR_INVALID_ARG;
    }
    let init = unsafe { &*init };
    let username = if init.username.ptr.is_null() || init.username.len == 0 {
        String::new()
    } else {
        let slice = unsafe { std::slice::from_raw_parts(init.username.ptr, init.username.len) };
        String::from_utf8_lossy(slice).into_owned()
    };
    let mut guard = PROXY_STATE.lock().unwrap_or_else(|p| p.into_inner());
    let Some(st) = guard.as_mut() else {
        return LOGIC_ERR_INTERNAL;
    };
    if st.handle_session_joined(init.session_id, init.uuid, username) {
        LOGIC_OK
    } else {
        LOGIC_ERR_INTERNAL
    }
}

unsafe extern "C" fn proxy_on_play_frame(
    _state: *mut c_void,
    host: *const HostContext,
    session_id: u64,
    seq: u64,
    frame: ByteView,
) -> i32 {
    if host.is_null() || frame.ptr.is_null() {
        return LOGIC_ERR_INVALID_ARG;
    }
    let host = unsafe { &*host };
    let payload = unsafe { std::slice::from_raw_parts(frame.ptr, frame.len) };
    let mut guard = PROXY_STATE.lock().unwrap_or_else(|p| p.into_inner());
    let Some(st) = guard.as_mut() else {
        return LOGIC_ERR_INTERNAL;
    };
    if unsafe { st.handle_play_frame(host, session_id, seq, payload) } {
        LOGIC_OK
    } else {
        LOGIC_ERR_INTERNAL
    }
}

unsafe extern "C" fn proxy_on_session_left(
    _state: *mut c_void,
    _host: *const HostContext,
    session_id: u64,
) -> i32 {
    let mut guard = PROXY_STATE.lock().unwrap_or_else(|p| p.into_inner());
    let Some(st) = guard.as_mut() else {
        return LOGIC_ERR_INTERNAL;
    };
    st.handle_session_left(session_id);
    LOGIC_OK
}

unsafe extern "C" fn proxy_save_state(host: *const HostContext) -> i32 {
    if host.is_null() {
        return LOGIC_ERR_INVALID_ARG;
    }
    let host = unsafe { &*host };
    let guard = PROXY_STATE.lock().unwrap_or_else(|p| p.into_inner());
    let Some(st) = guard.as_ref() else {
        return LOGIC_ERR_INTERNAL;
    };
    if unsafe { st.save_state(host) } {
        LOGIC_OK
    } else {
        LOGIC_ERR_INTERNAL
    }
}

unsafe extern "C" fn proxy_restore_state(host: *const HostContext) -> i32 {
    if host.is_null() {
        return LOGIC_ERR_INVALID_ARG;
    }
    let host = unsafe { &*host };
    let mut guard = PROXY_STATE.lock().unwrap_or_else(|p| p.into_inner());
    let Some(st) = guard.as_mut() else {
        return LOGIC_ERR_INTERNAL;
    };
    if unsafe { st.restore_state(host) } {
        LOGIC_OK
    } else {
        LOGIC_ERR_INTERNAL
    }
}

/// Exports the ABI v6 `LogicVTable` for `rad_proxy_logic`.
///
/// # Safety
/// `out` must be a valid, non-null pointer to [`LogicVTable`] with `size == size_of::<LogicVTable>()`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rad_logic_get_vtable(out: *mut LogicVTable, size: usize) -> i32 {
    if out.is_null() || size != std::mem::size_of::<LogicVTable>() {
        return LOGIC_ERR_INVALID_ARG;
    }
    let table = LogicVTable {
        abi_version: LOGIC_ABI_VERSION,
        struct_size: std::mem::size_of::<LogicVTable>() as u32,
        on_load: Some(proxy_on_load),
        tick: Some(proxy_tick),
        handle_play_packet: None,
        on_unload: Some(proxy_on_unload),
        on_session_joined: Some(proxy_on_session_joined),
        on_play_frame: Some(proxy_on_play_frame),
        on_session_left: Some(proxy_on_session_left),
        save_state: Some(proxy_save_state),
        restore_state: Some(proxy_restore_state),
    };
    unsafe { *out = table };
    LOGIC_OK
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn release_proxy_hot_swap_continuity_under_2ms() {
        struct TestHost {
            blobs: Mutex<HashMap<Vec<u8>, Vec<u8>>>,
            emitted: Mutex<Vec<(u64, Vec<u8>)>>,
            disconnected: Mutex<Vec<u64>>,
        }
        unsafe extern "C" fn emit(ctx: *mut c_void, sid: u64, ptr: *const u8, len: usize) -> bool {
            let h = unsafe { &*(ctx as *const TestHost) };
            let b = unsafe { std::slice::from_raw_parts(ptr, len) };
            h.emitted.lock().unwrap().push((sid, b.to_vec()));
            true
        }
        unsafe extern "C" fn disc(ctx: *mut c_void, sid: u64) -> bool {
            let h = unsafe { &*(ctx as *const TestHost) };
            h.disconnected.lock().unwrap().push(sid);
            true
        }
        unsafe extern "C" fn get_b(
            ctx: *mut c_void,
            k: ByteView,
            out: *mut u8,
            cap: usize,
        ) -> usize {
            let h = unsafe { &*(ctx as *const TestHost) };
            let ks = unsafe { std::slice::from_raw_parts(k.ptr, k.len) };
            let map = h.blobs.lock().unwrap();
            let Some(v) = map.get(ks) else {
                return usize::MAX;
            };
            if !out.is_null() && cap >= v.len() {
                unsafe { std::ptr::copy_nonoverlapping(v.as_ptr(), out, v.len()) };
            }
            v.len()
        }
        unsafe extern "C" fn set_b(ctx: *mut c_void, k: ByteView, v: ByteView) -> bool {
            let h = unsafe { &*(ctx as *const TestHost) };
            let ks = unsafe { std::slice::from_raw_parts(k.ptr, k.len) }.to_vec();
            let vs = unsafe { std::slice::from_raw_parts(v.ptr, v.len) }.to_vec();
            h.blobs.lock().unwrap().insert(ks, vs);
            true
        }

        let host_state = TestHost {
            blobs: Mutex::new(HashMap::new()),
            emitted: Mutex::new(Vec::new()),
            disconnected: Mutex::new(Vec::new()),
        };
        let host = HostContext {
            ctx: (&host_state as *const TestHost) as *mut c_void,
            emit_packet: emit,
            disconnect_session: disc,
            get_state_blob: get_b,
            set_state_blob: set_b,
        };

        let mut st1 = ProxyLogicState {
            default_backend: "mayak".into(),
            motd: "RadProxy".into(),
            ..Default::default()
        };
        assert!(st1.handle_session_joined(1, [9; 16], "ProxyUser".into()));
        for seq in 1..=20u64 {
            assert!(unsafe { st1.handle_play_frame(&host, 1, seq, &[1, 2, seq as u8]) });
        }

        let mut st2 = ProxyLogicState::default();
        let t0 = Instant::now();
        assert!(unsafe { st1.save_state(&host) });
        assert!(unsafe { st2.restore_state(&host) });
        let elapsed = t0.elapsed();
        println!("PROXY_HOT_SWAP_PAUSE_US={}", elapsed.as_micros());

        assert_eq!(st2.sessions.get(&1).unwrap().backend, "mayak");
        assert_eq!(st2.sessions.get(&1).unwrap().last_seq, 20);
        assert!(host_state.disconnected.lock().unwrap().is_empty());
        assert!(elapsed < std::time::Duration::from_millis(2));
    }
}
