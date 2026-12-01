//! Synchronous ABI v6 logic module for RadLimbo.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Mutex;

use bytes::{BufMut, BytesMut};
use rad_core::codec::{RawPacket, encode_packet};
use rad_core::logic_abi::{
    ByteView, HostContext, LOGIC_ABI_VERSION, LOGIC_OK, LogicVTable, PlaySessionInit,
};
use rad_core::packet::Packet;
use rad_core::packet::play::{
    KeepAliveClientbound, KeepAliveServerbound, PlayLogin, SynchronizePlayerPosition,
};
use rad_core::prelude::Decode;
use rad_core::types::VarInt;
use serde::{Deserialize, Serialize};

const CHECKPOINT_KEY: &[u8] = b"rad_limbo_checkpoint";
const MAGIC: &[u8] = b"RBLIMB01";
const LOGIC_ERR_INVALID_ARG: i32 = -1;
const LOGIC_ERR_INTERNAL: i32 = -2;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct LimboSessionState {
    pub session_id: u64,
    pub uuid: [u8; 16],
    pub username: String,
    pub keepalive_age_ms: u64,
    pub pending_keepalive: Option<i64>,
    pub queue_position: u32,
    pub reconnect_ticks_left: u32,
    pub last_seq: u64,
}

#[derive(Default, Serialize, Deserialize)]
pub struct LimboLogicState {
    pub sessions: HashMap<u64, LimboSessionState>,
    pub tick_count: u64,
}

static LIMBO_STATE: Mutex<Option<LimboLogicState>> = Mutex::new(None);

impl LimboLogicState {
    /// Registers a new Limbo session and emits void-world PlayLogin + SynchronizePlayerPosition.
    ///
    /// # Safety
    /// `host` must be valid for the duration of this call.
    pub unsafe fn handle_session_joined(
        &mut self,
        host: &HostContext,
        session_id: u64,
        uuid: [u8; 16],
        username: String,
    ) -> bool {
        if self.sessions.contains_key(&session_id) {
            return false;
        }
        let mut initial = BytesMut::new();
        if encode_packet(
            &PlayLogin {
                entity_id: (session_id & 0x7FFF_FFFF) as i32,
                is_hardcore: false,
                dimension_names: vec!["minecraft:the_end".into()],
                max_players: VarInt(1000),
                view_distance: VarInt(2),
                simulation_distance: VarInt(2),
                reduced_debug_info: false,
                enable_respawn_screen: false,
                do_limited_crafting: false,
                dimension_type: VarInt(2),
                dimension_name: "minecraft:the_end".into(),
                hashed_seed: 0,
                game_mode: 3,
                previous_game_mode: -1,
                is_debug: false,
                is_flat: true,
                portal_cooldown: VarInt(0),
                sea_level: VarInt(0),
                online_mode: false,
                enforces_secure_chat: false,
            },
            &mut initial,
        )
        .is_err()
        {
            return false;
        }
        if encode_packet(
            &SynchronizePlayerPosition {
                teleport_id: VarInt(1),
                x: 0.0,
                y: 64.0,
                z: 0.0,
                vx: 0.0,
                vy: 0.0,
                vz: 0.0,
                yaw: 0.0,
                pitch: 0.0,
                flags: 0,
            },
            &mut initial,
        )
        .is_err()
        {
            return false;
        }
        if !unsafe { (host.emit_packet)(host.ctx, session_id, initial.as_ptr(), initial.len()) } {
            return false;
        }
        let queue_position = (self.sessions.len() as u32) + 1;
        self.sessions.insert(
            session_id,
            LimboSessionState {
                session_id,
                uuid,
                username,
                keepalive_age_ms: 0,
                pending_keepalive: None,
                queue_position,
                reconnect_ticks_left: 200,
                last_seq: 0,
            },
        );
        true
    }

