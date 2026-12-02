//! Safe Rust host wrappers and unified lifecycle/event trait for `RadAPI` v1.

pub use rad_core::radon_abi::{
    RAD_API_VERSION, RadonHostHandle, RadonHostVTable, RadonLifecycleVTable, RadonPluginDescriptor,
    RadonStrView, capabilities,
};

/// Safe Rust wrapper around the versioned [`RadonHostVTable`].
#[derive(Clone, Copy)]
pub struct RadonHost {
    handle: RadonHostHandle,
    vtable: *const RadonHostVTable,
}

unsafe impl Send for RadonHost {}
unsafe impl Sync for RadonHost {}

impl RadonHost {
    /// Wraps a raw host handle and vtable pointer.
    ///
    /// # Safety
    /// `vtable` must be non-null and valid for the lifetime of `self`.
    #[must_use]
    pub const unsafe fn from_raw(handle: RadonHostHandle, vtable: *const RadonHostVTable) -> Self {
        Self { handle, vtable }
    }

    /// Returns the host capability bitflags (`capabilities::*`).
    #[must_use]
    pub fn capabilities(&self) -> u32 {
        unsafe { (*self.vtable).capabilities }
    }

    /// Sends a chat message to `player` (or broadcasts if `player` is empty).
    pub fn send_chat(&self, player: &str, msg: &str) {
        if let Some(f) = unsafe { (*self.vtable).send_chat } {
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
        if let Some(f) = unsafe { (*self.vtable).kick_player } {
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
        if let Some(f) = unsafe { (*self.vtable).register_command } {
            unsafe { f(self.handle, RadonStrView::from_str(command)) };
        }
    }

    /// Reads `radonfigs/<name>.toml` into a UTF-8 `String`, if present.
    #[must_use]
    pub fn read_radonfig(&self, name: &str) -> Option<String> {
        let f = unsafe { (*self.vtable).read_radonfig }?;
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
        if let Some(f) = unsafe { (*self.vtable).log } {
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
}
