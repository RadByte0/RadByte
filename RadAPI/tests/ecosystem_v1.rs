//! Cross-launcher integration test for `RadAPI` v1 (`SERVER`, `PROXY`, `LIMBO`).

use std::ffi::c_void;
use std::sync::Mutex;

use rad_api::v1::plugin::{RadonHostHandle, RadonHostVTable, RadonStrView};
use rad_api::v1::{RAD_API_VERSION, RadonHost, RadonPlugin, capabilities};

#[derive(Default)]
struct LauncherHost {
    commands: Vec<String>,
    chats: Vec<(String, String)>,
    kicks: Vec<(String, String)>,
}

unsafe extern "C" fn host_send_chat(
    host: RadonHostHandle,
    player: RadonStrView,
    msg: RadonStrView,
) {
    let state = unsafe { &*(host.ptr as *const Mutex<LauncherHost>) };
    state.lock().unwrap().chats.push((
        unsafe { player.as_str() }.to_owned(),
        unsafe { msg.as_str() }.to_owned(),
    ));
}

unsafe extern "C" fn host_kick(host: RadonHostHandle, player: RadonStrView, reason: RadonStrView) {
    let state = unsafe { &*(host.ptr as *const Mutex<LauncherHost>) };
    state.lock().unwrap().kicks.push((
        unsafe { player.as_str() }.to_owned(),
        unsafe { reason.as_str() }.to_owned(),
    ));
}

unsafe extern "C" fn host_register_command(host: RadonHostHandle, cmd: RadonStrView) {
    let state = unsafe { &*(host.ptr as *const Mutex<LauncherHost>) };
    state
        .lock()
        .unwrap()
        .commands
        .push(unsafe { cmd.as_str() }.to_owned());
}

#[derive(Default)]
struct EcosystemRadon {
    reloaded: usize,
    joined: Vec<String>,
    left: Vec<String>,
    pings: usize,
    shut_down: bool,
}

impl RadonPlugin for EcosystemRadon {
    fn on_load(&mut self, host: &RadonHost) {
        host.register_command("eco");
    }

    fn on_reload(&mut self, _host: &RadonHost) {
        self.reloaded += 1;
    }

    fn on_shutdown(&mut self) {
        self.shut_down = true;
    }

    fn on_player_join(&mut self, host: &RadonHost, username: &str) {
        self.joined.push(username.to_owned());
        host.send_chat(username, "welcome");
    }

    fn on_player_leave(&mut self, _host: &RadonHost, username: &str) {
        self.left.push(username.to_owned());
    }

    fn on_chat_command(&mut self, host: &RadonHost, username: &str, command: &str) -> bool {
        if command == "eco" {
            host.send_chat(username, "ok");
            return true;
        }
        false
    }

    fn on_status_ping(&mut self, _host: &RadonHost, _remote_ip: &str) {
        self.pings += 1;
    }
}

#[test]
fn template_radon_lifecycle_works_across_server_proxy_and_limbo() {
    for cap in [
        capabilities::SERVER,
        capabilities::PROXY,
        capabilities::LIMBO,
    ] {
        let state = Mutex::new(LauncherHost::default());
        let vtable = RadonHostVTable {
            struct_size: std::mem::size_of::<RadonHostVTable>() as u32,
            api_version: RAD_API_VERSION,
            capabilities: cap,
            send_chat: Some(host_send_chat),
            kick_player: Some(host_kick),
            register_command: Some(host_register_command),
            read_radonfig: None,
            log: None,
        };
        let host = unsafe {
            RadonHost::from_raw(
                RadonHostHandle {
                    ptr: (&raw const state).cast::<c_void>().cast_mut(),
                },
                &raw const vtable,
            )
        };
        assert_eq!(host.capabilities(), cap);

        let mut radon = EcosystemRadon::default();
        radon.on_load(&host);
        radon.on_status_ping(&host, "127.0.0.1");
        radon.on_player_join(&host, "PI3AHUHA");
        assert!(radon.on_chat_command(&host, "PI3AHUHA", "eco"));
        assert!(!radon.on_chat_command(&host, "PI3AHUHA", "unknown"));
        radon.on_reload(&host);
        radon.on_player_leave(&host, "PI3AHUHA");
        radon.on_shutdown();

        assert_eq!(radon.reloaded, 1);
        assert_eq!(radon.pings, 1);
        assert_eq!(radon.joined, vec!["PI3AHUHA"]);
        assert_eq!(radon.left, vec!["PI3AHUHA"]);
        assert!(radon.shut_down);

        let g = state.lock().unwrap();
        assert_eq!(g.commands, vec!["eco"]);
        assert_eq!(g.chats.len(), 2);
    }
}
