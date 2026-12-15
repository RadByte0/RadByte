//! Dual-channel `SkyLight` / `BlockLight` (0..=15) BFS propagation, `randomTickSpeed`, and growth.
//!
//! Persistent per-chunk light storage ([`ChunkLightStorage`]) and an
//! incremental decrease/increase relight engine live here (Wave 13/A1,
//! spec §1). Storage is owned by `WorldState` (side-map keyed by chunk
//! coordinate) so this module stays self-contained for the Anvil agent to
//! consume when the storage moves into `ChunkColumn`: the public surface is
//! [`ChunkLightStorage`], [`compute_chunk_light`] (full compute for a fresh
//! or dirty column), and [`relight_chunk_around`] (bounded relight after a
//! single block edit, reporting border spills into neighbour chunks).
//!
//! Growth TODO (spec §1.2.5, cheap hook only): random-tick growth is not yet
//! wired to stored light. [`growth_light_level`] reads the stored combined
//! light for a cell so the random-tick dispatcher (gamerule
//! `randomTickSpeed`) can gate `step_crop_age` / `step_grass_block` on it
//! without recomputing light; wiring the per-section rolls is left to the
//! coordinator/simulation-profile wave.

use std::collections::{HashMap, VecDeque};

use rad_core::packet::play::LevelChunkWithLight;

use crate::world_core::anvil::{ChunkColumn, VanillaChunkLight};
use crate::world_core::anvil::{MAX_WORLD_Y, MIN_WORLD_Y};

pub const DEFAULT_RANDOM_TICK_SPEED: u32 = 3;

/// Number of light sections per chunk column (one padding section below and
/// above the 24 container sections, matching `VanillaChunkLight`).
pub const LIGHT_SECTION_COUNT: usize = 26;
/// Bytes per nibble-packed light section (16x16x16 cells, 2 per byte).
pub const LIGHT_SECTION_BYTES: usize = 2048;

/// Opacity lookup passed to the relight engine (`0` transparent, `15` opaque).
pub type LightOpacityFn<'a> = &'a dyn Fn(u16) -> u8;
/// Emission lookup passed to the relight engine (`0..=15`).
pub type LightEmissionFn<'a> = &'a dyn Fn(u16) -> u8;

#[inline]
fn nibble_get(arr: &[u8; LIGHT_SECTION_BYTES], x: usize, y: usize, z: usize) -> u8 {
    let idx = (y << 8) | (z << 4) | x;
    let b = arr[idx >> 1];
    if idx & 1 == 0 {
        b & 0x0F
    } else {
        (b >> 4) & 0x0F
    }
}

#[inline]
fn nibble_set(arr: &mut [u8; LIGHT_SECTION_BYTES], x: usize, y: usize, z: usize, val: u8) {
    let idx = (y << 8) | (z << 4) | x;
    let byte = idx >> 1;
    let v = val & 0x0F;
    if idx & 1 == 0 {
        arr[byte] = (arr[byte] & 0xF0) | v;
    } else {
        arr[byte] = (arr[byte] & 0x0F) | (v << 4);
    }
}

/// Persistent sky/block light nibbles for one chunk column.
///
/// Layout matches the Anvil/wire format: 26 sections of 2048 bytes, internal
/// index = container section + 1 (0 = below-world padding, 25 = above-world
/// padding; the above-world sky section is all 15). Nibble index inside a
/// section is `(y << 8) | (z << 4) | x`, identical to the region codec.
#[derive(Debug, Clone)]
pub struct ChunkLightStorage {
    sky: Box<[[u8; LIGHT_SECTION_BYTES]; LIGHT_SECTION_COUNT]>,
    block: Box<[[u8; LIGHT_SECTION_BYTES]; LIGHT_SECTION_COUNT]>,
    valid: bool,
    revision: u64,
    column_revision: u64,
    last_visited_cells: usize,
}

impl ChunkLightStorage {
    /// Creates an all-zero, invalid storage (above-world sky preset to 15).
    #[must_use]
    pub fn new() -> Self {
        let mut sky = Box::new([[0u8; LIGHT_SECTION_BYTES]; LIGHT_SECTION_COUNT]);
        sky[LIGHT_SECTION_COUNT - 1].fill(0xFF);
        Self {
            sky,
            block: Box::new([[0u8; LIGHT_SECTION_BYTES]; LIGHT_SECTION_COUNT]),
            valid: false,
            revision: 0,
            column_revision: 0,
            last_visited_cells: 0,
        }
    }

    /// Adopts preserved Vanilla light, or `None` if the section counts differ.
    #[must_use]
    pub fn from_vanilla(light: &VanillaChunkLight) -> Option<Self> {
        if light.sky_sections.len() != LIGHT_SECTION_COUNT
            || light.block_sections.len() != LIGHT_SECTION_COUNT
        {
            return None;
        }
        let mut storage = Self::new();
        for (dst, src) in storage.sky.iter_mut().zip(&light.sky_sections) {
            *dst = *src;
        }
        for (dst, src) in storage.block.iter_mut().zip(&light.block_sections) {
            *dst = *src;
        }
        storage.valid = true;
        Some(storage)
    }

    /// Converts back to the preserved-Vanilla representation (Anvil export).
    #[must_use]
    pub fn to_vanilla(&self) -> VanillaChunkLight {
        VanillaChunkLight {
            sky_sections: self.sky.to_vec(),
            block_sections: self.block.to_vec(),
        }
    }

    /// Whether the stored nibbles describe the column contents.
    #[must_use]
    pub const fn is_valid(&self) -> bool {
        self.valid
    }

    /// Marks the stored nibbles invalid (owner must recompute before use).
    pub fn invalidate(&mut self) {
        self.valid = false;
    }

    /// Monotonic light-only revision (bumped by compute/relight, independent
    /// of the column content revision).
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Column content revision this storage was computed against.
    #[must_use]
    pub const fn column_revision(&self) -> u64 {
        self.column_revision
    }