    /// Handles an inbound Play frame synchronously.
    pub fn handle_play_frame(&mut self, session_id: u64, seq: u64, frame: &RawPacket) -> bool {
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return false;
        };
        session.last_seq = seq;
        if frame.id == KeepAliveServerbound::ID
            && let Ok(ka) = frame.decode_as::<KeepAliveServerbound>()
            && session.pending_keepalive == Some(ka.id)
        {
            session.pending_keepalive = None;
            session.keepalive_age_ms = 0;
        }
        true
    }

    /// Advances keep-alive and reconnect timers for all Limbo sessions.
    ///
    /// # Safety
    /// `host` must be valid for the duration of this call.
    pub unsafe fn tick(&mut self, host: &HostContext, tick_number: u64) {
        self.tick_count = tick_number;
        let mut ka_bytes = BytesMut::new();
        let emit_ka = tick_number.is_multiple_of(300)
            && encode_packet(
                &KeepAliveClientbound {
                    id: tick_number as i64,
                },
                &mut ka_bytes,
            )
            .is_ok();
        let mut to_disconnect = Vec::new();
        for (&sid, session) in &mut self.sessions {
            session.keepalive_age_ms = session.keepalive_age_ms.saturating_add(50);
            session.reconnect_ticks_left = session.reconnect_ticks_left.saturating_sub(1);
            if session.pending_keepalive.is_some() && session.keepalive_age_ms >= 30_000 {
                to_disconnect.push(sid);
            } else if emit_ka
                && session.pending_keepalive.is_none()
                && unsafe { (host.emit_packet)(host.ctx, sid, ka_bytes.as_ptr(), ka_bytes.len()) }
            {
                session.pending_keepalive = Some(tick_number as i64);
            }
        }
        for sid in to_disconnect {
            unsafe { (host.disconnect_session)(host.ctx, sid) };
        }
    }

    pub fn handle_session_left(&mut self, session_id: u64) {
        self.sessions.remove(&session_id);
    }

    /// Serializes Limbo state into the host blob store.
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

    /// Restores Limbo state from the host blob store.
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

unsafe extern "C" fn limbo_on_load(_host: *const c_void) -> i32 {
    let mut guard = LIMBO_STATE.lock().unwrap_or_else(|p| p.into_inner());
    if guard.is_none() {
        *guard = Some(LimboLogicState::default());
    }
    LOGIC_OK
}

unsafe extern "C" fn limbo_on_unload(_host: *const c_void) -> i32 {
    let mut guard = LIMBO_STATE.lock().unwrap_or_else(|p| p.into_inner());
    *guard = None;
    LOGIC_OK
}

unsafe extern "C" fn limbo_tick(_state: *mut c_void, host: *const HostContext, tick: u64) -> i32 {
    if host.is_null() {
        return LOGIC_ERR_INVALID_ARG;
    }
    let host = unsafe { &*host };
    let mut guard = LIMBO_STATE.lock().unwrap_or_else(|p| p.into_inner());
    let Some(st) = guard.as_mut() else {
        return LOGIC_ERR_INTERNAL;
    };
    unsafe { st.tick(host, tick) };
    LOGIC_OK
}

unsafe extern "C" fn limbo_on_session_joined(
    _state: *mut c_void,
    host: *const HostContext,
    init: *const PlaySessionInit,
) -> i32 {
    if host.is_null() || init.is_null() {
        return LOGIC_ERR_INVALID_ARG;
    }
    let host = unsafe { &*host };
    let init = unsafe { &*init };
    let username = if init.username.ptr.is_null() || init.username.len == 0 {
        String::new()
    } else {
        let slice = unsafe { std::slice::from_raw_parts(init.username.ptr, init.username.len) };
        String::from_utf8_lossy(slice).into_owned()
    };
    let mut guard = LIMBO_STATE.lock().unwrap_or_else(|p| p.into_inner());
    let Some(st) = guard.as_mut() else {
        return LOGIC_ERR_INTERNAL;
    };
    if unsafe { st.handle_session_joined(host, init.session_id, init.uuid, username) } {
        LOGIC_OK
    } else {
        LOGIC_ERR_INTERNAL
    }
}

