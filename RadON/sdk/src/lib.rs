//! Safe Rust developer SDK for `RadON` plugins (native + `wasm32`).

#![warn(missing_docs)]

pub use radon_abi as abi;
pub use radon_abi::{Flow, Handle, HookMask, RADON_ABI_VERSION, targets};

/// Pre-resolved block registry ID (resolved once on load for zero-alloc hot paths).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlockId(pub u32);

/// Pre-resolved item registry ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ItemId(pub u32);

/// Pre-resolved entity type registry ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EntityTypeId(pub u32);

/// Subsystem override provider for custom chunk world generation.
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
        BlockId, EntityTypeId, Flow, Handle, HookMask, ItemId, RADON_ABI_VERSION, Radon, TickHook,
        WorldGenProvider, run_isolated, targets,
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
    fn radon_flow_and_panic_isolation_work() {
        let mut r = TestRadon;
        assert_eq!(r.on_block_break(Handle(1), BlockId(7)), Flow::Stop);
        assert_eq!(r.on_block_break(Handle(1), BlockId(1)), Flow::Pass);
        let res = run_isolated(|| -> Flow { panic!("boom") }, Flow::Pass);
        assert_eq!(res, Flow::Pass);
    }
}