    /// Records the column revision this storage was computed against.
    pub fn set_column_revision(&mut self, revision: u64) {
        self.column_revision = revision;
    }

    /// Cells visited by the last compute/relight (deterministic work counter).
    #[must_use]
    pub const fn last_visited_cells(&self) -> usize {
        self.last_visited_cells
    }

    fn section_index(y: i32) -> Option<usize> {
        if !(MIN_WORLD_Y..MAX_WORLD_Y).contains(&y) {
            return None;
        }
        Some(((y - MIN_WORLD_Y) / 16) as usize + 1)
    }

    /// Sky light at world `(x, y, z)` with chunk-local `x, z` in `0..16`.
    #[must_use]
    pub fn get_sky(&self, x: usize, y: i32, z: usize) -> u8 {
        self.cell(LightChannel::Sky, x, y, z)
    }

    /// Block light at world `(x, y, z)` with chunk-local `x, z` in `0..16`.
    #[must_use]
    pub fn get_block_light(&self, x: usize, y: i32, z: usize) -> u8 {
        self.cell(LightChannel::Block, x, y, z)
    }

    /// Combined light (`max(sky, block)`) at chunk-local `(x, y, z)`.
    #[must_use]
    pub fn combined_light(&self, x: usize, y: i32, z: usize) -> u8 {
        self.get_sky(x, y, z).max(self.get_block_light(x, y, z))
    }

    /// Raw stored sky section by internal index (`0..26`).
    #[must_use]
    pub fn sky_section(&self, idx: usize) -> Option<&[u8; LIGHT_SECTION_BYTES]> {
        self.sky.get(idx)
    }

    /// Raw stored block-light section by internal index (`0..26`).
    #[must_use]
    pub fn block_section(&self, idx: usize) -> Option<&[u8; LIGHT_SECTION_BYTES]> {
        self.block.get(idx)
    }

    fn cell(&self, channel: LightChannel, x: usize, y: i32, z: usize) -> u8 {
        let Some(sec) = Self::section_index(y) else {
            return 0;
        };
        let ly = ((y - MIN_WORLD_Y) % 16) as usize;
        let arr = match channel {
            LightChannel::Sky => &self.sky[sec],
            LightChannel::Block => &self.block[sec],
        };
        nibble_get(arr, x, ly, z)
    }

    fn set_cell(&mut self, channel: LightChannel, x: usize, y: i32, z: usize, val: u8) {
        let Some(sec) = Self::section_index(y) else {
            return;
        };
        let ly = ((y - MIN_WORLD_Y) % 16) as usize;
        let arr = match channel {
            LightChannel::Sky => &mut self.sky[sec],
            LightChannel::Block => &mut self.block[sec],
        };
        nibble_set(arr, x, ly, z, val);
    }

    /// Light sections sliced for a container section window `[start, end)`,
    /// ready to populate `LevelChunkWithLight` / `UpdateLight` masks+arrays.
    /// Padding sections follow the window exactly as the chunk encoder does:
    /// output index 0 is the section below the window, last is above it.
    #[must_use]
    pub fn packet_sections(&self, sec_start: usize, sec_end: usize) -> StoredLightPacketSections {
        let start = sec_start.min(24);
        let end = sec_end.clamp(start, 24);
        fn channel(
            sections: &[[u8; LIGHT_SECTION_BYTES]; LIGHT_SECTION_COUNT],
            range: std::ops::Range<usize>,
        ) -> (u32, u32, Vec<Vec<u8>>) {
            let mut mask = 0u32;
            let mut empty = 0u32;
            let mut arrays = Vec::new();
            for (idx, arr) in sections[range].iter().enumerate() {
                if arr.iter().all(|&b| b == 0) {
                    empty |= 1u32 << idx;
                } else {
                    mask |= 1u32 << idx;
                    arrays.push(arr.to_vec());
                }
            }
            (mask, empty, arrays)
        }
        let range = start..end + 2;
        let (sky_mask, empty_sky, sky_lights) = channel(&self.sky, range.clone());
        let (block_mask, empty_block, block_lights) = channel(&self.block, range);
        StoredLightPacketSections {
            sky_light_mask: sky_mask.to_le_bytes().to_vec(),
            block_light_mask: block_mask.to_le_bytes().to_vec(),
            empty_sky_light_mask: empty_sky.to_le_bytes().to_vec(),
            empty_block_light_mask: empty_block.to_le_bytes().to_vec(),
            sky_lights,
            block_lights,
        }
    }

    /// Overwrites a packet's light masks/arrays with the stored sections for
    /// the container window `[sec_start, sec_end)`.
    pub fn apply_to_packet(&self, pkt: &mut LevelChunkWithLight, sec_start: usize, sec_end: usize) {
        let sections = self.packet_sections(sec_start, sec_end);
        pkt.sky_light_mask = sections.sky_light_mask;
        pkt.block_light_mask = sections.block_light_mask;
        pkt.empty_sky_light_mask = sections.empty_sky_light_mask;
        pkt.empty_block_light_mask = sections.empty_block_light_mask;
        pkt.sky_lights = sections.sky_lights;
        pkt.block_lights = sections.block_lights;
    }
}

impl Default for ChunkLightStorage {
    fn default() -> Self {
        Self::new()
    }
}

/// Combined stored light at a cell, for growth gating (see module TODO).
#[must_use]
pub fn growth_light_level(storage: &ChunkLightStorage, x: usize, y: i32, z: usize) -> u8 {
    storage.combined_light(x, y, z)
}

/// Sliced stored-light masks/arrays for chunk/light-update packets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredLightPacketSections {
    /// Sky-light bitmask bytes present in `sky_lights`.
    pub sky_light_mask: Vec<u8>,
    /// Block-light bitmask bytes present in `block_lights`.
    pub block_light_mask: Vec<u8>,
    /// Empty sky-light bitmask bytes.
    pub empty_sky_light_mask: Vec<u8>,
    /// Empty block-light bitmask bytes.
    pub empty_block_light_mask: Vec<u8>,
    /// Non-empty sky nibble arrays (2048 bytes each), in mask order.
    pub sky_lights: Vec<Vec<u8>>,
    /// Non-empty block nibble arrays (2048 bytes each), in mask order.
    pub block_lights: Vec<Vec<u8>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LightChannel {
    Sky,
    Block,
}

