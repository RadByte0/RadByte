//! Minimal WASM worldgen guest for `RadServer` (`wasm32-unknown-unknown`).
//!
//! It exports the three `WORLDGEN_*_EXPORT` names from the RadON SDK and
//! imports only `radbyte.rad_resolve_block` (`WORLDGEN_RESOLVE_BLOCK_IMPORT`).
//! The guest fills the flat `u16` section-major column buffer with bedrock
//! in the bottom eight sections and air everywhere else. Pooled instances
//! keep their linear memory between chunks, so every call rewrites the
//! *whole* buffer. Non-Overworld dimensions are declined (`0`), which keeps
//! the host's vanilla column.

use std::cell::RefCell;
use std::sync::{Mutex, OnceLock};

/// `radbyte.rad_resolve_block(name_ptr: i32, name_len: i32) -> i32`
/// resolves a block name to its default state ID, or `-1` when unknown.
#[link(wasm_import_module = "radbyte")]
unsafe extern "C" {
    fn rad_resolve_block(name_ptr: i32, name_len: i32) -> i32;
}

/// Cached bedrock state, resolved once on the first chunk call and reused by
/// every pooled call afterward. `0` (air) when the name cannot be resolved.
static BEDROCK_STATE: OnceLock<Mutex<i32>> = OnceLock::new();

thread_local! {
    /// Reused across pooled chunk calls. WASM guests are single-threaded, so
    /// a `RefCell` is sufficient; the pool keeps the allocation alive.
    static BLOCKS: RefCell<Vec<u16>> = const { RefCell::new(Vec::new()) };
}

/// Resolves and caches the bedrock state ID (once per pooled module).
fn bedrock_state() -> u16 {
    let cell = BEDROCK_STATE.get_or_init(|| {
        const NAME: &[u8] = b"minecraft:bedrock";
        // SAFETY: `NAME` lives in the guest's static data (linear memory),
        // which is valid for the duration of the host call.
        let resolved = unsafe { rad_resolve_block(NAME.as_ptr() as i32, NAME.len() as i32) };
        // `-1` (unknown) leaves 0 = air; still fill the whole buffer.
        Mutex::new(u16::try_from(resolved).unwrap_or(0) as i32)
    });
    let state = *cell.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    u16::try_from(state).unwrap_or(0)
}

/// Export `radon_worldgen_chunk`: fill one column, or return `0` to decline.
#[unsafe(no_mangle)]
pub extern "C" fn radon_worldgen_chunk(
    _cx: i32,
    _cz: i32,
    _seed: i64,
    dimension: i32,
    min_y: i32,
    height: i32,
) -> i32 {
    // Only the Overworld (dimension 0). Nether/End keep vanilla generation.
    if dimension != 0 {
        return 0;
    }
    let Ok(height) = u32::try_from(height) else {
        return 0;
    };
    if height == 0 {
        return 0;
    }

    let bedrock = bedrock_state();
    let len = 16usize * height as usize * 16usize;
    BLOCKS.with(|cell| {
        let mut blocks = cell.borrow_mut();
        // Pooled instances retain the allocation: resize and rewrite every
        // element so stale data from a previous chunk can never survive.
        blocks.resize(len, 0);
        for (i, state) in blocks.iter_mut().enumerate() {
            // Index = ((y - min_y) << 8) | ((z & 15) << 4) | (x & 15), so
            // `i >> 8` is the section index (`y - min_y`). Comparing the
            // section index avoids overflowing `min_y + 8`.
            *state = if (i >> 8) < 8 { bedrock } else { 0 };
        }
    });
    1
}

/// Export `radon_worldgen_blocks`: pointer to the flat `u16` block buffer.
#[unsafe(no_mangle)]
pub extern "C" fn radon_worldgen_blocks() -> i32 {
    BLOCKS.with(|cell| cell.borrow().as_ptr() as i32)
}

/// Export `radon_worldgen_blocks_len`: element count (`16 * height * 16`).
#[unsafe(no_mangle)]
pub extern "C" fn radon_worldgen_blocks_len() -> i32 {
    BLOCKS.with(|cell| cell.borrow().len() as i32)
}
