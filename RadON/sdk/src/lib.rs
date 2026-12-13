//! Safe Rust developer SDK for `RadON` plugins (native + `wasm32`).
//!
//! ## WASM worldgen guest ABI (Stage 2b-2)
//!
//! A `wasm32` radon may additionally act as a worldgen guest by
//! exporting the three functions named by the [`WORLDGEN_*_EXPORT`]
//! constants:
//!
//! - `radon_worldgen_chunk(cx: i32, cz: i32, seed: i64, dimension: i32,
//!   min_y: i32, height: i32) -> i32` — generate one chunk column;
//!   return `1` when the block buffer is filled, `0` to decline (the
//!   host keeps its vanilla-generated column).
//! - `radon_worldgen_blocks() -> i32` — pointer into guest-owned memory
//!   holding a flat `u16` block-state buffer.
//! - `radon_worldgen_blocks_len() -> i32` — buffer element count; must
//!   equal `16 * height * 16` for the height of the last chunk call.
//!
//! Buffer order is section-major: element
//! `((y - min_y) << 8) | ((z & 15) << 4) | (x & 15)`, i.e. the
//! concatenation of the column's 16x16x16 sections from `min_y` upward.
//! Write the *whole* buffer on every call (pooled instances keep guest
//! memory between chunks). Block states are the host version's global
//! state IDs; resolve names once through the host import
//! `radbyte.rad_resolve_block(name_ptr: i32, name_len: i32) -> i32`
//! (default state for the name, or `-1`) and cache the result —
//! instances are pooled per worker thread, so statics survive.
//!
//! Host semantics: vanilla generation runs first, then a guest buffer
//! overwrites block states (biomes/structures from vanilla stand).
//! Decline, trap, timeout, or any invalid block state in the buffer
//! keeps the vanilla column — worldgen guests can never fail chunk
//! generation. Detection is by export presence at load (the guest must
//! import nothing beyond `rad_resolve_block` to register as worldgen).
//! Native in-process guests use the [`WorldGenProvider`] trait instead;
//! that trait is unchanged by this ABI.

#![warn(missing_docs)]

pub use radon_abi as abi;
pub use radon_abi::wasm;
pub use radon_abi::{
    Flow, Handle, HookMask, RAD_API_VERSION, RADON_ABI_VERSION, RADON_HOST_API_VERSION, RadonHost,
    RadonHostHandle, RadonHostVTable, RadonLifecycleVTable, RadonPlugin, RadonPluginDescriptor,
    RadonStrView, capabilities, targets,
};

/// Pre-resolved block registry ID (resolved once on load for zero-alloc hot paths).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlockId(pub u32);

/// Pre-resolved item registry ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ItemId(pub u32);

/// Pre-resolved entity type registry ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EntityTypeId(pub u32);

/// Guest export the host calls to generate (or decline) one chunk
/// column: `(cx: i32, cz: i32, seed: i64, dimension: i32, min_y: i32,
/// height: i32) -> i32`, `1` = buffer filled, `0` = decline.
pub const WORLDGEN_CHUNK_EXPORT: &str = "radon_worldgen_chunk";
/// Guest export returning the pointer to the guest-owned flat `u16`
/// block buffer (index `((y-min_y) << 8) | ((z&15) << 4) | (x&15)`).
pub const WORLDGEN_BLOCKS_EXPORT: &str = "radon_worldgen_blocks";
/// Guest export returning the block buffer element count (must equal
/// `16 * height * 16`).
pub const WORLDGEN_BLOCKS_LEN_EXPORT: &str = "radon_worldgen_blocks_len";
/// Host import (module `"radbyte"`): `rad_resolve_block(name_ptr: i32,
/// name_len: i32) -> i32` -> default block state ID for the name, or
/// `-1` when unknown. The only host function worldgen guests may import.
pub const WORLDGEN_RESOLVE_BLOCK_IMPORT: &str = "rad_resolve_block";
/// `dimension` argument for the Overworld in `radon_worldgen_chunk`.
pub const WORLDGEN_DIM_OVERWORLD: i32 = 0;
/// `dimension` argument for the Nether in `radon_worldgen_chunk`.
pub const WORLDGEN_DIM_NETHER: i32 = 1;
/// `dimension` argument for the End in `radon_worldgen_chunk`.
pub const WORLDGEN_DIM_END: i32 = 2;

/// Subsystem override provider for custom chunk world generation.
///
/// This is the in-process **native** guest trait (Stage 2c territory);
/// `wasm32` guests implement the worldgen ABI documented at the crate
/// root instead (see the [`WORLDGEN_*_EXPORT`] constants), and the host
/// adapts both behind the same vanilla-first overwrite semantics.
pub trait WorldGenProvider: Send + Sync {
    /// Generates or mutates chunk block states for `(chunk_x, chunk_z)`.
    /// Returning [`Flow::Stop`] or [`Flow::Edit`] overrides default generation.
    fn generate_chunk(&self, chunk_x: i32, chunk_z: i32, blocks: &mut [u16]) -> Flow;
}

/// 20 TPS tick callback hook.
pub trait TickHook: Send + Sync {
    /// Called once per server tick.
    fn on_tick(&mut self, tick: u64);
}