/// Chunk-local cell coordinate `(x, y, z)` (`x, z` in `0..16`, world `y`).
type LocalPos = (usize, i32, usize);

const LIGHT_DIRS: [(i32, i32, i32); 6] = [
    (1, 0, 0),
    (-1, 0, 0),
    (0, 1, 0),
    (0, -1, 0),
    (0, 0, 1),
    (0, 0, -1),
];

fn local_state(column: &ChunkColumn, pos: LocalPos) -> u16 {
    column.get_block(pos.0, pos.1, pos.2)
}

/// Light lost entering a cell: sky uses `max(opacity, 1)` except straight
/// down through opacity-0 (keeps 15); block light uses `1 + opacity`.
/// Returns `u8::MAX` for opaque cells (never entered by propagation).
fn light_drop(channel: LightChannel, dy: i32, opacity: u8) -> u8 {
    if opacity >= 15 {
        return u8::MAX;
    }
    match channel {
        LightChannel::Sky => {
            if dy == -1 && opacity == 0 {
                0
            } else {
                opacity.max(1)
            }
        }
        LightChannel::Block => 1 + opacity,
    }
}

fn seed_cell(
    storage: &mut ChunkLightStorage,
    channel: LightChannel,
    pos: LocalPos,
    level: u8,
    queue: &mut VecDeque<(LocalPos, u8)>,
    touched: &mut Vec<LocalPos>,
) {
    let cur = storage.cell(channel, pos.0, pos.1, pos.2);
    if level > cur {
        storage.set_cell(channel, pos.0, pos.1, pos.2, level);
        touched.push(pos);
        queue.push_back((pos, level));
    }
}

/// Monotonic increase BFS from queued seeds. Deterministic: fixed direction
/// order and seed order; final levels are the unique least fixpoint.
fn increase_bfs(
    storage: &mut ChunkLightStorage,
    column: &ChunkColumn,
    channel: LightChannel,
    opacity: LightOpacityFn,
    queue: &mut VecDeque<(LocalPos, u8)>,
    touched: &mut Vec<LocalPos>,
    visited: &mut usize,
) {
    while let Some((pos, _seed_level)) = queue.pop_front() {
        *visited += 1;
        let cur = storage.cell(channel, pos.0, pos.1, pos.2);
        if cur <= 1 {
            continue;
        }
        for (dx, dy, dz) in LIGHT_DIRS {
            let nx = pos.0 as i32 + dx;
            let nz = pos.2 as i32 + dz;
            let ny = pos.1 + dy;
            if !(0..16).contains(&nx) || !(0..16).contains(&nz) {
                continue;
            }
            if !(MIN_WORLD_Y..MAX_WORLD_Y).contains(&ny) {
                continue;
            }
            let npos = (nx as usize, ny, nz as usize);
            let nopacity = opacity(local_state(column, npos));
            let drop = light_drop(channel, dy, nopacity);
            if drop == u8::MAX {
                continue;
            }
            let candidate = cur.saturating_sub(drop);
            if candidate > storage.cell(channel, npos.0, npos.1, npos.2) {
                storage.set_cell(channel, npos.0, npos.1, npos.2, candidate);
                touched.push(npos);
                queue.push_back((npos, candidate));
            }
        }
    }
}

/// Seeds border cells from neighbour storages
/// (`borders` = `[west, east, north, south]`).
fn border_seeds(
    storage: &mut ChunkLightStorage,
    column: &ChunkColumn,
    channel: LightChannel,
    opacity: LightOpacityFn,
    borders: &[Option<&ChunkLightStorage>; 4],
    queue: &mut VecDeque<(LocalPos, u8)>,
    touched: &mut Vec<LocalPos>,
) {
    // (border index, neighbour border coord, our border coord, along_z)
    let specs: [(usize, usize, usize, bool); 4] = [
        (0, 15, 0, true),
        (1, 0, 15, true),
        (2, 15, 0, false),
        (3, 0, 15, false),
    ];
    for (idx, n_coord, our_coord, along_z) in specs {
        let Some(nb) = borders[idx] else {
            continue;
        };
        for y in MIN_WORLD_Y..MAX_WORLD_Y {
            for t in 0..16usize {
                let (nx, nz, ox, oz) = if along_z {
                    (n_coord, t, our_coord, t)
                } else {
                    (t, n_coord, t, our_coord)
                };
                let nlight = nb.cell(channel, nx, y, nz);
                if nlight <= 1 {
                    continue;
                }
                let pos = (ox, y, oz);
                let nopacity = opacity(local_state(column, pos));
                let drop = light_drop(channel, 0, nopacity);
                if drop == u8::MAX {
                    continue;
                }
                seed_cell(
                    storage,
                    channel,
                    pos,
                    nlight.saturating_sub(drop),
                    queue,
                    touched,
                );
            }
        }
    }
}

/// Vertical sky base for one `(x, z)` column: 15 from the top, minus opacity
/// per translucent cell, 0 at and below the first opaque cell.
fn sky_column_base(
    column: &ChunkColumn,
    x: usize,
    z: usize,
    opacity: LightOpacityFn,
) -> Vec<(LocalPos, u8)> {
    let mut out = Vec::with_capacity(384);
    let mut light: u8 = 15;
    for y in (MIN_WORLD_Y..MAX_WORLD_Y).rev() {
        let op = opacity(column.get_block(x, y, z));
        if op >= 15 {
            light = 0;
        } else if op > 0 {
            light = light.saturating_sub(op);
        }
        out.push(((x, y, z), light));
    }
    out
}

