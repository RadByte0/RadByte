//! Minimal worldgen shim over RadON's `radon_worldgen_*` WASM ABI.
//!
//! A worldgen guest exports three functions and may import at most
//! `radbyte.rad_resolve_block`:
//!
//! - [`CHUNK_EXPORT`] `(cx: i32, cz: i32, seed: i64, dimension: i32,
//!   min_y: i32, height: i32) -> i32` — return `1` when the block buffer is
//!   filled, `0` to decline and keep the host's vanilla column.
//! - [`BLOCKS_EXPORT`] `() -> i32` — pointer to the flat `u16` block buffer.
//! - [`BLOCKS_LEN_EXPORT`] `() -> i32` — buffer element count, which must
//!   equal `16 * height * 16`.
//!
//! The buffer is section-major: element
//! `((y - min_y) << 8) | ((z & 15) << 4) | (x & 15)`.
//!
//! Implement [`ChunkGenerator`] and invoke [`crate::horizon_worldgen`] to
//! export the ABI. Build worldgen-only guests with `default-features = false`
//! and `features = ["worldgen"]`, because a module that also imports the hook
//! functions is not registered as a worldgen guest.

use std::cell::RefCell;

/// Guest export generating (or declining) one chunk column.
pub const CHUNK_EXPORT: &str = "radon_worldgen_chunk";
/// Guest export returning the pointer to the flat `u16` block buffer.
pub const BLOCKS_EXPORT: &str = "radon_worldgen_blocks";
/// Guest export returning the block buffer element count.
pub const BLOCKS_LEN_EXPORT: &str = "radon_worldgen_blocks_len";

thread_local! {
    /// Flat section-major block buffer shared by the generated exports.
    /// WASM guests are single-threaded; the pool keeps the allocation alive
    /// between chunk calls.
    static BLOCKS: RefCell<Vec<u16>> = const { RefCell::new(Vec::new()) };
}

/// One chunk column handed to a [`ChunkGenerator`].
///
/// Coordinates outside the column are ignored by `x`/`z` masking (like the
/// host) and rejected by `y` range checks.
#[derive(Debug)]
pub struct ChunkAccess<'a> {
    blocks: &'a mut [u16],
    min_y: i32,
    height: i32,
}

impl<'a> ChunkAccess<'a> {
    fn new(blocks: &'a mut [u16], min_y: i32, height: i32) -> Self {
        Self {
            blocks,
            min_y,
            height,
        }
    }

    /// Lowest world `y` covered by this column.
    pub fn min_y(&self) -> i32 {
        self.min_y
    }

    /// Number of vertical 16x16x16 sections in this column.
    pub fn height(&self) -> i32 {
        self.height
    }

    /// The whole flat buffer (`16 * height * 16` elements).
    pub fn blocks(&self) -> &[u16] {
        self.blocks
    }

    /// The whole flat buffer, mutably.
    pub fn blocks_mut(&mut self) -> &mut [u16] {
        self.blocks
    }

    /// Flat buffer index for world coordinates, or `None` when `y` lies
    /// outside `[min_y, min_y + height)`.
    pub fn index(&self, x: i32, y: i32, z: i32) -> Option<usize> {
        let section = y.checked_sub(self.min_y)?;
        if !(0..self.height).contains(&section) {
            return None;
        }
        let index = ((section as usize) << 8) | (((z & 15) as usize) << 4) | ((x & 15) as usize);
        (index < self.blocks.len()).then_some(index)
    }

    /// Reads the block state at world coordinates.
    pub fn get_block(&self, x: i32, y: i32, z: i32) -> Option<u16> {
        self.index(x, y, z).map(|index| self.blocks[index])
    }

    /// Writes the block state at world coordinates.
    ///
    /// Returns `false` (and writes nothing) when `y` is outside the column.
    pub fn set_block(&mut self, x: i32, y: i32, z: i32, state: u16) -> bool {
        match self.index(x, y, z) {
            Some(index) => {
                self.blocks[index] = state;
                true
            }
            None => false,
        }
    }

    /// Fills one 16x16x16 vertical section with `state`.
    ///
    /// Returns `false` when `section` is outside `[0, height)`.
    pub fn fill_section(&mut self, section: i32, state: u16) -> bool {
        if !(0..self.height).contains(&section) {
            return false;
        }
        let start = (section as usize) << 8;
        let Some(slice) = self.blocks.get_mut(start..start + 256) else {
            return false;
        };
        slice.fill(state);
        true
    }
}

/// Generates one chunk column for the worldgen guest ABI.
pub trait ChunkGenerator: Send + Sync {
    /// Fills or declines one chunk column.
    ///
    /// The buffer starts zeroed (air) on every call. Return `true` when the
    /// column is filled, or `false` to decline and keep the host's vanilla
    /// column.
    fn generate_chunk(
        &self,
        cx: i32,
        cz: i32,
        seed: i64,
        dimension: i32,
        chunk: &mut ChunkAccess<'_>,
    ) -> bool;
}

/// Runs `generator` for one chunk and returns the ABI status (`1` filled,
/// `0` declined).
///
/// Invalid or zero `height` declines instead of trapping, so a bad argument
/// can never fail chunk generation.
pub fn run_chunk<G: ChunkGenerator + ?Sized>(
    generator: &G,
    cx: i32,
    cz: i32,
    seed: i64,
    dimension: i32,
    min_y: i32,
    height: i32,
) -> i32 {
    let Ok(height) = u32::try_from(height) else {
        return 0;
    };
    if height == 0 {
        return 0;
    }
    let len = 16 * height as usize * 16;
    BLOCKS.with(|cell| {
        let mut blocks = cell.borrow_mut();
        blocks.clear();
        blocks.resize(len, 0);
        let mut chunk = ChunkAccess::new(&mut blocks, min_y, height as i32);
        if generator.generate_chunk(cx, cz, seed, dimension, &mut chunk) {
            1
        } else {
            0
        }
    })
}

