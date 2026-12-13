//! Safe Rust host wrappers and unified lifecycle/event trait for `RadAPI` v1.

pub use rad_core::radon_abi::{
    RAD_API_VERSION, RadonHostHandle, RadonHostVTable, RadonLifecycleVTable, RadonPluginDescriptor,
    RadonStrView, capabilities,
};

/// Safe Rust wrapper around the versioned [`RadonHostVTable`].
///
/// `Send`/`Sync` contract: this wrapper is `Clone + Copy` and the
/// `unsafe impl Send/Sync` below promise that the host behind
/// `handle`/`vtable` is safe to share and call from any thread — every
/// vtable function reachable through a shared `&RadonHost` may be invoked
/// concurrently. Hosts whose backing state is not thread-safe must not be
/// wrapped (or must synchronize internally) before handing the vtable to
/// a radon. The vtable must also outlive every clone of this wrapper.
#[derive(Clone, Copy)]
pub struct RadonHost {
    handle: RadonHostHandle,
    vtable: *const RadonHostVTable,
}

unsafe impl Send for RadonHost {}
unsafe impl Sync for RadonHost {}

/// Returns `true` when `vtable` is non-null, was allocated for at least
/// [`size_of::<RadonHostVTable>()`] bytes, and targets this crate's
/// `RAD_API_VERSION`.
fn vtable_is_supported(vtable: *const RadonHostVTable) -> bool {
    if vtable.is_null() {
        return false;
    }
    // Read the leading fields through raw field pointers only: forming
    // `&*vtable` here would require the *whole* struct to be valid
    // and aligned, which is exactly what validation is trying to
    // establish — a host that allocated only the prefix would make
    // that reference UB before the size check could reject it.
    //
    // SAFETY: the caller guarantees `vtable` is readable for at least
    // the leading `struct_size` field (offset 0); `addr_of!` plus
    // `read_unaligned` needs neither alignment nor a reference to the
    // full struct.
    let struct_size = unsafe { std::ptr::addr_of!((*vtable).struct_size).read_unaligned() };
    if (struct_size as usize) < std::mem::size_of::<RadonHostVTable>() {
        return false;
    }
    // SAFETY: `struct_size` (trusted per the caller contract for the
    // allocation behind `vtable`) covers the whole struct, so the
    // `api_version` field at offset 4 lies inside it; still read via
    // `addr_of!`/`read_unaligned` so no `&RadonHostVTable` is formed
    // merely for validation. References are formed only by
    // `vtable_ref`, after this check has passed.
    let api_version = unsafe { std::ptr::addr_of!((*vtable).api_version).read_unaligned() };
    api_version == RAD_API_VERSION
}

impl RadonHost {
    /// Wraps a raw host handle and vtable pointer after validation.
    ///
    /// Returns `None` when `vtable` is null, advertises a
    /// `struct_size` smaller than [`size_of::<RadonHostVTable>()`], or
    /// targets an unsupported `api_version` (see [`RAD_API_VERSION`]).
    /// Prefer this over the infallible [`from_raw`](Self::from_raw) when
    /// the caller can handle rejection.
    ///
    /// # Safety
    /// `vtable` (when non-null) must be valid for the lifetime of the
    /// returned wrapper, and the host behind `handle` must honour the
    /// `Send`/`Sync` contract documented on the struct.
    #[must_use]
    pub unsafe fn try_from_raw(
        handle: RadonHostHandle,
        vtable: *const RadonHostVTable,
    ) -> Option<Self> {
        vtable_is_supported(vtable).then_some(Self { handle, vtable })
    }