/// Full light compute for one column (fresh generation, import without
/// preserved light, or dirty-storage recovery). Seeds are neighbour border
/// planes from `borders` = `[west, east, north, south]` stored light; absent
/// neighbours contribute nothing (their border is treated as dark except the
/// sky-from-above vertical pass, matching the packet-time encoder).
#[must_use]
pub fn compute_chunk_light(
    column: &ChunkColumn,
    opacity: LightOpacityFn,
    emission: LightEmissionFn,
    borders: &[Option<&ChunkLightStorage>; 4],
) -> ChunkLightStorage {
    let mut storage = ChunkLightStorage::new();
    let mut touched: Vec<LocalPos> = Vec::new();
    let mut visited = 0usize;

    // Sky: vertical pass, then 3D increase from every lit cell + borders.
    let mut sky_queue: VecDeque<(LocalPos, u8)> = VecDeque::new();
    for z in 0..16usize {
        for x in 0..16usize {
            for (pos, level) in sky_column_base(column, x, z, opacity) {
                if level > 0 {
                    storage.set_cell(LightChannel::Sky, pos.0, pos.1, pos.2, level);
                }
            }
        }
    }
    for y in (MIN_WORLD_Y..MAX_WORLD_Y).rev() {
        for z in 0..16usize {
            for x in 0..16usize {
                let level = storage.cell(LightChannel::Sky, x, y, z);
                if level > 1 {
                    sky_queue.push_back(((x, y, z), level));
                }
            }
        }
    }
    border_seeds(
        &mut storage,
        column,
        LightChannel::Sky,
        opacity,
        borders,
        &mut sky_queue,
        &mut touched,
    );
    increase_bfs(
        &mut storage,
        column,
        LightChannel::Sky,
        opacity,
        &mut sky_queue,
        &mut touched,
        &mut visited,
    );

    // Block: emitter seeds + borders, then increase.
    let mut block_queue: VecDeque<(LocalPos, u8)> = VecDeque::new();
    for y in MIN_WORLD_Y..MAX_WORLD_Y {
        for z in 0..16usize {
            for x in 0..16usize {
                let emit = emission(column.get_block(x, y, z));
                if emit > 0 {
                    storage.set_cell(LightChannel::Block, x, y, z, emit);
                    block_queue.push_back(((x, y, z), emit));
                }
            }
        }
    }
    border_seeds(
        &mut storage,
        column,
        LightChannel::Block,
        opacity,
        borders,
        &mut block_queue,
        &mut touched,
    );
    increase_bfs(
        &mut storage,
        column,
        LightChannel::Block,
        opacity,
        &mut block_queue,
        &mut touched,
        &mut visited,
    );

    storage.valid = true;
    storage.revision = storage.revision.wrapping_add(1).max(1);
    storage.column_revision = column.revision;
    storage.last_visited_cells = visited;
    storage
}

/// Side of a chunk a border spill enters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorderDirection {
    /// Into the west neighbour (`chunk_x - 1`).
    West,
    /// Into the east neighbour (`chunk_x + 1`).
    East,
    /// Into the north neighbour (`chunk_z - 1`).
    North,
    /// Into the south neighbour (`chunk_z + 1`).
    South,
}

impl BorderDirection {
    /// `(dchunk_x, dchunk_z)` of the neighbour this spill enters.
    #[must_use]
    pub const fn neighbour_offset(self) -> (i32, i32) {
        match self {
            Self::West => (-1, 0),
            Self::East => (1, 0),
            Self::North => (0, -1),
            Self::South => (0, 1),
        }
    }

    fn discriminant(self) -> u8 {
        match self {
            Self::West => 0,
            Self::East => 1,
            Self::North => 2,
            Self::South => 3,
        }
    }
}

/// Light that changed on a chunk border and may enter the neighbour chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BorderSpill {
    /// Neighbour this spill enters.
    pub direction: BorderDirection,
    /// Chunk-local border cell `(x, y, z)`.
    pub local: LocalPos,
    /// Post-relight sky light at the border cell.
    pub sky_light: u8,
    /// Post-relight block light at the border cell.
    pub block_light: u8,
}

/// Outcome of [`relight_chunk_around`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelightReport {
    /// Deterministic work counter: decrease + increase cells processed.
    pub visited_cells: usize,
    /// Distinct cells whose stored level changed.
    pub changed_cells: usize,
    /// Border cells touched with light > 1, sorted deterministically.
    pub border_spills: Vec<BorderSpill>,
}

struct FloodScratch<'a> {
    seeds: &'a mut Vec<(LocalPos, u8)>,
    touched: &'a mut Vec<LocalPos>,
    visited: &'a mut usize,
}

fn decrease_channel(
    storage: &mut ChunkLightStorage,
    column: &ChunkColumn,
    channel: LightChannel,
    changed: LocalPos,
    opacity: LightOpacityFn,
    scratch: &mut FloodScratch,
) {
    let FloodScratch {
        seeds,
        touched,
        visited,
    } = scratch;
    let old = storage.cell(channel, changed.0, changed.1, changed.2);
    if old == 0 {
        return;
    }
    let mut queue: VecDeque<(LocalPos, u8)> = VecDeque::new();
    queue.push_back((changed, old));
    while let Some((pos, lvl)) = queue.pop_front() {
        **visited += 1;
        let cur = storage.cell(channel, pos.0, pos.1, pos.2);
        if cur == 0 {
            continue;
        }
        if pos != changed && cur > lvl {
            // Sustained by a stronger independent source: keep, and let the
            // increase phase re-spread from this boundary cell.
            seeds.push((pos, cur));
            continue;
        }
        if pos != changed && cur < lvl {
            continue;
        }
        storage.set_cell(channel, pos.0, pos.1, pos.2, 0);
        touched.push(pos);
        for (dx, dy, dz) in LIGHT_DIRS {
            let nx = pos.0 as i32 + dx;
            let nz = pos.2 as i32 + dz;
            let ny = pos.1 + dy;
            if !(0..16).contains(&nx) || !(0..16).contains(&nz) {
                continue;
            }
            if !(MIN_WORLD_Y..MAX_WORLD_Y).contains(&ny) {
                continue;
            }
            let npos = (nx as usize, ny, nz as usize);
            let nl = storage.cell(channel, npos.0, npos.1, npos.2);
            if nl == 0 {
                continue;
            }
            if nl > lvl {
                seeds.push((npos, nl));
            } else if nl < lvl {
                queue.push_back((npos, nl));
            } else if channel == LightChannel::Sky
                && dy == -1
                && opacity(local_state(column, npos)) == 0
            {
                // Straight-down sky through transparent cells does not decay,
                // so an equal level below may depend on the removed cell.
                queue.push_back((npos, nl));
            } else {
                // Equal level sideways/up: its source is not this cell (light
                // decays by >= 1 per step except sky-down), so it is retained
                // — but record it as an increase seed: cleared neighbours may
                // legitimately be re-lit from it (e.g. side entry under a
                // newly placed roof tile).
                seeds.push((npos, nl));
            }
        }
    }
}

