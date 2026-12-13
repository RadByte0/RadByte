//! Optional, clean-room **source-level compatibility shim** for a small,
//! server-side subset of the Horizon mod API (`mod_api`) on top of RadON WASM
//! guests.
//!
//! # What this is (and is not)
//!
//! This crate lets a mod author keep a Horizon-shaped `Hooks` implementation
//! and recompile it into a `.wasm` RadON guest. It is **not** a Horizon
//! runtime, does not load `.hmod` packages, and does not reproduce Horizon's
//! C/WASM ABI. Horizon's native route (mixin / bridge / loop / module /
//! internals patching) and its client API (render, GUI, input, ~600 hooks)
//! are deliberately absent: unsupported API is a **compile error**, not a
//! silent no-op.
//!
//! Authors can mechanically alias the shim while porting:
//!
//! ```rust,ignore
//! use radon_compat_horizon as mod_api;
//! use mod_api::{Hooks, horizon_mod};
//!
//! struct MyMod;
//! impl Hooks for MyMod {
//!     // override only the supported methods you need
//! }
//! horizon_mod!(MyMod);
//! ```
//!
//! Note: the real `#[mod_api::horizon_mod]` is a proc macro from a separate
//! Horizon crate; this shim provides a `macro_rules!` equivalent with a
//! deliberately smaller surface (no priority / receive-cancelled attributes,
//! no `register_commands` collector).
//!
//! # Hook mapping (RadON `v26_3` WASM exports)
//!
//! | Horizon hook (shim trait method) | RadON export | Result mapping |
//! |---|---|---|
//! | `player_logged_in` | `radon_on_player_join(entity_id)` | listen |
//! | `player_logged_out` | `radon_on_player_quit(entity_id)` | listen |
//! | `server_chat` | `radon_on_player_chat(entity_id)` | `Flow` → `ACTION_ALLOW` / `ACTION_CANCEL` |
//! | `break_block` | `radon_on_block_break(x,y,z,state_id)` | `Flow` → allow/cancel |
//! | `entity_place` | `radon_on_block_place(x,y,z,state_id)` | `Flow` → allow/cancel |
//! | `living_damage` | `radon_on_player_damage(entity_id,amount)` | `Flow` → allow/cancel |
//! | `server_tick` | `radon_on_server_tick(tick)` | listen (no Horizon phases) |
//! | `messages().broadcast(Text)` | `rad_broadcast_chat` | `ServerHost::broadcast` |
//! | `player.tell(Text)` | `rad_send_chat` | `ServerHost::tell` (triggering player only) |
//! | `level.set_block(...)` | `rad_set_block` | `ServerHost::set_block` |
//! | config access | `rad_get_config` | `ServerHost::config` |
//!
//! Host-side deny reason uses `rad_set_deny_reason`, which RadON exposes on
//! the proxy side only; see [`hooks::Hooks::player_login`].
//!
//! # Features
//!
//! * `wasm-shim` (default) — `horizon_mod!` export generator and guest
//!   `rad_*` host imports.
//! * `native-shim` — re-exports of `radon_abi`'s native `RadonHost` vtable
//!   helpers. No Horizon client API is gated behind any feature.
//! * `worldgen` — [`worldgen::ChunkGenerator`] / [`worldgen::ChunkAccess`]
//!   and the `horizon_worldgen!` export generator. Use with
//!   `default-features = false` on a worldgen-only guest: RadON registers a
//!   WASM module as a worldgen guest only when it imports nothing beyond
//!   `rad_resolve_block`.
//!
//! See `docs/RADON_HORIZON_COMPAT.md` for the audited Horizon revision,
//! manifest translation, limitations and clean-room/legal notes.

#![warn(missing_docs)]

#[doc(hidden)]
pub mod sys;

pub mod hooks;
pub mod host;
pub mod parts;
pub mod registrar;

#[cfg(feature = "native-shim")]
pub mod native;
#[cfg(feature = "worldgen")]
pub mod worldgen;

pub use hooks::{Flow, Hooks};
pub use host::ServerHost;
#[cfg(feature = "wasm-shim")]
pub use host::ShimHost;