/// Unified `RadON` plugin trait with default no-op implementations.
pub trait Radon: Send + Sync {
    /// Called when the Radon is loaded.
    fn on_load(&mut self) {}
    /// Called on `reload`.
    fn on_reload(&mut self) {}
    /// Called before unload or shutdown.
    fn on_shutdown(&mut self) {}
    /// Intercepts inbound packets; return [`Flow::Edit`] or [`Flow::Stop`] to modify/drop.
    fn on_packet_inbound(&mut self, _player: Handle, _packet_id: i32, _buf: &mut [u8]) -> Flow {
        Flow::Pass
    }
    /// Intercepts outbound packets; return [`Flow::Edit`] or [`Flow::Stop`] to modify/drop.
    fn on_packet_outbound(&mut self, _player: Handle, _packet_id: i32, _buf: &mut [u8]) -> Flow {
        Flow::Pass
    }
    /// Cancellable block break event.
    fn on_block_break(&mut self, _player: Handle, _block: BlockId) -> Flow {
        Flow::Pass
    }
    /// Cancellable block place event.
    fn on_block_place(&mut self, _player: Handle, _block: BlockId) -> Flow {
        Flow::Pass
    }
    /// Cancellable entity damage event.
    fn on_entity_damage(&mut self, _entity: Handle, _amount: f32) -> Flow {
        Flow::Pass
    }
    /// 20 TPS tick hook.
    fn on_tick(&mut self, _tick: u64) {}
}

/// Executes a Radon callback with panic isolation (`catch_unwind`).
pub fn run_isolated<F, R>(f: F, fallback: R) -> R
where
    F: FnOnce() -> R + std::panic::UnwindSafe,
{
    std::panic::catch_unwind(f).unwrap_or(fallback)
}

/// Common `RadON` SDK prelude.
pub mod prelude {
    pub use crate::{
        BlockId, EntityTypeId, Flow, Handle, HookMask, ItemId, RAD_API_VERSION, RADON_ABI_VERSION,
        RADON_HOST_API_VERSION, Radon, RadonHost, RadonHostHandle, RadonHostVTable,
        RadonLifecycleVTable, RadonPlugin, RadonPluginDescriptor, RadonStrView, TickHook,
        WORLDGEN_BLOCKS_EXPORT, WORLDGEN_BLOCKS_LEN_EXPORT, WORLDGEN_CHUNK_EXPORT,
        WORLDGEN_DIM_END, WORLDGEN_DIM_NETHER, WORLDGEN_DIM_OVERWORLD,
        WORLDGEN_RESOLVE_BLOCK_IMPORT, WorldGenProvider, capabilities, run_isolated, targets, wasm,
    };
}

#[cfg(test)]
mod tests {
    use super::prelude::*;

    struct TestRadon;
    impl Radon for TestRadon {
        fn on_block_break(&mut self, _player: Handle, block: BlockId) -> Flow {
            if block == BlockId(7) {
                Flow::Stop
            } else {
                Flow::Pass
            }
        }
    }

    #[test]
    fn radon_host_and_wasm_contracts_reexported_from_abi() {
        // Host contract moved from `RadAPI` v1 into `radon-abi` (Stage 1a);
        // the SDK re-exports it so guests/hosts need only depend on `radon`.
        assert_eq!(RADON_HOST_API_VERSION, 1);
        assert_eq!(RAD_API_VERSION, RADON_HOST_API_VERSION);
        assert_eq!(capabilities::LIMBO, targets::LIMBO);
        let handle = RadonHostHandle {
            ptr: std::ptr::null_mut(),
        };
        assert!(unsafe { RadonHost::try_from_raw(handle, std::ptr::null()) }.is_none());
        let inert = unsafe { RadonHost::from_raw(handle, std::ptr::null()) };
        assert_eq!(inert.capabilities(), 0);
        let _descriptor = RadonPluginDescriptor {
            struct_size: std::mem::size_of::<RadonPluginDescriptor>() as u32,
            api_version: RADON_HOST_API_VERSION,
            capabilities: capabilities::SERVER,
            id: RadonStrView::from_str("demo"),
            version: RadonStrView::from_str("0.1.0"),
        };
        let _lifecycle: Option<RadonLifecycleVTable> = None;
        let _vtable: Option<RadonHostVTable> = None;
        assert_eq!(wasm::ACTION_ALLOW, 0);
        assert!(wasm::username().is_empty());
        // Worldgen guest ABI constants (Stage 2b-2): export names and the
        // dimension mapping the host passes to `radon_worldgen_chunk`.
        assert_eq!(WORLDGEN_CHUNK_EXPORT, "radon_worldgen_chunk");
        assert_eq!(WORLDGEN_BLOCKS_EXPORT, "radon_worldgen_blocks");
        assert_eq!(WORLDGEN_BLOCKS_LEN_EXPORT, "radon_worldgen_blocks_len");
        assert_eq!(WORLDGEN_RESOLVE_BLOCK_IMPORT, "rad_resolve_block");
        assert_eq!(WORLDGEN_DIM_OVERWORLD, 0);
        assert_eq!(WORLDGEN_DIM_NETHER, 1);
        assert_eq!(WORLDGEN_DIM_END, 2);
    }

    #[test]
    fn radon_flow_and_panic_isolation_work() {
        let mut r = TestRadon;
        assert_eq!(r.on_block_break(Handle(1), BlockId(7)), Flow::Stop);
        assert_eq!(r.on_block_break(Handle(1), BlockId(1)), Flow::Pass);
        let res = run_isolated(|| -> Flow { panic!("boom") }, Flow::Pass);
        assert_eq!(res, Flow::Pass);
    }
}