/// Incremental relight of one chunk after a single block edit.
///
/// `column` is the post-edit column; `storage` still holds pre-edit light
/// (owner contract) unless invalid, in which case a full
/// [`compute_chunk_light`] is performed. Decrease removes light explained by
/// the changed cell, then increase re-spreads from retained boundary cells,
/// the changed cell's new base (emission, or the recomputed sky column), and
/// neighbour border planes. Only cells reached by the decrease/increase
/// floods are visited; [`RelightReport::visited_cells`] bounds the work.
/// Cross-chunk effects are reported as [`BorderSpill`]s (the owner recomputes
/// affected neighbour storages) rather than mutating neighbours here.
pub fn relight_chunk_around(
    storage: &mut ChunkLightStorage,
    column: &ChunkColumn,
    changed: LocalPos,
    opacity: LightOpacityFn,
    emission: LightEmissionFn,
    borders: &[Option<&ChunkLightStorage>; 4],
) -> RelightReport {
    if !storage.is_valid() {
        let mut fresh = compute_chunk_light(column, opacity, emission, borders);
        let visited = fresh.last_visited_cells;
        let mut spills = Vec::new();
        for x in 0..16usize {
            for y in MIN_WORLD_Y..MAX_WORLD_Y {
                for z in [0usize, 15] {
                    push_spill(&mut spills, &fresh, (x, y, z));
                }
            }
        }
        for z in 0..16usize {
            for y in MIN_WORLD_Y..MAX_WORLD_Y {
                for x in [0usize, 15] {
                    push_spill(&mut spills, &fresh, (x, y, z));
                }
            }
        }
        sort_spills(&mut spills);
        spills.dedup();
        fresh.last_visited_cells = visited;
        let report = RelightReport {
            visited_cells: visited,
            changed_cells: visited,
            border_spills: spills,
        };
        *storage = fresh;
        return report;
    }

    let mut visited = 0usize;
    let mut touched: Vec<LocalPos> = Vec::new();

    for channel in [LightChannel::Sky, LightChannel::Block] {
        let mut seeds: Vec<(LocalPos, u8)> = Vec::new();
        decrease_channel(
            storage,
            column,
            channel,
            changed,
            opacity,
            &mut FloodScratch {
                seeds: &mut seeds,
                touched: &mut touched,
                visited: &mut visited,
            },
        );
        let mut queue: VecDeque<(LocalPos, u8)> = VecDeque::new();
        for (pos, level) in seeds {
            if level > storage.cell(channel, pos.0, pos.1, pos.2) {
                storage.set_cell(channel, pos.0, pos.1, pos.2, level);
            }
            queue.push_back((pos, level));
        }
        match channel {
            LightChannel::Sky => {
                for (pos, level) in sky_column_base(column, changed.0, changed.2, opacity) {
                    seed_cell(storage, channel, pos, level, &mut queue, &mut touched);
                }
            }
            LightChannel::Block => {
                let emit = emission(local_state(column, changed));
                seed_cell(storage, channel, changed, emit, &mut queue, &mut touched);
            }
        }
        border_seeds(
            storage,
            column,
            channel,
            opacity,
            borders,
            &mut queue,
            &mut touched,
        );
        increase_bfs(
            storage,
            column,
            channel,
            opacity,
            &mut queue,
            &mut touched,
            &mut visited,
        );
    }

    touched.sort();
    touched.dedup();
    let mut spills = Vec::new();
    for &pos in &touched {
        push_spill(&mut spills, storage, pos);
    }
    sort_spills(&mut spills);

    storage.valid = true;
    storage.revision = storage.revision.wrapping_add(1);
    storage.column_revision = column.revision;
    storage.last_visited_cells = visited;
    RelightReport {
        visited_cells: visited,
        changed_cells: touched.len(),
        border_spills: spills,
    }
}

fn push_spill(spills: &mut Vec<BorderSpill>, storage: &ChunkLightStorage, pos: LocalPos) {
    let sky = storage.cell(LightChannel::Sky, pos.0, pos.1, pos.2);
    let block = storage.cell(LightChannel::Block, pos.0, pos.1, pos.2);
    if sky <= 1 && block <= 1 {
        return;
    }
    let mut push = |direction| {
        spills.push(BorderSpill {
            direction,
            local: pos,
            sky_light: sky,
            block_light: block,
        });
    };
    match (pos.0, pos.2) {
        (0, _) => push(BorderDirection::West),
        (15, _) => push(BorderDirection::East),
        (_, 0) => push(BorderDirection::North),
        (_, 15) => push(BorderDirection::South),
        _ => {}
    }
    if pos.0 == 0 && pos.2 == 0 {
        push(BorderDirection::North);
    } else if pos.0 == 0 && pos.2 == 15 {
        push(BorderDirection::South);
    } else if pos.0 == 15 && pos.2 == 0 {
        push(BorderDirection::North);
    } else if pos.0 == 15 && pos.2 == 15 {
        push(BorderDirection::South);
    }
}

fn sort_spills(spills: &mut [BorderSpill]) {
    spills.sort_by_key(|s| (s.direction.discriminant(), s.local.1, s.local.0, s.local.2));
}