    /// Wraps a raw host handle and vtable pointer.
    ///
    /// The vtable is validated exactly as in
    /// [`try_from_raw`](Self::try_from_raw); when validation fails the
    /// returned host is *inert* — `capabilities()` is `0` and every host
    /// function is a no-op — rather than dereferencing a bad vtable. This
    /// keeps the historical infallible signature for existing callers;
    /// new code should prefer `try_from_raw` and reject bad hosts
    /// explicitly. (No longer `const`: validation reads the vtable.)
    ///
    /// # Safety
    /// `vtable` (when non-null) must be valid for the lifetime of `self`,
    /// and the host behind `handle` must honour the `Send`/`Sync` contract
    /// documented on the struct.
    #[must_use]
    pub unsafe fn from_raw(handle: RadonHostHandle, vtable: *const RadonHostVTable) -> Self {
        if vtable_is_supported(vtable) {
            Self { handle, vtable }
        } else {
            Self {
                handle,
                vtable: std::ptr::null(),
            }
        }
    }

    /// Returns the validated vtable, or `None` for an inert host
    /// (see [`from_raw`](Self::from_raw)).
    fn vtable_ref(&self) -> Option<&RadonHostVTable> {
        vtable_is_supported(self.vtable).then(|| unsafe { &*self.vtable })
    }

    /// Returns the host capability bitflags (`capabilities::*`), or `0`
    /// for an inert host built from an invalid vtable.
    #[must_use]
    pub fn capabilities(&self) -> u32 {
        self.vtable_ref().map_or(0, |vtable| vtable.capabilities)
    }

    /// Sends a chat message to `player` (or broadcasts if `player` is empty).
    pub fn send_chat(&self, player: &str, msg: &str) {
        if let Some(f) = self.vtable_ref().and_then(|vtable| vtable.send_chat) {
            unsafe {
                f(
                    self.handle,
                    RadonStrView::from_str(player),
                    RadonStrView::from_str(msg),
                );
            }
        }
    }

    /// Kicks `player` with `reason`.
    pub fn kick_player(&self, player: &str, reason: &str) {
        if let Some(f) = self.vtable_ref().and_then(|vtable| vtable.kick_player) {
            unsafe {
                f(
                    self.handle,
                    RadonStrView::from_str(player),
                    RadonStrView::from_str(reason),
                );
            }
        }
    }

    /// Registers a chat command name with the host.
    pub fn register_command(&self, command: &str) {
        if let Some(f) = self.vtable_ref().and_then(|vtable| vtable.register_command) {
            unsafe { f(self.handle, RadonStrView::from_str(command)) };
        }
    }

    /// Reads `radonfigs/<name>.toml` into a UTF-8 `String`, if present.
    #[must_use]
    pub fn read_radonfig(&self, name: &str) -> Option<String> {
        let f = self.vtable_ref()?.read_radonfig?;
        let mut buf = vec![0u8; 64 * 1024];
        let written = unsafe {
            f(
                self.handle,
                RadonStrView::from_str(name),
                buf.as_mut_ptr(),
                buf.len(),
            )
        };
        if written == 0 {
            return None;
        }
        buf.truncate(written.min(buf.len()));
        String::from_utf8(buf).ok()
    }

    /// Logs an informational message through the host logger.
    pub fn log_info(&self, msg: &str) {
        self.log(0, msg);
    }

    /// Logs a warning message through the host logger.
    pub fn log_warn(&self, msg: &str) {
        self.log(1, msg);
    }

    /// Logs an error message through the host logger.
    pub fn log_error(&self, msg: &str) {
        self.log(2, msg);
    }

    fn log(&self, level: u8, msg: &str) {
        if let Some(f) = self.vtable_ref().and_then(|vtable| vtable.log) {
            unsafe { f(self.handle, level, RadonStrView::from_str(msg)) };
        }
    }
}

/// Unified lifecycle & event trait for `RadServer`, `RadProxy`, and `RadLimbo` Radons.
pub trait RadonPlugin: Send + Sync {
    /// Called when the Radon is loaded.
    fn on_load(&mut self, _host: &RadonHost) {}

    /// Called when the host reloads (`rp reload`, `rs reload`, `rl reload`).
    fn on_reload(&mut self, _host: &RadonHost) {}

    /// Called before the Radon is unloaded or the host shuts down.
    fn on_shutdown(&mut self) {}

    /// Called when a player joins.
    fn on_player_join(&mut self, _host: &RadonHost, _username: &str) {}

