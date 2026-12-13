//! Hook trait and event types for the Horizon-shaped guest API.
//!
//! This module mirrors the Horizon `Hooks` trait surface that RadON can serve
//! from WASM guests. Only the server-side subset that maps onto existing
//! RadON host functions is implemented; client/render hooks are intentionally
//! absent because RadON is a server-side mod host.

use crate::host::ServerHost;

/// Outcome of a hook invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    /// Allow the action to proceed.
    Continue,
    /// Cancel the action (e.g. a chat message, block break or damage).
    Cancel,
}

/// Converts a [`Flow`] into the RadON WASM action code the host expects.
///
/// `Flow::Continue` maps to [`radon_abi::wasm::ACTION_CONTINUE`] (`0`, the
/// same value as `ACTION_ALLOW`) and `Flow::Cancel` maps to
/// [`radon_abi::wasm::ACTION_CANCEL`] (`1`).
pub fn flow_to_action(flow: Flow) -> i32 {
    match flow {
        Flow::Continue => radon_abi::wasm::ACTION_CONTINUE,
        Flow::Cancel => radon_abi::wasm::ACTION_CANCEL,
    }
}

/// Converts a RadON WASM action code into a [`Flow`].
///
/// Only the allow code (`0`) continues; any other value is treated as a
/// cancellation so an unknown code never accidentally allows an action.
pub fn action_to_flow(code: i32) -> Flow {
    if code == radon_abi::wasm::ACTION_ALLOW {
        Flow::Continue
    } else {
        Flow::Cancel
    }
}

/// Phase of a server tick, when the host reports one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TickPhase {
    /// The host did not report a phase.
    Unknown,
    /// Before world and entity updates.
    Start,
    /// After world and entity updates.
    End,
}

/// Event data for [`Hooks::player_logged_in`].
#[derive(Debug)]
pub struct PlayerLoggedInEvent<'a> {
    /// Username of the joining player.
    pub name: &'a str,
    /// Entity id of the joining player.
    pub entity_id: i32,
}

/// Event data for [`Hooks::player_logged_out`].
#[derive(Debug)]
pub struct PlayerLoggedOutEvent<'a> {
    /// Username of the leaving player.
    pub name: &'a str,
    /// Entity id of the leaving player.
    pub entity_id: i32,
}

/// Event data for [`Hooks::server_chat`].
#[derive(Debug)]
pub struct ServerChatEvent<'a> {
    /// Username of the chatting player.
    pub player: &'a str,
    /// Entity id of the chatting player.
    pub entity_id: i32,
    /// Chat text. The RadON host does not yet forward chat text to guests,
    /// so this starts empty; a mod may fill it, but edits are not sent back.
    pub message: &'a mut String,
}

/// Event data for [`Hooks::break_block`].
#[derive(Debug)]
pub struct BreakBlockEvent<'a> {
    /// Username of the player breaking the block.
    pub player: &'a str,
    /// Block x coordinate.
    pub x: i32,
    /// Block y coordinate.
    pub y: i32,
    /// Block z coordinate.
    pub z: i32,
    /// Global block state id being broken.
    pub state_id: i32,
}

/// Event data for [`Hooks::entity_place`].
#[derive(Debug)]
pub struct EntityPlaceEvent<'a> {
    /// Username of the player placing the block.
    pub player: &'a str,
    /// Block x coordinate.
    pub x: i32,
    /// Block y coordinate.
    pub y: i32,
    /// Block z coordinate.
    pub z: i32,
    /// Global block state id being placed.
    pub state_id: i32,
}

/// Event data for [`Hooks::living_damage`].
#[derive(Debug)]
pub struct LivingDamageEvent {
    /// Entity id receiving the damage.
    pub entity_id: i32,
    /// Amount of damage.
    pub amount: f32,
}

/// Event data for [`Hooks::server_tick`].
#[derive(Debug)]
pub struct ServerTickEvent {
    /// Monotonic server tick counter.
    pub tick: i64,
    /// Tick phase, when known.
    pub phase: TickPhase,
}

/// Trait mirroring the Horizon `Hooks` interface for the server subset of
/// hooks that RadON can actually serve.
///
/// Implement this trait for your mod type and pass it to
/// [`crate::horizon_mod`]. Every method has a default no-op (or allow)
/// implementation, so a mod overrides only the hooks it needs.
pub trait Hooks: Send + Sync {
    /// Called when a player joins the server.
    fn player_logged_in(&self, _host: &mut ServerHost, _event: &mut PlayerLoggedInEvent<'_>) {}

    /// Called when a player leaves the server.
    fn player_logged_out(&self, _host: &mut ServerHost, _event: &mut PlayerLoggedOutEvent<'_>) {}

    /// Called when a player sends a chat message.
    ///
    /// Return [`Flow::Cancel`] to suppress the message.
    fn server_chat(&self, _host: &mut ServerHost, _event: &mut ServerChatEvent<'_>) -> Flow {
        Flow::Continue
    }

    /// Called when a player breaks a block.
    ///
    /// Return [`Flow::Cancel`] to suppress the break.
    fn break_block(&self, _host: &mut ServerHost, _event: &mut BreakBlockEvent<'_>) -> Flow {
        Flow::Continue
    }

    /// Called when a player places a block.
    ///
    /// Return [`Flow::Cancel`] to suppress the placement.
    fn entity_place(&self, _host: &mut ServerHost, _event: &mut EntityPlaceEvent<'_>) -> Flow {
        Flow::Continue
    }

    /// Called when an entity takes damage.
    ///
    /// Return [`Flow::Cancel`] to suppress the damage.
    fn living_damage(&self, _host: &mut ServerHost, _event: &mut LivingDamageEvent) -> Flow {
        Flow::Continue
    }

    /// Called once per server tick.
    fn server_tick(&self, _host: &mut ServerHost, _event: &mut ServerTickEvent) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flow_maps_to_radon_action_codes() {
        assert_eq!(flow_to_action(Flow::Continue), 0);
        assert_eq!(flow_to_action(Flow::Cancel), 1);
        assert_eq!(
            flow_to_action(Flow::Continue),
            radon_abi::wasm::ACTION_CONTINUE
        );
        assert_eq!(flow_to_action(Flow::Cancel), radon_abi::wasm::ACTION_CANCEL);
        // The hook host compares against ACTION_CANCEL; ALLOW and CONTINUE
        // are both 0, so continuing never cancels.
        assert_eq!(radon_abi::wasm::ACTION_ALLOW, 0);
    }

    #[test]
    fn action_codes_round_trip_through_flow() {
        assert_eq!(action_to_flow(0), Flow::Continue);
        assert_eq!(action_to_flow(1), Flow::Cancel);
        // Unknown codes fail safe as a cancellation.
        assert_eq!(action_to_flow(7), Flow::Cancel);
        assert_eq!(action_to_flow(-1), Flow::Cancel);
        for flow in [Flow::Continue, Flow::Cancel] {
            assert_eq!(action_to_flow(flow_to_action(flow)), flow);
        }
    }

    #[test]
    fn default_hooks_continue() {
        struct Empty;
        impl Hooks for Empty {}
        let mut host = ServerHost::new();
        let mut message = String::new();
        let mut chat = ServerChatEvent {
            player: "steve",
            entity_id: 1,
            message: &mut message,
        };
        assert_eq!(Empty.server_chat(&mut host, &mut chat), Flow::Continue);
        let mut damage = LivingDamageEvent {
            entity_id: 1,
            amount: 2.0,
        };
        assert_eq!(Empty.living_damage(&mut host, &mut damage), Flow::Continue);
    }
}
