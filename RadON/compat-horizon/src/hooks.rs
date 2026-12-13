//! Hook trait and the `horizon_mod!` export generator for Horizon guests.
//!
//! This module mirrors the Horizon `Hooks` trait surface that RadON can serve
//! from WASM guests. Only the server-side subset that maps onto existing
//! RadON host functions is implemented; client/render hooks are intentionally
//! absent because RadON is a server-side proxy/server mod host.

use crate::host::HostHandle;

/// Outcome of a hook invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    /// Allow the action to proceed.
    Continue,
    /// Cancel the action (e.g. block placement, chat message).
    Cancel,
}

/// Convert a RadON action code into a [`Flow`].
pub fn flow_to_action(code: i32) -> Flow {
    match code {
        0 => Flow::Continue,
        _ => Flow::Cancel,
    }
}

/// Server-side hook context.
pub struct ServerHost<'a> {
    handle: crate::sys::RadonHostHandle,
    _marker: std::marker::PhantomData<&'a ()>,
}

impl<'a> ServerHost<'a> {
    pub(crate) fn new(handle: crate::sys::RadonHostHandle) -> Self {
        Self { handle, _marker: std::marker::PhantomData }
    }

    /// Send a chat message to a player (empty username = broadcast).
    pub fn broadcast_chat(&self, text: &str) {
        unsafe {
            crate::sys::rad_broadcast_chat(text.as_ptr(), text.len() as i32);
        }
    }

    /// Send a chat message to a specific player.
    pub fn tell(&self, player: &str, text: &str) {
        unsafe {
            crate::sys::rad_send_chat(
                player.as_ptr(),
                player.len() as i32,
                text.as_ptr(),
                text.len() as i32,
            );
        }
    }

    /// Set a block at absolute coordinates.
    pub fn set_block(&self, x: i32, y: i32, z: i32, state_id: i32) -> i32 {
        unsafe { crate::sys::rad_set_block(x, y, z, state_id) }
    }
}

/// Trait mirroring the Horizon `Hooks` interface for the server subset of
/// hooks that RadON can actually serve. Implement this trait for your mod
/// type and pass it to [`crate::horizon_mod`].
pub trait Hooks: Send + Sync {
    /// Called when a player joins the server.
    fn player_logged_in(&self, _host: &mut ServerHost<'_>, _username: &str, _entity_id: i32) {}

    /// Called when a player leaves the server.
    fn player_logged_out(&self, _host: &mut ServerHost<'_>, _username: &str, _entity_id: i32) {}

    /// Called when a player sends a chat message. Return `Flow::Cancel` to
    /// suppress the message.
    fn server_chat(&self, _host: &mut ServerHost<'_>, _username: &str, _message: &mut str) -> Flow {
        Flow::Continue
    }

    /// Called when a player breaks a block.
    fn break_block(&self, _host: &mut ServerHost<'_>, _x: i32, _y: i32, _z: i32, _state_id: i32) -> Flow {
        Flow::Continue
    }

    /// Called when a player places a block.
    fn entity_place(&self, _host: &mut ServerHost<'_>, _x: i32, _y: i32, _z: i32, _state_id: i32) -> Flow {
        Flow::Continue
    }

    /// Called every server tick.
    fn server_tick(&self, _host: &mut ServerHost<'_>, _tick: i64) {}

    /// Called when a player attacks another entity.
    fn attack_entity(&self, _host: &mut ServerHost<'_>, _attacker_id: i32, _target_id: i32) -> Flow {
        Flow::Continue
    }

    /// Called when a player takes damage.
    fn living_damage(&self, _host: &mut ServerHost<'_>, _entity_id: i32, _amount: f32) -> Flow {
        Flow::Continue
    }

    /// Called when a player opens/closes a container.
    fn container_click(&self, _host: &mut ServerHost<'_>, _player_id: i32, _window_id: i32, _slot: i32, _button: i32, _action: i32) -> Flow {
        Flow::Continue
    }

    /// Called when a player uses an item on a block.
    fn use_item_on(&self, _host: &mut ServerHost<'_>, _player_id: i32, _block_x: i32, _block_y: i32, _block_z: i32, _face: i32) -> Flow {
        Flow::Continue
    }
}