    /// Called when a player leaves.
    fn on_player_leave(&mut self, _host: &RadonHost, _username: &str) {}

    /// Called when a player executes a chat command. Return `true` if handled.
    fn on_chat_command(&mut self, _host: &RadonHost, _username: &str, _command: &str) -> bool {
        false
    }

    /// Called on status ping.
    fn on_status_ping(&mut self, _host: &RadonHost, _remote_ip: &str) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_void;
    use std::sync::Mutex;

    #[derive(Default)]
    struct MockHostState {
        commands: Vec<String>,
        chats: Vec<(String, String)>,
        logs: Vec<(u8, String)>,
    }

    unsafe extern "C" fn mock_send_chat(
        host: RadonHostHandle,
        player: RadonStrView,
        msg: RadonStrView,
    ) {
        let state = unsafe { &*(host.ptr as *const Mutex<MockHostState>) };
        let mut g = state.lock().unwrap();
        g.chats.push((
            unsafe { player.as_str() }.to_owned(),
            unsafe { msg.as_str() }.to_owned(),
        ));
    }

    unsafe extern "C" fn mock_register_command(host: RadonHostHandle, cmd: RadonStrView) {
        let state = unsafe { &*(host.ptr as *const Mutex<MockHostState>) };
        state
            .lock()
            .unwrap()
            .commands
            .push(unsafe { cmd.as_str() }.to_owned());
    }

    unsafe extern "C" fn mock_read_radonfig(
        _host: RadonHostHandle,
        name: RadonStrView,
        out_ptr: *mut u8,
        out_cap: usize,
    ) -> usize {
        if unsafe { name.as_str() } != "template" {
            return 0;
        }
        let cfg = b"greeting = \"hello\"\n";
        let n = cfg.len().min(out_cap);
        unsafe { std::ptr::copy_nonoverlapping(cfg.as_ptr(), out_ptr, n) };
        n
    }

    unsafe extern "C" fn mock_log(host: RadonHostHandle, level: u8, msg: RadonStrView) {
        let state = unsafe { &*(host.ptr as *const Mutex<MockHostState>) };
        state
            .lock()
            .unwrap()
            .logs
            .push((level, unsafe { msg.as_str() }.to_owned()));
    }

    #[test]
    fn rad_api_v1_host_wrappers_and_capabilities_work() {
        assert_eq!(RAD_API_VERSION, 1);
        assert_eq!(capabilities::SERVER, 1);
        assert_eq!(capabilities::PROXY, 2);
        assert_eq!(capabilities::LIMBO, 4);

        let mock = Mutex::new(MockHostState::default());
        let vtable = RadonHostVTable {
            struct_size: std::mem::size_of::<RadonHostVTable>() as u32,
            api_version: RAD_API_VERSION,
            capabilities: capabilities::PROXY | capabilities::SERVER,
            send_chat: Some(mock_send_chat),
            kick_player: None,
            register_command: Some(mock_register_command),
            read_radonfig: Some(mock_read_radonfig),
            log: Some(mock_log),
        };
        let host = unsafe {
            RadonHost::from_raw(
                RadonHostHandle {
                    ptr: (&raw const mock).cast::<c_void>().cast_mut(),
                },
                &raw const vtable,
            )
        };

        assert_eq!(
            host.capabilities(),
            capabilities::PROXY | capabilities::SERVER
        );
        host.register_command("hello");
        host.send_chat("PI3AHUHA", "hi");
        host.log_info("loaded");
        assert_eq!(
            host.read_radonfig("template").as_deref(),
            Some("greeting = \"hello\"\n")
        );
        assert_eq!(host.read_radonfig("missing"), None);

        let g = mock.lock().unwrap();
        assert_eq!(g.commands, vec!["hello"]);
        assert_eq!(g.chats, vec![("PI3AHUHA".to_owned(), "hi".to_owned())]);
        assert_eq!(g.logs, vec![(0, "loaded".to_owned())]);
    }

