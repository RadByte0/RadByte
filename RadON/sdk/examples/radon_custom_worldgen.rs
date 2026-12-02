//! Example `RadON` plugin providing custom chunk worldgen and a 20 TPS tick hook.

use radon::prelude::*;

struct CustomWorldGenRadon {
    ticks: u64,
}

impl WorldGenProvider for CustomWorldGenRadon {
    fn generate_chunk(&self, _chunk_x: i32, _chunk_z: i32, blocks: &mut [u16]) -> Flow {
        for slot in blocks.iter_mut() {
            *slot = 1;
        }
        Flow::Edit
    }
}

impl TickHook for CustomWorldGenRadon {
    fn on_tick(&mut self, tick: u64) {
        self.ticks = tick;
    }
}

impl Radon for CustomWorldGenRadon {
    fn on_block_break(&mut self, _player: Handle, block: BlockId) -> Flow {
        if block == BlockId(7) {
            Flow::Stop
        } else {
            Flow::Pass
        }
    }
}

fn main() {
    let mut mod_inst = CustomWorldGenRadon { ticks: 0 };
    let mut chunk = [0u16; 16];
    assert_eq!(mod_inst.generate_chunk(0, 0, &mut chunk), Flow::Edit);
    TickHook::on_tick(&mut mod_inst, 20);
    assert_eq!(mod_inst.ticks, 20);
}