/// Pointer to the current block buffer (the [`BLOCKS_EXPORT`] value).
pub fn blocks_ptr() -> i32 {
    BLOCKS.with(|cell| cell.borrow().as_ptr() as i32)
}

/// Element count of the current block buffer (the [`BLOCKS_LEN_EXPORT`]
/// value).
pub fn blocks_len() -> i32 {
    BLOCKS.with(|cell| i32::try_from(cell.borrow().len()).unwrap_or(i32::MAX))
}

/// Generates the three RadON worldgen WASM exports for a [`ChunkGenerator`].
///
/// Invoke once, at module scope:
///
/// ```rust,ignore
/// use radon_compat_horizon::worldgen::{ChunkAccess, ChunkGenerator};
/// use radon_compat_horizon::horizon_worldgen;
///
/// #[derive(Default)]
/// struct MyGenerator;
/// impl ChunkGenerator for MyGenerator {
///     fn generate_chunk(&self, _cx: i32, _cz: i32, _seed: i64, _dimension: i32,
///                       chunk: &mut ChunkAccess<'_>) -> bool {
///         chunk.fill_section(0, 1)
///     }
/// }
/// horizon_worldgen!(MyGenerator);
/// ```
///
/// `$ty` must implement `Default + ChunkGenerator`. Do not also hand-write the
/// same `radon_worldgen_*` exports, and do not invoke this macro twice in one
/// crate.
#[macro_export]
macro_rules! horizon_worldgen {
    ($ty:ty) => {
        static HORIZON_WORLDGEN_STATE: ::std::sync::OnceLock<$ty> = ::std::sync::OnceLock::new();

        fn __horizon_worldgen_state() -> &'static $ty {
            HORIZON_WORLDGEN_STATE.get_or_init(|| <$ty as ::std::default::Default>::default())
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn radon_worldgen_chunk(
            cx: i32,
            cz: i32,
            seed: i64,
            dimension: i32,
            min_y: i32,
            height: i32,
        ) -> i32 {
            $crate::worldgen::run_chunk(
                __horizon_worldgen_state(),
                cx,
                cz,
                seed,
                dimension,
                min_y,
                height,
            )
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn radon_worldgen_blocks() -> i32 {
            $crate::worldgen::blocks_ptr()
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn radon_worldgen_blocks_len() -> i32 {
            $crate::worldgen::blocks_len()
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Floor;

    impl ChunkGenerator for Floor {
        fn generate_chunk(
            &self,
            _cx: i32,
            _cz: i32,
            _seed: i64,
            _dimension: i32,
            chunk: &mut ChunkAccess<'_>,
        ) -> bool {
            chunk.fill_section(0, 1)
        }
    }

    struct Decline;

    impl ChunkGenerator for Decline {
        fn generate_chunk(
            &self,
            _cx: i32,
            _cz: i32,
            _seed: i64,
            _dimension: i32,
            _chunk: &mut ChunkAccess<'_>,
        ) -> bool {
            false
        }
    }

    #[test]
    fn chunk_access_is_section_major_and_range_checked() {
        let mut buf = vec![0u16; 16 * 2 * 16];
        let mut chunk = ChunkAccess::new(&mut buf, 64, 2);
        assert_eq!(chunk.min_y(), 64);
        assert_eq!(chunk.height(), 2);
        assert_eq!(chunk.index(3, 64, 5), Some((5 << 4) | 3));
        assert_eq!(chunk.index(3, 65, 5), Some((1 << 8) | (5 << 4) | 3));
        // x/z wrap like the host, y is range checked.
        assert_eq!(chunk.index(19, 64, 21), chunk.index(3, 64, 5));
        assert_eq!(chunk.index(0, 63, 0), None);
        assert_eq!(chunk.index(0, 66, 0), None);
        assert!(chunk.set_block(15, 65, 15, 7));
        assert_eq!(chunk.get_block(15, 65, 15), Some(7));
        assert!(!chunk.set_block(0, 100, 0, 7));
        assert!(!chunk.fill_section(2, 5));
    }

    #[test]
    fn run_chunk_reports_fill_decline_and_buffer_len() {
        assert_eq!(run_chunk(&Floor, 1, -2, 42, 0, -64, 3), 1);
        assert_eq!(blocks_len(), 16 * 3 * 16);
        BLOCKS.with(|cell| {
            let blocks = cell.borrow();
            assert!(blocks[..256].iter().all(|&state| state == 1));
            assert!(blocks[256..].iter().all(|&state| state == 0));
        });
        assert_eq!(run_chunk(&Decline, 0, 0, 0, 0, 0, 1), 0);
        // Invalid heights decline instead of trapping.
        assert_eq!(run_chunk(&Floor, 0, 0, 0, 0, 0, 0), 0);
        assert_eq!(run_chunk(&Floor, 0, 0, 0, 0, 0, -1), 0);
    }

    #[derive(Default)]
    struct Demo;

    impl ChunkGenerator for Demo {
        fn generate_chunk(
            &self,
            _cx: i32,
            _cz: i32,
            _seed: i64,
            _dimension: i32,
            chunk: &mut ChunkAccess<'_>,
        ) -> bool {
            chunk.fill_section(0, 1)
        }
    }

    crate::horizon_worldgen!(Demo);

    #[test]
    fn generated_exports_use_the_shim() {
        assert_eq!(radon_worldgen_chunk(0, 0, 1, 0, 0, 1), 1);
        assert_eq!(radon_worldgen_blocks_len(), 256);
    }
}