unsafe extern "C" fn limbo_on_play_frame(
    _state: *mut c_void,
    _host: *const HostContext,
    session_id: u64,
    seq: u64,
    frame: ByteView,
) -> i32 {
    if frame.ptr.is_null() {
        return LOGIC_ERR_INVALID_ARG;
    }
    let mut slice = unsafe { std::slice::from_raw_parts(frame.ptr, frame.len) };
    let Ok(id) = VarInt::decode(&mut slice) else {
        return LOGIC_ERR_INVALID_ARG;
    };
    let pkt = RawPacket {
        id: id.0,
        payload: bytes::Bytes::copy_from_slice(slice),
    };
    let mut guard = LIMBO_STATE.lock().unwrap_or_else(|p| p.into_inner());
    let Some(st) = guard.as_mut() else {
        return LOGIC_ERR_INTERNAL;
    };
    if st.handle_play_frame(session_id, seq, &pkt) {
        LOGIC_OK
    } else {
        LOGIC_ERR_INTERNAL
    }
}

unsafe extern "C" fn limbo_on_session_left(
    _state: *mut c_void,
    _host: *const HostContext,
    session_id: u64,
) -> i32 {
    let mut guard = LIMBO_STATE.lock().unwrap_or_else(|p| p.into_inner());
    let Some(st) = guard.as_mut() else {
        return LOGIC_ERR_INTERNAL;
    };
    st.handle_session_left(session_id);
    LOGIC_OK
}

unsafe extern "C" fn limbo_save_state(host: *const HostContext) -> i32 {
    if host.is_null() {
        return LOGIC_ERR_INVALID_ARG;
    }
    let host = unsafe { &*host };
    let guard = LIMBO_STATE.lock().unwrap_or_else(|p| p.into_inner());
    let Some(st) = guard.as_ref() else {
        return LOGIC_ERR_INTERNAL;
    };
    if unsafe { st.save_state(host) } {
        LOGIC_OK
    } else {
        LOGIC_ERR_INTERNAL
    }
}

unsafe extern "C" fn limbo_restore_state(host: *const HostContext) -> i32 {
    if host.is_null() {
        return LOGIC_ERR_INVALID_ARG;
    }
    let host = unsafe { &*host };
    let mut guard = LIMBO_STATE.lock().unwrap_or_else(|p| p.into_inner());
    let Some(st) = guard.as_mut() else {
        return LOGIC_ERR_INTERNAL;
    };
    if unsafe { st.restore_state(host) } {
        LOGIC_OK
    } else {
        LOGIC_ERR_INTERNAL
    }
}

/// Exports the ABI v6 `LogicVTable` for `rad_limbo_logic`.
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
        on_load: Some(limbo_on_load),
        tick: Some(limbo_tick),
        handle_play_packet: None,
        on_unload: Some(limbo_on_unload),
        on_session_joined: Some(limbo_on_session_joined),
        on_play_frame: Some(limbo_on_play_frame),
        on_session_left: Some(limbo_on_session_left),
        save_state: Some(limbo_save_state),
        restore_state: Some(limbo_restore_state),
    };
    unsafe { *out = table };
    LOGIC_OK
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn release_limbo_hot_swap_continuity_under_2ms() {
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

        let mut st1 = LimboLogicState::default();
        assert!(unsafe { st1.handle_session_joined(&host, 1, [7; 16], "LimboUser".into()) });
        for seq in 1..=20u64 {
            let mut buf = BytesMut::new();
            encode_packet(&KeepAliveClientbound { id: seq as i64 }, &mut buf).unwrap();
            let mut slice = &buf[..];
            let _len = VarInt::decode(&mut slice).unwrap();
            let id = VarInt::decode(&mut slice).unwrap();
            let pkt = RawPacket {
                id: id.0,
                payload: bytes::Bytes::copy_from_slice(slice),
            };
            assert!(st1.handle_play_frame(1, seq, &pkt));
        }

        let mut st2 = LimboLogicState::default();
        let t0 = Instant::now();
        assert!(unsafe { st1.save_state(&host) });
        assert!(unsafe { st2.restore_state(&host) });
        let elapsed = t0.elapsed();
        println!("LIMBO_HOT_SWAP_PAUSE_US={}", elapsed.as_micros());

        assert_eq!(st2.sessions.get(&1).unwrap().last_seq, 20);
        assert!(host_state.disconnected.lock().unwrap().is_empty());
        assert!(elapsed < std::time::Duration::from_millis(2));
    }
}