/// Propagates `SkyLight` or `BlockLight` (0..=15) via BFS across arbitrary chunk/block bounds.
#[must_use]
pub fn propagate_light_bfs(
    sources: &[((i32, i32, i32), u8)],
    is_sky: bool,
    opacity: impl Fn(i32, i32, i32) -> u8,
) -> HashMap<(i32, i32, i32), u8> {
    let mut levels: HashMap<(i32, i32, i32), u8> = HashMap::new();
    let mut queue: VecDeque<(i32, i32, i32)> = VecDeque::new();

    for &(pos, lvl) in sources {
        let clamped = lvl.min(15);
        if clamped > 0 {
            levels.insert(pos, clamped);
            queue.push_back(pos);
        }
    }

    const DIRS: [(i32, i32, i32); 6] = [
        (1, 0, 0),
        (-1, 0, 0),
        (0, 1, 0),
        (0, -1, 0),
        (0, 0, 1),
        (0, 0, -1),
    ];

    while let Some(pos) = queue.pop_front() {
        let cur = levels.get(&pos).copied().unwrap_or(0);
        if cur <= 1 && !(is_sky && cur == 1) {
            continue;
        }
        for (dx, dy, dz) in DIRS {
            let next = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
            if !(-64..320).contains(&next.1) {
                continue;
            }
            let op = opacity(next.0, next.1, next.2);
            if op >= 15 {
                continue;
            }
            let drop = if is_sky && dy == -1 && op == 0 {
                0
            } else {
                op.max(1)
            };
            let candidate = cur.saturating_sub(drop);
            if candidate > levels.get(&next).copied().unwrap_or(0) {
                levels.insert(next, candidate);
                queue.push_back(next);
            }
        }
    }

    levels
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CropKind {
    Wheat,
    Carrots,
    Potatoes,
    Beetroots,
    NetherWart,
    Cocoa,
}

impl CropKind {
    #[must_use]
    pub const fn max_age(self) -> u8 {
        match self {
            Self::Wheat | Self::Carrots | Self::Potatoes => 7,
            Self::Beetroots | Self::NetherWart => 3,
            Self::Cocoa => 2,
        }
    }
}

/// Advances crop age by 1 when light requirements are satisfied.
#[must_use]
pub const fn step_crop_age(kind: CropKind, age: u8, light_level: u8) -> u8 {
    let max = kind.max_age();
    if age >= max {
        return max;
    }
    if matches!(kind, CropKind::NetherWart) || light_level >= 9 {
        age + 1
    } else {
        age
    }
}

/// Advances sugar cane / bamboo / cactus height up to `max_height`.
#[must_use]
pub const fn step_tall_plant_height(current_height: u8, max_height: u8) -> u8 {
    if current_height < max_height {
        current_height + 1
    } else {
        current_height
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrassTickOutcome {
    Unchanged,
    Spread,
    DecayToDirt,
}

/// Evaluates vanilla grass/mycelium spread vs decay on a random tick.
#[must_use]
pub const fn step_grass_block(light_above: u8, above_opaque: bool) -> GrassTickOutcome {
    if above_opaque && light_above < 4 {
        GrassTickOutcome::DecayToDirt
    } else if light_above >= 9 {
        GrassTickOutcome::Spread
    } else {
        GrassTickOutcome::Unchanged
    }
}

/// Returns `true` when non-persistent leaves are beyond 6 blocks from a log.
#[must_use]
pub const fn should_leaf_decay(distance_to_log: u8, persistent: bool) -> bool {
    !persistent && distance_to_log > 6
}

/// Maximum leaf `distance` property value; anything farther from a log is 7.
pub const MAX_LEAF_DISTANCE: u8 = 7;

/// Computes leaf `distance` values (1..=7) for the connected leaf component.
///
/// `logs` are distance-0 sources and `is_leaf` reports whether a position is
/// part of the component. Propagation walks the six face neighbours and only
/// enters leaves, so non-leaf blocks block the search. Leaves farther than
/// [`MAX_LEAF_DISTANCE`] steps are absent from the map and callers should treat
/// them as distance 7.
#[must_use]
pub fn leaf_distances_from_logs(
    logs: &[(i32, i32, i32)],
    mut is_leaf: impl FnMut(i32, i32, i32) -> bool,
) -> HashMap<(i32, i32, i32), u8> {
    const DIRS: [(i32, i32, i32); 6] = [
        (1, 0, 0),
        (-1, 0, 0),
        (0, 1, 0),
        (0, -1, 0),
        (0, 0, 1),
        (0, 0, -1),
    ];
    let mut distances: HashMap<(i32, i32, i32), u8> = HashMap::new();
    let mut queue: VecDeque<((i32, i32, i32), u8)> = VecDeque::new();
    for &(lx, ly, lz) in logs {
        for (dx, dy, dz) in DIRS {
            let pos = (lx + dx, ly + dy, lz + dz);
            if is_leaf(pos.0, pos.1, pos.2) && distances.get(&pos).is_none_or(|&d| d > 1) {
                distances.insert(pos, 1);
                queue.push_back((pos, 1));
            }
        }
    }
    while let Some((pos, distance)) = queue.pop_front() {
        if distance >= MAX_LEAF_DISTANCE {
            continue;
        }
        let candidate = distance + 1;
        for (dx, dy, dz) in DIRS {
            let next = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
            if is_leaf(next.0, next.1, next.2)
                && distances.get(&next).is_none_or(|&d| candidate < d)
            {
                distances.insert(next, candidate);
                queue.push_back((next, candidate));
            }
        }
    }
    distances
}

/// Returns `true` when ice or snow melts from nearby block light.
#[must_use]
pub const fn should_melt_ice_or_snow(block_light: u8) -> bool {
    block_light > 11
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopperStage {
    Unaffected,
    Exposed,
    Weathered,
    Oxidized,
}

impl CopperStage {
    #[must_use]
    pub const fn next_stage(self, waxed: bool) -> Self {
        if waxed {
            return self;
        }
        match self {
            Self::Unaffected => Self::Exposed,
            Self::Exposed => Self::Weathered,
            Self::Weathered | Self::Oxidized => Self::Oxidized,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dual_channel_block_and_sky_light_bfs_propagation() {
        let block_map = propagate_light_bfs(&[((0, 64, 0), 14)], false, |_, _, _| 0);
        assert_eq!(block_map.get(&(0, 64, 0)), Some(&14));
        assert_eq!(block_map.get(&(1, 64, 0)), Some(&13));

        let sky_map = propagate_light_bfs(&[((0, 70, 0), 15)], true, |_, _, _| 0);
        assert_eq!(sky_map.get(&(0, 60, 0)), Some(&15));
        assert_eq!(sky_map.get(&(1, 70, 0)), Some(&14));
    }

    #[test]
    fn crops_tall_plants_grass_leaves_ice_and_copper_random_ticks() {
        assert_eq!(step_crop_age(CropKind::Wheat, 0, 9), 1);
        assert_eq!(step_crop_age(CropKind::Wheat, 0, 4), 0);
        assert_eq!(step_crop_age(CropKind::NetherWart, 0, 0), 1);
        assert_eq!(step_tall_plant_height(1, 3), 2);
        assert_eq!(step_grass_block(2, true), GrassTickOutcome::DecayToDirt);
        assert_eq!(step_grass_block(9, false), GrassTickOutcome::Spread);
        assert!(should_leaf_decay(7, false));
        assert!(!should_leaf_decay(7, true));
        assert!(should_melt_ice_or_snow(12));
        assert_eq!(
            CopperStage::Unaffected.next_stage(false),
            CopperStage::Exposed
        );
        assert_eq!(
            CopperStage::Unaffected.next_stage(true),
            CopperStage::Unaffected
        );
    }

    #[test]
    fn leaf_distance_bfs_propagates_through_leaves_and_caps_at_seven() {
        // Log at the origin, a straight leaf chain along +X from 1..=9.
        let is_leaf = |x: i32, y: i32, z: i32| y == 0 && z == 0 && (1..=9).contains(&x);
        let distances = leaf_distances_from_logs(&[(0, 0, 0)], is_leaf);
        assert_eq!(distances.get(&(1, 0, 0)), Some(&1));
        assert_eq!(distances.get(&(6, 0, 0)), Some(&6));
        assert_eq!(distances.get(&(7, 0, 0)), Some(&7));
        // Beyond the cap is not expanded; callers treat missing as 7.
        assert_eq!(distances.get(&(8, 0, 0)), None);
        // Non-leaf positions never enter the map.
        assert_eq!(distances.get(&(0, 0, 0)), None);

        // Two logs shorten distances from both ends.
        let distances = leaf_distances_from_logs(&[(0, 0, 0), (8, 0, 0)], is_leaf);
        assert_eq!(distances.get(&(4, 0, 0)), Some(&4));
        assert_eq!(distances.get(&(7, 0, 0)), Some(&1));

        // A gap in the leaf chain blocks propagation past it.
        let gapped = |x: i32, y: i32, z: i32| y == 0 && z == 0 && ((1..=3).contains(&x) || x == 5);
        let distances = leaf_distances_from_logs(&[(0, 0, 0)], gapped);
        assert_eq!(distances.get(&(3, 0, 0)), Some(&3));
        assert_eq!(distances.get(&(5, 0, 0)), None);
    }

    // --- Stored-light engine tests (Wave 13/A1, spec §1.4 L2/L6) ---
    //
    // Synthetic states: 0 = air (opacity 0), 1 = opaque stone (opacity 15),
    // 2 = emitter (opacity 0, emission 15). No registries involved.

    use crate::world_core::anvil::ChunkSection;

    fn test_opacity(state: u16) -> u8 {
        match state {
            1 => 15,
            _ => 0,
        }
    }

    fn test_emission(state: u16) -> u8 {
        match state {
            2 => 15,
            _ => 0,
        }
    }

    fn air_column() -> ChunkColumn {
        ChunkColumn::from_sections(vec![ChunkSection::Uniform(0); 24])
    }

    fn no_borders() -> [Option<&'static ChunkLightStorage>; 4] {
        [None; 4]
    }

    #[test]
    fn stored_sky_propagates_through_opening_and_shadows_under_roof() {
        let mut col = air_column();
        // Roof at y=70 over everything except a 1x1 hole at (8, 70, 8).
        for x in 0..16usize {
            for z in 0..16usize {
                if (x, z) != (8, 8) {
                    assert!(col.set_block(x, 70, z, 1));
                }
            }
        }
        let storage = compute_chunk_light(&col, &test_opacity, &test_emission, &no_borders());
        assert!(storage.is_valid());
        // Straight down the hole: full sky survives to the bottom.
        assert_eq!(storage.get_sky(8, 10, 8), 15);
        assert_eq!(storage.get_sky(8, -60, 8), 15);
        // Under the roof, sideways falloff from the hole column: 8 steps -> 7.
        assert_eq!(storage.get_sky(8, 10, 0), 7);
        // Far corner is 16 sideways steps from the hole column: fully shadowed.
        assert_eq!(storage.get_sky(0, 10, 0), 0);
        // Above the roof is open sky.
        assert_eq!(storage.get_sky(0, 71, 0), 15);
    }

    #[test]
    fn stored_block_light_falloff_and_opaque_shadow() {
        let mut col = air_column();
        // Opaque wall at x=9 spanning all z, y=56..72: blocks direct light.
        for y in 56..72 {
            for z in 0..16usize {
                assert!(col.set_block(9, y, z, 1));
            }
        }
        assert!(col.set_block(7, 64, 8, 2)); // emitter, level 15
        let storage = compute_chunk_light(&col, &test_opacity, &test_emission, &no_borders());
        assert_eq!(storage.get_block_light(7, 64, 8), 15, "source");
        assert_eq!(storage.get_block_light(8, 64, 8), 14, "one step");
        assert_eq!(storage.get_block_light(0, 64, 8), 8, "seven steps west");
        // Behind the wall: every path crosses the plane or detours > 15 steps.
        assert_eq!(storage.get_block_light(10, 64, 8), 0);
        assert_eq!(storage.get_block_light(9, 64, 8), 0, "inside opaque cell");
    }

    #[test]
    fn relight_after_removing_light_source_clears_block_light() {
        let mut col = air_column();
        assert!(col.set_block(8, 64, 8, 2));
        let mut storage = compute_chunk_light(&col, &test_opacity, &test_emission, &no_borders());
        assert_eq!(storage.get_block_light(10, 64, 8), 13);

        assert!(col.set_block(8, 64, 8, 0));
        let report = relight_chunk_around(
            &mut storage,
            &col,
            (8, 64, 8),
            &test_opacity,
            &test_emission,
            &no_borders(),
        );
        assert_eq!(storage.get_block_light(8, 64, 8), 0);
        assert_eq!(storage.get_block_light(9, 64, 8), 0);
        assert_eq!(storage.get_block_light(10, 64, 8), 0);
        // Bounded work: the removal flood is the radius-14 ball (~11k cells),
        // strictly below a full-column recompute (16*384*16 = 98304).
        assert!(report.visited_cells > 0, "decrease must visit cells");
        assert!(
            report.visited_cells < 98_304,
            "visited {}",
            report.visited_cells
        );
        // Sky channel unaffected by the emitter removal (open column).
        assert_eq!(storage.get_sky(8, 64, 8), 15);
    }

    #[test]
    fn relight_after_placing_source_and_roof_tile() {
        let mut col = air_column();
        let mut storage = compute_chunk_light(&col, &test_opacity, &test_emission, &no_borders());
        assert_eq!(storage.get_block_light(9, 64, 8), 0);

        // Place emitter via incremental relight only.
        assert!(col.set_block(8, 64, 8, 2));
        let _report = relight_chunk_around(
            &mut storage,
            &col,
            (8, 64, 8),
            &test_opacity,
            &test_emission,
            &no_borders(),
        );
        assert_eq!(storage.get_block_light(8, 64, 8), 15);
        assert_eq!(storage.get_block_light(9, 64, 8), 14);
        assert_eq!(storage.get_block_light(15, 64, 8), 8);

        // Place a single opaque roof tile: column below drops 15 -> 14 (side
        // entry from the neighbouring sky-lit column).
        assert!(col.set_block(8, 70, 8, 1));
        let _report = relight_chunk_around(
            &mut storage,
            &col,
            (8, 70, 8),
            &test_opacity,
            &test_emission,
            &no_borders(),
        );
        assert_eq!(storage.get_sky(8, 70, 8), 0, "inside opaque tile");
        assert_eq!(storage.get_sky(8, 69, 8), 14);
        assert_eq!(storage.get_sky(8, 10, 8), 14);

        // Remove the tile: sky column restores to 15 via the increase phase.
        assert!(col.set_block(8, 70, 8, 0));
        let _report = relight_chunk_around(
            &mut storage,
            &col,
            (8, 70, 8),
            &test_opacity,
            &test_emission,
            &no_borders(),
        );
        assert_eq!(storage.get_sky(8, 70, 8), 15);
        assert_eq!(storage.get_sky(8, 10, 8), 15);
    }

    #[test]
    fn growth_gate_reads_stored_combined_light() {
        // Sealed opaque box with an emitter inside: sky 0, block light rules.
        let mut col = ChunkColumn::from_sections(vec![ChunkSection::Uniform(1); 24]);
        for x in 6..11usize {
            for y in 62..67 {
                for z in 6..11usize {
                    let shell = x == 6 || x == 10 || y == 62 || y == 66 || z == 6 || z == 10;
                    if !shell {
                        assert!(col.set_block(x, y, z, 0));
                    }
                }
            }
        }
        assert!(col.set_block(8, 64, 8, 2));
        let storage = compute_chunk_light(&col, &test_opacity, &test_emission, &no_borders());
        assert_eq!(growth_light_level(&storage, 8, 64, 8), 15);
        assert_eq!(
            step_crop_age(CropKind::Wheat, 0, growth_light_level(&storage, 8, 64, 8)),
            1
        );
        let dark = growth_light_level(&storage, 6, 62, 6);
        assert_eq!(dark, 0, "shell corner is sealed from sky and emitter");
        assert_eq!(step_crop_age(CropKind::Wheat, 0, dark), 0);
    }

    #[test]
    fn stored_packet_sections_slice_window_with_padding() {
        let mut col = air_column();
        assert!(col.set_block(8, 64, 8, 2));
        let storage = compute_chunk_light(&col, &test_opacity, &test_emission, &no_borders());
        // Full window: 26 sections (24 + 2 padding) split across masks.
        let full = storage.packet_sections(0, 24);
        let total_sky = (full.sky_light_mask.len(), full.sky_lights.len());
        assert_eq!(total_sky.0, 4, "26-bit masks encode as 4 LE bytes");
        assert!(
            !full.block_lights.is_empty(),
            "emitter ball must be present"
        );
        assert!(full.block_lights.iter().all(|arr| arr.len() == 2048));
        let sky_bits: u32 = u32::from_le_bytes(full.sky_light_mask[..4].try_into().unwrap());
        let empty_bits: u32 =
            u32::from_le_bytes(full.empty_sky_light_mask[..4].try_into().unwrap());
        assert_eq!(sky_bits | empty_bits, (1u32 << 26) - 1);
        // Nether/End-style window 4..20: 18 outputs (16 + 2 padding).
        let win = storage.packet_sections(4, 20);
        let win_sky_bits: u32 = u32::from_le_bytes(win.sky_light_mask[..4].try_into().unwrap());
        let win_empty: u32 = u32::from_le_bytes(win.empty_sky_light_mask[..4].try_into().unwrap());
        assert_eq!(win_sky_bits | win_empty, (1u32 << 18) - 1);
        assert!(win.sky_lights.iter().all(|arr| arr.len() == 2048));
    }
}