    fn bare_vtable() -> RadonHostVTable {
        RadonHostVTable {
            struct_size: std::mem::size_of::<RadonHostVTable>() as u32,
            api_version: RAD_API_VERSION,
            capabilities: capabilities::SERVER,
            send_chat: Some(mock_send_chat),
            kick_player: None,
            register_command: Some(mock_register_command),
            read_radonfig: None,
            log: Some(mock_log),
        }
    }

    #[test]
    fn from_raw_rejects_null_small_and_wrong_version_vtables() {
        let mock = Mutex::new(MockHostState::default());
        let handle = RadonHostHandle {
            ptr: (&raw const mock).cast::<c_void>().cast_mut(),
        };

        // Null vtable: hard rejection via try_from_raw, inert via from_raw.
        assert!(unsafe { RadonHost::try_from_raw(handle, std::ptr::null()) }.is_none());
        let inert = unsafe { RadonHost::from_raw(handle, std::ptr::null()) };
        assert_eq!(inert.capabilities(), 0);
        inert.send_chat("PI3AHUHA", "must not reach host");
        inert.register_command("must not reach host");
        assert_eq!(inert.read_radonfig("template"), None);

        // Undersized struct: the host may only have allocated the prefix.
        let small = RadonHostVTable {
            struct_size: 4,
            ..bare_vtable()
        };
        assert!(unsafe { RadonHost::try_from_raw(handle, &raw const small) }.is_none());
        let inert = unsafe { RadonHost::from_raw(handle, &raw const small) };
        assert_eq!(inert.capabilities(), 0);

        // Wrong API version.
        let future = RadonHostVTable {
            api_version: RAD_API_VERSION + 1,
            ..bare_vtable()
        };
        assert!(unsafe { RadonHost::try_from_raw(handle, &raw const future) }.is_none());

        // A larger (append-only future) struct_size remains acceptable.
        let grown = RadonHostVTable {
            struct_size: (std::mem::size_of::<RadonHostVTable>() + 16) as u32,
            ..bare_vtable()
        };
        let host = unsafe { RadonHost::try_from_raw(handle, &raw const grown) }
            .expect("append-only larger vtable should validate");
        assert_eq!(host.capabilities(), capabilities::SERVER);

        // None of the inert hosts above reached the mock host.
        let g = mock.lock().unwrap();
        assert!(g.commands.is_empty() && g.chats.is_empty() && g.logs.is_empty());
    }

    #[test]
    fn from_raw_rejects_prefix_only_vtable_buffers() {
        let handle = RadonHostHandle {
            ptr: std::ptr::null_mut(),
        };

        // Buffer sized for exactly the first field (`struct_size`,
        // claiming only itself). Validation must reject it from that
        // field alone — without reading `api_version` past the buffer
        // and without forming a `&RadonHostVTable` over the prefix.
        let mut prefix4 = [0u8; 4];
        prefix4[..4].copy_from_slice(&4u32.to_ne_bytes());
        let ptr4 = prefix4.as_ptr().cast::<RadonHostVTable>();
        assert!(unsafe { RadonHost::try_from_raw(handle, ptr4) }.is_none());
        let inert = unsafe { RadonHost::from_raw(handle, ptr4) };
        assert_eq!(inert.capabilities(), 0);

        // Buffer sized for the first two fields, both plausible, but
        // `struct_size` still smaller than the full vtable: rejected
        // on size regardless of the matching `api_version`.
        let mut prefix8 = [0u8; 8];
        prefix8[..4].copy_from_slice(&8u32.to_ne_bytes());
        prefix8[4..8].copy_from_slice(&RAD_API_VERSION.to_ne_bytes());
        let ptr8 = prefix8.as_ptr().cast::<RadonHostVTable>();
        assert!(unsafe { RadonHost::try_from_raw(handle, ptr8) }.is_none());
        let inert = unsafe { RadonHost::from_raw(handle, ptr8) };
        assert_eq!(inert.capabilities(), 0);
        inert.send_chat("PI3AHUHA", "must not reach host");
    }
}