/// Generates the RadON WASM guest exports corresponding to the subset of
/// Horizon `Hooks` methods that RadON can serve.
///
/// Invoke once, at module scope:
///
/// ```rust,ignore
/// use radon_compat_horizon::{Hooks, horizon_mod};
///
/// #[derive(Default)]
/// struct MyMod;
/// impl Hooks for MyMod {}
/// horizon_mod!(MyMod);
/// ```
///
/// `$ty` must implement `Default + Hooks + Send + Sync + 'static`. The
/// generated exports use a `OnceLock<$ty>`; a type with lifetime parameters
/// can be passed as a concrete instantiation (`MyMod<'static>`). Only the
/// seven 1:1 hooks listed in the crate docs are exported — Horizon's
/// priority / `receive_cancelled` attributes and `register_commands` are not
/// available.
///
/// The macro emits `#[unsafe(no_mangle)]` symbols, so do not also hand-write
/// the same `radon_on_*` exports and do not invoke this macro twice in one
/// crate.
#[cfg(feature = "wasm-shim")]
#[macro_export]
macro_rules! horizon_mod {
    ($ty:ty) => {
        static HORIZON_MOD_STATE: ::std::sync::OnceLock<$ty> = ::std::sync::OnceLock::new();

        fn __horizon_mod_state() -> &'static $ty {
            HORIZON_MOD_STATE.get_or_init(|| <$ty as ::std::default::Default>::default())
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn radon_on_player_join(entity_id: i32) {
            let name = $crate::sys::username();
            let mut host = $crate::host::ShimHost;
            let mut event = $crate::hooks::PlayerLoggedInEvent {
                name: &name,
                entity_id,
            };
            <$ty as $crate::hooks::Hooks>::player_logged_in(
                __horizon_mod_state(),
                &mut host,
                &mut event,
            );
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn radon_on_player_quit(entity_id: i32) {
            let name = $crate::sys::username();
            let mut host = $crate::host::ShimHost;
            let mut event = $crate::hooks::PlayerLoggedOutEvent {
                name: &name,
                entity_id,
            };
            <$ty as $crate::hooks::Hooks>::player_logged_out(
                __horizon_mod_state(),
                &mut host,
                &mut event,
            );
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn radon_on_player_chat(entity_id: i32) -> i32 {
            let name = $crate::sys::username();
            // RadON does not yet expose chat text to WASM guests; the shim
            // supplies an empty buffer so Horizon-shaped code compiles.
            let mut message = ::std::string::String::new();
            let mut host = $crate::host::ShimHost;
            let mut event = $crate::hooks::ServerChatEvent {
                player: &name,
                entity_id,
                message: &mut message,
            };
            let flow = <$ty as $crate::hooks::Hooks>::server_chat(
                __horizon_mod_state(),
                &mut host,
                &mut event,
            );
            $crate::hooks::flow_to_action(flow)
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn radon_on_block_break(x: i32, y: i32, z: i32, state_id: i32) -> i32 {
            let player = $crate::sys::username();
            let mut host = $crate::host::ShimHost;
            let mut event = $crate::hooks::BreakBlockEvent {
                player: &player,
                x,
                y,
                z,
                state_id,
            };
            let flow = <$ty as $crate::hooks::Hooks>::break_block(
                __horizon_mod_state(),
                &mut host,
                &mut event,
            );
            $crate::hooks::flow_to_action(flow)
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn radon_on_block_place(x: i32, y: i32, z: i32, state_id: i32) -> i32 {
            let player = $crate::sys::username();
            let mut host = $crate::host::ShimHost;
            let mut event = $crate::hooks::EntityPlaceEvent {
                player: &player,
                x,
                y,
                z,
                state_id,
            };
            let flow = <$ty as $crate::hooks::Hooks>::entity_place(
                __horizon_mod_state(),
                &mut host,
                &mut event,
            );
            $crate::hooks::flow_to_action(flow)
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn radon_on_player_damage(entity_id: i32, amount: f32) -> i32 {
            let mut host = $crate::host::ShimHost;
            let mut event = $crate::hooks::LivingDamageEvent { entity_id, amount };
            let flow = <$ty as $crate::hooks::Hooks>::living_damage(
                __horizon_mod_state(),
                &mut host,
                &mut event,
            );
            $crate::hooks::flow_to_action(flow)
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn radon_on_server_tick(tick: i64) {
            let mut host = $crate::host::ShimHost;
            let mut event = $crate::hooks::ServerTickEvent {
                tick,
                phase: $crate::hooks::TickPhase::Unknown,
            };
            <$ty as $crate::hooks::Hooks>::server_tick(
                __horizon_mod_state(),
                &mut host,
                &mut event,
            );
        }
    };
}
