//! Chunk storage, compact RAD1 & vanilla Anvil .mca region serialization, and protocol 777 chunk encoding.

mod region;

pub use region::{
    AnvilRegion, LightTables, StorageFormat, VanillaImportChunk, detect_storage_format,
};
use region::{get_nibble, set_nibble, vanilla_block_entry_to_state_tracked};

use std::fs::{File, OpenOptions};
use std::hash::Hasher;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use bytes::{BufMut, Bytes, BytesMut};
use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use rad_core::packet::play::{HeightmapEntry, LevelChunkWithLight};
use rad_core::types::{Encode, VarInt};

use crate::world_core::worldgen::DimensionId;
use crate::world_core::worldgen::OVERWORLD_SECTIONS;
use crate::world_core::worldgen::vanilla::structures::{
    self as structure_data, PersistedStructureStart, TemplateEntitySpawn,
};

/// Minimum world Y coordinate in standard Overworld.
pub const MIN_WORLD_Y: i32 = -64;
/// Maximum exclusive world Y coordinate in standard Overworld.
pub const MAX_WORLD_Y: i32 = 320;
/// Maximum world Y coordinate (inclusive upper bound, same as MAX_WORLD_Y - 1).
pub const MAX_WORLD_Y_MINUS_1: i32 = MAX_WORLD_Y - 1;
const SECTOR_BYTES: usize = 4096;
const HEADER_BYTES: usize = 8192;
const MAX_CHUNK_STORAGE_RAW_BYTES: usize = 1024 * 1024;
const DIRECT_PALETTE_BPE: u8 = 15;

/// Encodes a `4x4x4` biome PalettedContainer (protocol 777).
///
/// Uses a single-valued container for uniform sections, an indirect palette
/// (1-3 bits) for up to 8 distinct biomes, and direct entries otherwise.
fn encode_biome_container(biomes: &SectionBiomes, out: &mut BytesMut, biome_registry_size: usize) {
    let mut palette: Vec<u16> = Vec::with_capacity(8);
    for &id in &biomes.0 {
        if !palette.contains(&id) {
            palette.push(id);
        }
    }
    if palette.len() == 1 {
        out.put_u8(0);
        let _ = VarInt(i32::from(palette[0])).encode(out);
        return;
    }
    let (bits, write_palette) = if palette.len() <= 8 {
        let bits = (usize::BITS - (palette.len() - 1).leading_zeros()) as u8;
        (bits.clamp(1, 3), true)
    } else {
        // Direct palette: bits per entry is determined by the biome registry size,
        // not by the max value in this section. Vanilla clients always use
        // `ceil(log2(biome_registry_size))` bits for biomes in direct mode.
        let bits = biome_registry_size
            .saturating_sub(1)
            .checked_ilog2()
            .map_or(1, |b| b + 1) as u8;
        (bits.max(4), false)
    };
    out.put_u8(bits);
    if write_palette {
        let _ = VarInt(palette.len() as i32).encode(out);
        for &id in &palette {
            let _ = VarInt(i32::from(id)).encode(out);
        }
    }
    let entries_per_long = 64 / usize::from(bits);
    let long_count = BIOME_CELLS.div_ceil(entries_per_long);
    for l in 0..long_count {
        let mut word: u64 = 0;
        for j in 0..entries_per_long {
            let cell = l * entries_per_long + j;
            if cell < BIOME_CELLS {
                let value = if write_palette {
                    palette
                        .iter()
                        .position(|&id| id == biomes.0[cell])
                        .unwrap_or(0) as u64
                } else {
                    u64::from(biomes.0[cell])
                };
                word |= value << (j * usize::from(bits));
            }
        }
        out.put_u64(word);
    }
}

/// Error returned when reading or decoding an `.mca` chunk payload fails validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnvilDecodeError {
    /// Non-empty chunk slot had corrupt zlib, exceeded limits, or was not `RAD1` format.
    ForeignOrCorrupt,
}

/// Number of `4x4x4` biome cells in a chunk section.
pub const BIOME_CELLS: usize = 64;

/// Biome registry IDs for one chunk section, indexed by `(y << 4) | (z << 2) | x`
/// over `4x4x4` cells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionBiomes(pub [u16; BIOME_CELLS]);

impl SectionBiomes {
    /// All cells share the same biome ID.
    #[must_use]
    pub const fn uniform(id: u16) -> Self {
        Self([id; BIOME_CELLS])
    }

    /// Gets the biome ID at local cell `(0..4, 0..4, 0..4)`.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn get(&self, x: usize, y: usize, z: usize) -> u16 {
        self.0[(y << 4) | (z << 2) | x]
    }

    /// Sets the biome ID at local cell `(0..4, 0..4, 0..4)`.
    pub fn set(&mut self, x: usize, y: usize, z: usize, id: u16) {
        self.0[(y << 4) | (z << 2) | x] = id;
    }
}

impl Default for SectionBiomes {
    fn default() -> Self {
        Self::uniform(0)
    }
}

/// Memory-efficient 16x16x16 chunk section.
#[derive(Debug, Clone)]
pub enum ChunkSection {
    /// All 4,096 blocks share the same block state ID.
    Uniform(u16),
    /// Per-block state IDs indexed by `(y << 8) | (z << 4) | x`.
    Blocks(Box<[u16; 4096]>),
}

impl ChunkSection {
    /// Gets the block state ID at local coordinates `(0..16, 0..16, 0..16)`.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn get(&self, x: usize, y: usize, z: usize) -> u16 {
        let idx = (y << 8) | (z << 4) | x;
        match self {
            Self::Uniform(id) => *id,
            Self::Blocks(arr) => arr[idx],
        }
    }

    /// Sets the block state ID at local coordinates `(0..16, 0..16, 0..16)`.
    pub fn set(&mut self, x: usize, y: usize, z: usize, state_id: u16) {
        let idx = (y << 8) | (z << 4) | x;
        match self {
            Self::Uniform(cur) if *cur == state_id => {}
            Self::Uniform(cur) => {
                let mut arr = Box::new([*cur; 4096]);
                arr[idx] = state_id;
                *self = Self::Blocks(arr);
            }
            Self::Blocks(arr) => {
                arr[idx] = state_id;
            }
        }
    }

    fn encode_paletted(&self, out: &mut BytesMut) {
        match self {
            Self::Uniform(id) => {
                out.put_i16(if *id == 0 { 0 } else { 4096 });
                out.put_i16(0); // fluid_count (777+)
                out.put_u8(0); // single-valued palette (no long array follows in 777)
                let _ = VarInt(i32::from(*id)).encode(out);
            }
            Self::Blocks(arr) => {
                // Single pass: palette build and non-air count together
                // (previously two full 4,096-cell scans plus a SipHash map).
                let mut palette: Vec<u16> = Vec::new();
                let mut map: rustc_hash::FxHashMap<u16, usize> = rustc_hash::FxHashMap::default();
                let mut non_air: i16 = 0;
                for &id in arr.iter() {
                    if id != 0 {
                        non_air += 1;
                    }
                    map.entry(id).or_insert_with(|| {
                        let idx = palette.len();
                        palette.push(id);
                        idx
                    });
                }
                out.put_i16(non_air);
                out.put_i16(0); // fluid_count (777+)
                if palette.len() == 1 {
                    out.put_u8(0);
                    let _ = VarInt(i32::from(palette[0])).encode(out);
                } else if palette.len() > 256 {
                    // Direct (global) palette for >256 distinct block states in a section.
                    let bpe = DIRECT_PALETTE_BPE;
                    out.put_u8(bpe);
                    let entries_per_long = 64 / usize::from(bpe);
                    let long_count = 4096usize.div_ceil(entries_per_long);
                    for l in 0..long_count {
                        let mut word: u64 = 0;
                        for j in 0..entries_per_long {
                            let block_idx = l * entries_per_long + j;
                            if block_idx < 4096 {
                                word |= u64::from(arr[block_idx]) << (j * usize::from(bpe));
                            }
                        }
                        out.put_u64(word);
                    }
                } else {
                    let bpe = ((palette.len() - 1).ilog2() as u8 + 1).clamp(4, 8);
                    out.put_u8(bpe);
                    let _ = VarInt(palette.len() as i32).encode(out);
                    for id in palette {
                        let _ = VarInt(i32::from(id)).encode(out);
                    }
                    let entries_per_long = 64 / usize::from(bpe);
                    let long_count = 4096usize.div_ceil(entries_per_long);
                    for l in 0..long_count {
                        let mut word: u64 = 0;
                        for j in 0..entries_per_long {
                            let block_idx = l * entries_per_long + j;
                            if block_idx < 4096 {
                                let p_idx = map[&arr[block_idx]] as u64;
                                word |= p_idx << (j * usize::from(bpe));
                            }
                        }
                        out.put_u64(word);
                    }
                }
            }
        }

        // Biome paletted container is encoded per section by the column.
    }
}

/// Preserved Vanilla Anvil `SkyLight` and `BlockLight` nibbles for all 26 light sections (`-1..=24`).
#[derive(Debug, Clone)]
pub struct VanillaChunkLight {
    /// 26 sky light nibble arrays (`2048` bytes each).
    pub sky_sections: Vec<[u8; 2048]>,
    /// 26 block light nibble arrays (`2048` bytes each).
    pub block_sections: Vec<[u8; 2048]>,
}

/// Full 16x384x16 chunk column.
///
/// The world store keeps columns as `Arc<ChunkColumn>` (plan 8.5) so chunk
/// streamers and dirty-save snapshots can share a column without a deep
/// clone. The `&mut self` setters on this type must therefore only be
/// called on a freshly built column or on the `Arc::make_mut` copy inside
/// the world store — mutating a shared allocation in place would break
/// snapshot isolation for every other `Arc` holder.
#[derive(Debug, Clone)]
pub struct ChunkColumn {
    /// 24 sections from `Y = -64` to `Y = 320`.
    pub sections: Vec<ChunkSection>,
    /// Vanilla Anvil `block_entities` NBT compounds for this chunk.
    pub block_entities: Vec<std::collections::BTreeMap<String, rad_core::nbt::NbtTag>>,
    /// Vanilla Anvil `block_ticks` NBT compounds for this chunk.
    pub block_ticks: Vec<std::collections::BTreeMap<String, rad_core::nbt::NbtTag>>,
    /// Preserved Vanilla light nibbles when loaded from `.mca` and unmodified.
    pub vanilla_light: Option<Box<VanillaChunkLight>>,
    /// Biome IDs per section (`4x4x4` cells each), parallel to `sections`.
    pub biomes: Vec<SectionBiomes>,
    /// Persisted structure starts anchored in this chunk, decoded from /
    /// exported to the vanilla `structures.starts` compound.
    ///
    /// Only the vanilla Anvil NBT path carries these; the compact `RAD1`
    /// sidecar format remains block-only.
    pub structure_starts: Vec<PersistedStructureStart>,
    /// Persisted structure references for this chunk (`structures.References`,
    /// structure id -> start chunk positions). Same storage-path caveat as
    /// [`Self::structure_starts`].
    pub structure_references: std::collections::BTreeMap<String, Vec<(i32, i32)>>,
    /// Entities produced during generation (template spawns), exported to the
    /// chunk root's `Entities` list. Modern vanilla stores entities in a
    /// separate `entities/*.mca` region; this carrier keeps them with the
    /// column so the generation result and the save path can hand them off,
    /// and the root list is the shape both eras understand.
    pub entities: Vec<TemplateEntitySpawn>,
    /// Whether this chunk has unsaved modifications.
    pub dirty: bool,
    /// Monotonic mutation revision for race-free async saves.
    pub revision: u64,
}

/// Maximum number of framed chunk packets retained by a [`ChunkPacketCache`].
pub const CHUNK_PACKET_CACHE_CAPACITY: usize = 512;
/// Maximum total framed bytes retained by a [`ChunkPacketCache`].
pub const CHUNK_PACKET_CACHE_MAX_BYTES: usize = 32 * 1024 * 1024;

/// Key for a framed `LevelChunkWithLight` packet held by [`ChunkPacketCache`].
///
/// Built by [`ChunkColumn::packet_cache_key`] from every input the packet
/// encoder reads (see that method for the soundness argument): dimension,
/// chunk coordinates, the section window, an identity for the
/// `LightTables` allocation, a fingerprint of the centre column's
/// packet-relevant state, and one fingerprint per orthogonal neighbour
/// capturing exactly the neighbour input the encoder consumes (its
/// preserved light borders). The dimension is part of the key even though
/// Nether and End share the same `4..20` section window: identical
/// windows and coordinates in different dimensions must never alias, so
/// e.g. a packet encoded for a Nether column can never be served for the
/// End column at the same `(chunk_x, chunk_z)` if their contents or
/// neighbour light later diverge.
#[derive(Debug, Clone, PartialEq, Eq, std::hash::Hash)]
pub struct ChunkPacketCacheKey {
    dimension: DimensionId,
    tables_id: usize,
    chunk_x: i32,
    chunk_z: i32,
    sec_start: u16,
    sec_end: u16,
    center_fingerprint: u64,
    neighbor_fingerprints: [u64; 4],
}

fn vanilla_light_fingerprint(light: &VanillaChunkLight) -> u64 {
    let mut hasher = rustc_hash::FxHasher::default();
    hasher.write_usize(light.sky_sections.len());
    for section in &light.sky_sections {
        hasher.write(section);
    }
    hasher.write_usize(light.block_sections.len());
    for section in &light.block_sections {
        hasher.write(section);
    }
    hasher.finish()
}

/// Fingerprint of the one neighbour input the encoder reads: the border
/// plane of its preserved light facing this chunk (`plane`: 0 west
/// `x = 15`, 1 east `x = 0`, 2 north `z = 15`, 3 south `z = 0`). Border
/// seeding runs only when the neighbour carries exactly 26 light
/// sections, so other lengths fingerprint as presence-only.
fn neighbor_light_fingerprint(neighbor: Option<&ChunkColumn>, plane: usize) -> u64 {
    fn hash_border_plane(hasher: &mut rustc_hash::FxHasher, sections: &[[u8; 2048]], plane: usize) {
        for section in sections {
            // Pack the 256 border nibbles of this section into 128 bytes.
            let mut packed = [0u8; 128];
            for ly in 0..16usize {
                for t in 0..16usize {
                    let (x, z) = match plane {
                        0 => (15, t),
                        1 => (0, t),
                        2 => (t, 15),
                        _ => (t, 0),
                    };
                    let idx = ly * 16 + t;
                    packed[idx / 2] |= get_nibble(section, x, ly, z) << ((idx % 2) * 4);
                }
            }
            hasher.write(&packed);
        }
    }

    let mut hasher = rustc_hash::FxHasher::default();
    match neighbor {
        None => hasher.write_u8(0),
        Some(column) => {
            hasher.write_u8(1);
            match &column.vanilla_light {
                None => hasher.write_u8(0),
                Some(light) => {
                    hasher.write_u8(1);
                    hasher.write_usize(light.sky_sections.len());
                    if light.sky_sections.len() == OVERWORLD_SECTIONS + 2 {
                        hash_border_plane(&mut hasher, &light.sky_sections, plane);
                    }
                    hasher.write_usize(light.block_sections.len());
                    if light.block_sections.len() == OVERWORLD_SECTIONS + 2 {
                        hash_border_plane(&mut hasher, &light.block_sections, plane);
                    }
                }
            }
        }
    }
    hasher.finish()
}

struct ChunkPacketCacheInner {
    entries: rustc_hash::FxHashMap<ChunkPacketCacheKey, Bytes>,
    total_bytes: usize,
}

impl ChunkPacketCacheInner {
    fn evict_half(&mut self) {
        let drop_count = (self.entries.len() / 2).max(1);
        let keys: Vec<ChunkPacketCacheKey> =
            self.entries.keys().take(drop_count).cloned().collect();
        for key in keys {
            if let Some(packet) = self.entries.remove(&key) {
                self.total_bytes = self.total_bytes.saturating_sub(packet.len());
            }
        }
    }
}

/// Bounded cache of framed chunk packets, shared across players.
///
/// Chunk lighting (plus section encoding and the heightmap scan) used to be
/// recomputed on every packet encode for every player. Entries map a
/// [`ChunkPacketCacheKey`] to the exact framed bytes of the
/// `LevelChunkWithLight` packet, so a hit replays byte-identical output
/// without touching the encoder. The cache is bounded to
/// [`CHUNK_PACKET_CACHE_CAPACITY`] entries and
/// [`CHUNK_PACKET_CACHE_MAX_BYTES`] total bytes; when either bound is
/// exceeded half the entries (arbitrary hash order) are evicted.
///
/// Soundness contract for callers: the key must be built from the exact
/// columns being encoded via [`ChunkColumn::packet_cache_key`] together
/// with a `tables_id` that identifies the live `LightTables` allocation
/// (e.g. `Arc::as_ptr`) for as long as entries made with it are used, and
/// the whole cache must be cleared when columns are replaced wholesale
/// (checkpoint restore, generator change) rather than mutated through the
/// revision-bumping setters. A single coordinate's entries must also be
/// dropped via [`Self::remove_chunk`] when its column is evicted from the
/// chunk store or a fresh column is inserted for it: reload resets
/// `revision`, so without that invalidation a pre-edit key can collide
/// with the reloaded column's key (see [`Self::remove_chunk`]).
pub struct ChunkPacketCache {
    inner: std::sync::RwLock<ChunkPacketCacheInner>,
}

impl Default for ChunkPacketCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ChunkPacketCache {
    /// Creates an empty cache.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: std::sync::RwLock::new(ChunkPacketCacheInner {
                entries: rustc_hash::FxHashMap::default(),
                total_bytes: 0,
            }),
        }
    }

    fn lock_inner(&self) -> std::sync::RwLockWriteGuard<'_, ChunkPacketCacheInner> {
        self.inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Returns the cached framed packet for `key`, if present.
    #[must_use]
    pub fn get(&self, key: &ChunkPacketCacheKey) -> Option<Bytes> {
        let inner = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.entries.get(key).cloned()
    }

    /// Stores `packet` under `key`, evicting half the entries afterwards
    /// if the entry or byte bound is exceeded. Packets larger than the
    /// byte bound are not stored.
    pub fn insert(&self, key: ChunkPacketCacheKey, packet: Bytes) {
        let packet_len = packet.len();
        if packet_len > CHUNK_PACKET_CACHE_MAX_BYTES {
            return;
        }
        let mut inner = self.lock_inner();
        match inner.entries.entry(key) {
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                let old = entry.insert(packet);
                inner.total_bytes = inner.total_bytes - old.len() + packet_len;
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(packet);
                inner.total_bytes += packet_len;
            }
        }
        while (inner.entries.len() > CHUNK_PACKET_CACHE_CAPACITY
            || inner.total_bytes > CHUNK_PACKET_CACHE_MAX_BYTES)
            && !inner.entries.is_empty()
        {
            inner.evict_half();
        }
    }

    /// Drops every cached packet for one chunk coordinate `(dim, cx, cz)`,
    /// across all section windows, tables identities, and fingerprints,
    /// returning how many entries were removed.
    ///
    /// This is the eviction/reload invalidation hook (plan item A2):
    /// [`ChunkColumn::packet_cache_key`] identifies centre content only by
    /// the in-memory `revision`, which resets to the loaded value (0 for a
    /// freshly decoded column) on reload, so a key built before an
    /// edit → save → evict → reload cycle can collide exactly with the key
    /// built from the reloaded, edited column and silently replay the
    /// pre-edit packet. `WorldState` therefore calls this for a coordinate
    /// whenever its column leaves the chunk store (eviction) and whenever
    /// a fresh column is inserted for it (load/generation), so a packet
    /// from a previous lifetime of the coordinate can never be served for
    /// the new column — including a stale entry a still-running streamer
    /// re-inserted from its pre-eviction snapshot after the eviction but
    /// before the reload insert.
    pub fn remove_chunk(&self, dim: DimensionId, chunk_x: i32, chunk_z: i32) -> usize {
        let mut inner = self.lock_inner();
        let before = inner.entries.len();
        let mut removed_bytes = 0usize;
        inner.entries.retain(|key, packet| {
            let keep = !(key.dimension == dim && key.chunk_x == chunk_x && key.chunk_z == chunk_z);
            if !keep {
                removed_bytes += packet.len();
            }
            keep
        });
        let removed = before - inner.entries.len();
        inner.total_bytes = inner.total_bytes.saturating_sub(removed_bytes);
        removed
    }

    /// Drops every cached packet.
    pub fn clear(&self) {
        let mut inner = self.lock_inner();
        inner.entries.clear();
        inner.total_bytes = 0;
    }

    /// Number of packets currently cached.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .len()
    }

    /// Whether no packets are cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl ChunkColumn {
    /// Encodes this column's sections as raw uncompressed arrays for in-memory hot-reload checkpoints.
    pub fn encode_raw_checkpoint(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&(self.sections.len() as u16).to_le_bytes());
        for section in &self.sections {
            match section {
                ChunkSection::Uniform(id) => {
                    out.push(0);
                    out.extend_from_slice(&id.to_le_bytes());
                }
                ChunkSection::Blocks(arr) => {
                    out.push(1);
                    for &id in arr.iter() {
                        out.extend_from_slice(&id.to_le_bytes());
                    }
                }
            }
        }
        // Biome storage is appended only when it carries information; legacy
        // all-plains columns keep the compact pre-biome checkpoint size.
        if self
            .biomes
            .iter()
            .any(|section| section.0.iter().any(|&id| id != 0))
        {
            for section in &self.biomes {
                for id in section.0 {
                    out.extend_from_slice(&id.to_le_bytes());
                }
            }
        }
    }

    /// Decodes a column from raw uncompressed section arrays.
    pub fn decode_raw_checkpoint(bytes: &[u8]) -> std::io::Result<Self> {
        let invalid = || {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid raw chunk checkpoint",
            )
        };
        let (count_bytes, mut rest) = bytes.split_at_checked(2).ok_or_else(invalid)?;
        let count = u16::from_le_bytes(count_bytes.try_into().map_err(|_| invalid())?) as usize;
        if count != OVERWORLD_SECTIONS {
            return Err(invalid());
        }
        let mut sections = Vec::with_capacity(count);
        for _ in 0..count {
            let (tag, tail) = rest.split_at_checked(1).ok_or_else(invalid)?;
            rest = tail;
            match tag[0] {
                0 => {
                    let (id_bytes, tail) = rest.split_at_checked(2).ok_or_else(invalid)?;
                    rest = tail;
                    let id = u16::from_le_bytes(id_bytes.try_into().map_err(|_| invalid())?);
                    sections.push(ChunkSection::Uniform(id));
                }
                1 => {
                    let (raw, tail) = rest.split_at_checked(4096 * 2).ok_or_else(invalid)?;
                    rest = tail;
                    let mut arr = Box::new([0u16; 4096]);
                    let (pairs, _) = raw.as_chunks::<2>();
                    for (dst, pair) in arr.iter_mut().zip(pairs) {
                        *dst = u16::from_le_bytes(*pair);
                    }
                    sections.push(ChunkSection::Blocks(arr));
                }
                _ => return Err(invalid()),
            }
        }
        let mut biomes = Vec::with_capacity(sections.len());
        if rest.is_empty() {
            // Checkpoints written before biome storage was added.
            biomes.resize(sections.len(), SectionBiomes::default());
        } else {
            let expected = sections.len() * BIOME_CELLS * 2;
            if rest.len() != expected {
                return Err(invalid());
            }
            let (cells, _) = rest.as_chunks::<2>();
            for section in cells.as_chunks::<BIOME_CELLS>().0 {
                let mut ids = [0u16; BIOME_CELLS];
                for (dst, pair) in ids.iter_mut().zip(section) {
                    *dst = u16::from_le_bytes(*pair);
                }
                biomes.push(SectionBiomes(ids));
            }
        }
        Ok(Self {
            sections,
            block_entities: Vec::new(),
            block_ticks: Vec::new(),
            vanilla_light: None,
            biomes,
            structure_starts: Vec::new(),
            structure_references: std::collections::BTreeMap::new(),
            entities: Vec::new(),
            dirty: false,
            revision: 0,
        })
    }

    /// Creates a standard flat chunk (`Y = -64..64` solid stone, `64..` air).
    #[must_use]
    pub fn flat() -> Self {
        let mut sections = Vec::with_capacity(OVERWORLD_SECTIONS);
        for idx in 0..OVERWORLD_SECTIONS {
            let state = if idx < 8 { 1 } else { 0 };
            sections.push(ChunkSection::Uniform(state));
        }
        Self {
            sections,
            block_entities: Vec::new(),
            block_ticks: Vec::new(),
            vanilla_light: None,
            biomes: vec![SectionBiomes::default(); OVERWORLD_SECTIONS],
            structure_starts: Vec::new(),
            structure_references: std::collections::BTreeMap::new(),
            entities: Vec::new(),
            dirty: false,
            revision: 0,
        }
    }

    /// Creates a [`ChunkColumn`] from pre-built sections.
    #[must_use]
    pub fn from_sections(sections: Vec<ChunkSection>) -> Self {
        let biomes = vec![SectionBiomes::default(); sections.len()];
        Self {
            sections,
            block_entities: Vec::new(),
            block_ticks: Vec::new(),
            vanilla_light: None,
            biomes,
            structure_starts: Vec::new(),
            structure_references: std::collections::BTreeMap::new(),
            entities: Vec::new(),
            dirty: false,
            revision: 0,
        }
    }

    /// Clears the dirty flag on this chunk column.
    pub fn clear_dirty(&mut self) {
        self.dirty = false;
    }

    /// Gets block state ID at chunk-local `(x, y, z)` (`x, z in 0..16`, `y in -64..320`).
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn get_block(&self, x: usize, y: i32, z: usize) -> u16 {
        if !(MIN_WORLD_Y..MAX_WORLD_Y).contains(&y) || x >= 16 || z >= 16 {
            return 0;
        }
        let sec_idx = ((y - MIN_WORLD_Y) / 16) as usize;
        let local_y = ((y - MIN_WORLD_Y) % 16) as usize;
        self.sections
            .get(sec_idx)
            .map_or(0, |sec| sec.get(x, local_y, z))
    }

    /// Sets block state ID at chunk-local `(x, y, z)` and marks the chunk dirty.
    pub fn set_block(&mut self, x: usize, y: i32, z: usize, state_id: u16) -> bool {
        if !(MIN_WORLD_Y..MAX_WORLD_Y).contains(&y) || x >= 16 || z >= 16 {
            return false;
        }
        let sec_idx = ((y - MIN_WORLD_Y) / 16) as usize;
        let local_y = ((y - MIN_WORLD_Y) % 16) as usize;
        let Some(sec) = self.sections.get_mut(sec_idx) else {
            return false;
        };
        sec.set(x, local_y, z, state_id);
        self.vanilla_light = None;
        self.dirty = true;
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// Bulk-generation block write for freshly built columns: callers
    /// guarantee `x,z < 16` and `y` inside the container, so this skips
    /// the range checks and per-call revision bumps of [`Self::set_block`]
    /// (dirty is still marked; `vanilla_light` is already `None` on
    /// generated columns).
    pub fn set_block_generated(&mut self, x: usize, y: i32, z: usize, state_id: u16) {
        let sec_idx = ((y - MIN_WORLD_Y) / 16) as usize;
        let local_y = ((y - MIN_WORLD_Y) % 16) as usize;
        if let Some(sec) = self.sections.get_mut(sec_idx) {
            sec.set(x, local_y, z, state_id);
        }
        self.dirty = true;
    }

    /// Gets the biome registry ID at chunk-local `(x, y, z)`.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn get_biome(&self, x: usize, y: i32, z: usize) -> u16 {
        if !(MIN_WORLD_Y..MAX_WORLD_Y).contains(&y) || x >= 16 || z >= 16 {
            return 0;
        }
        let sec_idx = ((y - MIN_WORLD_Y) / 16) as usize;
        let local_y = ((y - MIN_WORLD_Y) % 16) as usize;
        self.biomes
            .get(sec_idx)
            .map_or(0, |section| section.get(x / 4, local_y / 4, z / 4))
    }

    /// Sets the biome of one block column across every section.
    pub fn set_biome_column(&mut self, x: usize, z: usize, biome: u16) {
        if x >= 16 || z >= 16 {
            return;
        }
        let mut changed = false;
        for section in &mut self.biomes {
            for y in 0..4 {
                if section.get(x / 4, y, z / 4) != biome {
                    section.set(x / 4, y, z / 4, biome);
                    changed = true;
                }
            }
        }
        if changed {
            self.dirty = true;
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// Sets a single `4x4x4` biome cell (`bx in 0..4`, `world_by in 0..sections*4`, `bz in 0..4`).
    pub fn set_biome_cell(&mut self, bx: usize, world_by: usize, bz: usize, biome: u16) {
        if bx >= 4 || bz >= 4 {
            return;
        }
        let sec_idx = world_by / 4;
        let local_by = world_by % 4;
        if let Some(section) = self.biomes.get_mut(sec_idx)
            && section.get(bx, local_by, bz) != biome
        {
            section.set(bx, local_by, bz, biome);
            self.dirty = true;
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// Serializes this chunk column into a [`LevelChunkWithLight`] packet using `provider`.
    #[must_use]
    pub fn to_packet_with(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        provider: &dyn rad_core::registry_provider::RegistryProvider,
    ) -> LevelChunkWithLight {
        let tables = LightTables::from_provider(provider);
        self.to_packet_with_tables(chunk_x, chunk_z, &tables)
    }

    /// Serializes this chunk column into a [`LevelChunkWithLight`] packet using precomputed `tables`.
    #[must_use]
    pub fn to_packet_with_tables(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        tables: &LightTables,
    ) -> LevelChunkWithLight {
        self.to_packet_with_tables_and_neighbors(chunk_x, chunk_z, tables, [None, None, None, None])
    }

    /// Serializes this chunk column using precomputed `tables` and optional `[west, east, north, south]` neighbors for cross-chunk lighting.
    #[must_use]
    pub fn to_packet_with_tables_and_neighbors(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        tables: &LightTables,
        neighbors: [Option<&Self>; 4],
    ) -> LevelChunkWithLight {
        self.to_packet_with_tables_and_neighbors_dim(
            chunk_x,
            chunk_z,
            tables,
            neighbors,
            0..OVERWORLD_SECTIONS,
        )
    }

    /// Container section window for a dimension with the given `min_y` and
    /// `height` in blocks (Overworld `-64..320` → `0..24`; Nether/End
    /// `0..256` → `4..20`).
    #[must_use]
    pub fn section_range_for(min_y: i32, height: i32) -> std::ops::Range<usize> {
        let start = ((min_y - MIN_WORLD_Y) / 16).clamp(0, OVERWORLD_SECTIONS as i32) as usize;
        let end = ((min_y + height - MIN_WORLD_Y) / 16)
            .clamp(start as i32, OVERWORLD_SECTIONS as i32) as usize;
        start..end
    }

    /// Builds the [`ChunkPacketCacheKey`] for this column's framed packet.
    ///
    /// `dim` is the dimension the packet is encoded for. It is part of the
    /// key (plan item A2): Nether and End share the clamped `4..20`
    /// section window, so without it the same `(chunk_x, chunk_z)`,
    /// window, neighbours, and tables would alias across dimensions and a
    /// packet encoded for one dimension's column could be served for the
    /// other dimension's column at the same coordinates. Callers that
    /// know the dimension (the chunk streamer, `WorldState`) must pass it;
    /// the column itself does not know which dimension it belongs to.
    ///
    /// `tables_id` must identify the `LightTables` allocation passed to the
    /// encoder (callers with an `Arc<LightTables>` pass `Arc::as_ptr` cast
    /// to `usize`) and stay valid while entries keyed by it are used.
    /// `neighbors` is `[west, east, north, south]`, matching
    /// [`Self::to_packet_with_tables_and_neighbors_dim`], and
    /// `section_range` is clamped exactly as the encoder clamps it, so
    /// dimension windows (e.g. Nether/End `4..20`) get distinct keys from
    /// the full range.
    ///
    /// Soundness of the fingerprints (audited mutation paths):
    ///
    /// - Centre blocks/biomes: every post-generation mutation goes through
    ///   [`Self::set_block`] or `set_biome_column`/`set_biome_cell`, which
    ///   bump `revision` (the biome setters only when a value actually
    ///   changes), so `revision` identifies centre content. The bulk
    ///   generation writer `set_block_generated` does not bump, but it is
    ///   only called on freshly built columns before their first encode.
    ///   Wholesale column replacement that bypasses revisions (checkpoint
    ///   restore, generator swap) must clear the cache instead, and a
    ///   column that leaves the store and is later reloaded (revision
    ///   resets, so fingerprints alone can collide with the previous
    ///   lifetime's entry) must have its entries dropped via
    ///   [`ChunkPacketCache::remove_chunk`] on eviction and on the fresh
    ///   insert (see [`ChunkPacketCache::remove_chunk`]).
    /// - `dirty` and vanilla-light presence are folded in separately
    ///   because saving clears `dirty` without bumping `revision`; with
    ///   preserved light present that toggle alone switches the encoder
    ///   between the vanilla fast path and full recomputation.
    /// - Preserved light itself is fingerprinted by content hash only
    ///   when the encoder's fast path can take it (full range and not
    ///   dirty): centre fast-path output derives from it directly, and
    ///   in every other mode the centre light is never read.
    /// - Neighbours: the encoder reads only each neighbour's preserved
    ///   light border plane facing this chunk (sky seeding and
    ///   block-light seeding), never its blocks, biomes, or revision, so
    ///   the fingerprint is exactly that input (presence plus a hash of
    ///   the facing border plane).
    #[must_use]
    pub fn packet_cache_key(
        &self,
        dim: DimensionId,
        chunk_x: i32,
        chunk_z: i32,
        tables_id: usize,
        neighbors: [Option<&Self>; 4],
        section_range: &std::ops::Range<usize>,
    ) -> ChunkPacketCacheKey {
        let sec_start = section_range.start.min(OVERWORLD_SECTIONS);
        let sec_end = section_range.end.clamp(sec_start, OVERWORLD_SECTIONS);
        let full_range = sec_start == 0 && sec_end == OVERWORLD_SECTIONS;
        let mut hasher = rustc_hash::FxHasher::default();
        hasher.write_u64(self.revision);
        hasher.write_u8(u8::from(self.dirty));
        hasher.write_usize(self.sections.len());
        hasher.write_usize(self.biomes.len());
        match &self.vanilla_light {
            None => hasher.write_u8(0),
            Some(light) => {
                hasher.write_u8(1);
                // Only the fast path reads centre light, and it requires
                // the full range on a clean column.
                if full_range && !self.dirty {
                    hasher.write_u64(vanilla_light_fingerprint(light));
                }
            }
        }
        ChunkPacketCacheKey {
            dimension: dim,
            tables_id,
            chunk_x,
            chunk_z,
            sec_start: u16::try_from(sec_start).unwrap_or(u16::MAX),
            sec_end: u16::try_from(sec_end).unwrap_or(u16::MAX),
            center_fingerprint: hasher.finish(),
            neighbor_fingerprints: std::array::from_fn(|plane| {
                neighbor_light_fingerprint(neighbors[plane], plane)
            }),
        }
    }

    /// Serializes this chunk column restricted to `section_range` container
    /// sections, for dimensions whose section window is a subrange of the
    /// container (Nether/End send 16 sections starting at container
    /// section 4, matching their `min_y = 0`). Lighting is computed over
    /// the full container and sliced to the window; the vanilla-light fast
    /// path and neighbour light seeding only apply to the full range.
    #[must_use]
    pub fn to_packet_with_tables_and_neighbors_dim(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        tables: &LightTables,
        neighbors: [Option<&Self>; 4],
        section_range: std::ops::Range<usize>,
    ) -> LevelChunkWithLight {
        let sec_start = section_range.start.min(OVERWORLD_SECTIONS);
        let sec_end = section_range.end.clamp(sec_start, OVERWORLD_SECTIONS);
        let full_range = sec_start == 0 && sec_end == OVERWORLD_SECTIONS;
        let dim_min_y = MIN_WORLD_Y + sec_start as i32 * 16;
        let dim_max_y = MIN_WORLD_Y + sec_end as i32 * 16;
        let mut data = BytesMut::with_capacity(1024);
        for idx in sec_start..sec_end {
            self.sections[idx].encode_paletted(&mut data);
            match self.biomes.get(idx) {
                Some(biomes) => {
                    encode_biome_container(biomes, &mut data, tables.biome_registry_size)
                }
                None => encode_biome_container(
                    &SectionBiomes::default(),
                    &mut data,
                    tables.biome_registry_size,
                ),
            }
        }

        let total_light_sections = OVERWORLD_SECTIONS + 2; // 26 sections: below(-1), 0..23, above(24)
        if full_range
            && !self.dirty
            && let Some(vl) = &self.vanilla_light
        {
            let mut sky_light_mask: u32 = 0;
            let mut empty_sky_light_mask: u32 = 0;
            let mut sky_lights = Vec::new();
            for (idx, arr) in vl.sky_sections.iter().enumerate() {
                if arr.iter().all(|&b| b == 0) {
                    empty_sky_light_mask |= 1u32 << idx;
                } else {
                    sky_light_mask |= 1u32 << idx;
                    sky_lights.push(arr.to_vec());
                }
            }
            let mut block_light_mask: u32 = 0;
            let mut empty_block_light_mask: u32 = 0;
            let mut block_lights = Vec::new();
            for (idx, arr) in vl.block_sections.iter().enumerate() {
                if arr.iter().all(|&b| b == 0) {
                    empty_block_light_mask |= 1u32 << idx;
                } else {
                    block_light_mask |= 1u32 << idx;
                    block_lights.push(arr.to_vec());
                }
            }
            let motion_blocking = self.packed_motion_blocking_heightmap();
            return LevelChunkWithLight {
                chunk_x,
                chunk_z,
                heightmaps: vec![HeightmapEntry {
                    kind: VarInt(4),
                    data: motion_blocking,
                }],
                data: data.to_vec(),
                sky_light_mask: sky_light_mask.to_le_bytes().to_vec(),
                block_light_mask: block_light_mask.to_le_bytes().to_vec(),
                empty_sky_light_mask: empty_sky_light_mask.to_le_bytes().to_vec(),
                empty_block_light_mask: empty_block_light_mask.to_le_bytes().to_vec(),
                sky_lights,
                block_lights,
            };
        }
        let mut sky_sections: Vec<[u8; 2048]> = vec![[0u8; 2048]; total_light_sections];
        sky_sections[total_light_sections - 1].fill(0xFF); // above-world sky is always 15

        let mut min_active_sec = OVERWORLD_SECTIONS;

        // 1. Column-by-column vertical skylight pass from top down.
        for z in 0..16usize {
            for x in 0..16usize {
                let mut light: u8 = 15;
                for sec_idx in (0..OVERWORLD_SECTIONS).rev() {
                    if light == 0 {
                        break;
                    }
                    let light_sec_idx = sec_idx + 1;
                    if let ChunkSection::Uniform(state) = self.sections[sec_idx] {
                        let opacity = tables.opacity(state);
                        if opacity == 0 {
                            for ly in 0..16usize {
                                set_nibble(&mut sky_sections[light_sec_idx], x, ly, z, light);
                            }
                            continue;
                        } else if opacity >= 15 {
                            min_active_sec = min_active_sec.min(sec_idx);
                            break;
                        }
                    }
                    min_active_sec = min_active_sec.min(sec_idx);
                    for ly in (0..16usize).rev() {
                        let state = self.sections[sec_idx].get(x, ly, z);
                        let opacity = tables.opacity(state);
                        if opacity >= 15 {
                            light = 0;
                            break;
                        }
                        if opacity > 0 {
                            light = light.saturating_sub(opacity);
                        }
                        set_nibble(&mut sky_sections[light_sec_idx], x, ly, z, light);
                    }
                }
            }
        }

        // 2. 3D horizontal/vertical skylight flood-fill around canopies, overhangs, and cave mouths.
        if min_active_sec < OVERWORLD_SECTIONS {
            let mut sky_queue = std::collections::VecDeque::new();
            let start_sec = min_active_sec.saturating_sub(1);
            for sec_idx in start_sec..OVERWORLD_SECTIONS {
                let light_sec_idx = sec_idx + 1;
                if matches!(self.sections[sec_idx], ChunkSection::Uniform(0))
                    && sec_idx > min_active_sec + 1
                {
                    continue;
                }
                for ly in 0..16usize {
                    let y = MIN_WORLD_Y + (sec_idx as i32) * 16 + ly as i32;
                    for z in 0..16usize {
                        for x in 0..16usize {
                            let cur = get_nibble(&sky_sections[light_sec_idx], x, ly, z);
                            if cur <= 1 {
                                continue;
                            }
                            let mut needs_spread = false;
                            for (dx, dy, dz) in [
                                (1i32, 0i32, 0i32),
                                (-1, 0, 0),
                                (0, 0, 1),
                                (0, 0, -1),
                                (0, -1, 0),
                            ] {
                                let nx = x as i32 + dx;
                                let ny = y + dy;
                                let nz = z as i32 + dz;
                                if !(0..16).contains(&nx)
                                    || !(0..16).contains(&nz)
                                    || !(MIN_WORLD_Y..MAX_WORLD_Y).contains(&ny)
                                {
                                    continue;
                                }
                                let nsec = ((ny - MIN_WORLD_Y) / 16) as usize;
                                let nly = ((ny - MIN_WORLD_Y) % 16) as usize;
                                let nopacity = tables.opacity(self.sections[nsec].get(
                                    nx as usize,
                                    nly,
                                    nz as usize,
                                ));
                                if nopacity < 15 {
                                    let ncur = get_nibble(
                                        &sky_sections[nsec + 1],
                                        nx as usize,
                                        nly,
                                        nz as usize,
                                    );
                                    if cur.saturating_sub(nopacity.max(1)) > ncur {
                                        needs_spread = true;
                                        break;
                                    }
                                }
                            }
                            if needs_spread {
                                sky_queue.push_back((x as i32, y, z as i32, cur));
                            }
                        }
                    }
                }
            }

            // Seed cross-chunk skylight from adjacent chunks' Vanilla light borders when available.
            let border_specs: [(usize, usize, usize, bool); 4] = [
                (0, 15, 0, true),  // west neighbor (cx-1): its x=15 -> our x=0
                (1, 0, 15, true),  // east neighbor (cx+1): its x=0 -> our x=15
                (2, 15, 0, false), // north neighbor (cz-1): its z=15 -> our z=0
                (3, 0, 15, false), // south neighbor (cz+1): its z=0 -> our z=15
            ];
            for (n_idx, n_coord, our_coord, along_z) in border_specs {
                let Some(nb) = neighbors[n_idx] else {
                    continue;
                };
                let Some(vl) = nb.vanilla_light.as_deref() else {
                    continue;
                };
                if vl.sky_sections.len() != OVERWORLD_SECTIONS + 2 {
                    continue;
                }
                for sec_idx in start_sec..OVERWORLD_SECTIONS {
                    for ly in 0..16usize {
                        let y = MIN_WORLD_Y + (sec_idx as i32) * 16 + ly as i32;
                        for t in 0..16usize {
                            let (nx, nz, ox, oz) = if along_z {
                                (n_coord, t, our_coord, t)
                            } else {
                                (t, n_coord, t, our_coord)
                            };
                            let nlight = get_nibble(&vl.sky_sections[sec_idx + 1], nx, ly, nz);
                            if nlight <= 1 {
                                continue;
                            }
                            let opacity = tables.opacity(self.sections[sec_idx].get(ox, ly, oz));
                            if opacity >= 15 {
                                continue;
                            }
                            let next_level = nlight.saturating_sub(opacity.max(1));
                            let cur = get_nibble(&sky_sections[sec_idx + 1], ox, ly, oz);
                            if next_level > cur {
                                set_nibble(&mut sky_sections[sec_idx + 1], ox, ly, oz, next_level);
                                sky_queue.push_back((ox as i32, y, oz as i32, next_level));
                            }
                        }
                    }
                }
            }

            while let Some((x, y, z, level)) = sky_queue.pop_front() {
                if level <= 1 {
                    continue;
                }
                for (dx, dy, dz) in [
                    (1, 0, 0),
                    (-1, 0, 0),
                    (0, 1, 0),
                    (0, -1, 0),
                    (0, 0, 1),
                    (0, 0, -1),
                ] {
                    let nx = x + dx;
                    let ny = y + dy;
                    let nz = z + dz;
                    if !(0..16).contains(&nx)
                        || !(0..16).contains(&nz)
                        || !(MIN_WORLD_Y..MAX_WORLD_Y).contains(&ny)
                    {
                        continue;
                    }
                    let nsec = ((ny - MIN_WORLD_Y) / 16) as usize;
                    let nly = ((ny - MIN_WORLD_Y) % 16) as usize;
                    let nstate = self.sections[nsec].get(nx as usize, nly, nz as usize);
                    let opacity = tables.opacity(nstate);
                    if opacity >= 15 {
                        continue;
                    }
                    let next_level = level.saturating_sub(opacity.max(1));
                    if next_level == 0 {
                        continue;
                    }
                    let cur = get_nibble(&sky_sections[nsec + 1], nx as usize, nly, nz as usize);
                    if next_level > cur {
                        set_nibble(
                            &mut sky_sections[nsec + 1],
                            nx as usize,
                            nly,
                            nz as usize,
                            next_level,
                        );
                        sky_queue.push_back((nx, ny, nz, next_level));
                    }
                }
            }
        }

        let mut sky_light_mask: u32 = 0;
        let mut empty_sky_light_mask: u32 = 0;
        let mut sky_lights = Vec::new();
        // Internal light index = container section + 1 (0 = below world,
        // 25 = above). Output index 0 is the section below the window
        // (container sec_start-1 -> internal sec_start) and the last is
        // the section above the window (container sec_end -> internal
        // sec_end+1), so the window slice is sec_start..sec_end+2.
        let sky_sections: Vec<[u8; 2048]> = if full_range {
            sky_sections
        } else {
            sky_sections[sec_start..sec_end + 2].to_vec()
        };
        for (idx, arr) in sky_sections.into_iter().enumerate() {
            if arr.iter().all(|&b| b == 0) {
                empty_sky_light_mask |= 1u32 << idx;
            } else {
                sky_light_mask |= 1u32 << idx;
                sky_lights.push(arr.to_vec());
            }
        }

        // Dynamic block light BFS when any light emitter is present in this chunk.
        let mut block_sections: Vec<[u8; 2048]> = vec![[0u8; 2048]; total_light_sections];
        let mut queue = std::collections::VecDeque::new();
        for (sec_idx, sec) in self.sections.iter().enumerate() {
            let has_emitter = match sec {
                ChunkSection::Uniform(s) => tables.emission(*s) > 0,
                ChunkSection::Blocks(_) => true,
            };
            if !has_emitter {
                continue;
            }
            for ly in 0..16usize {
                for z in 0..16usize {
                    for x in 0..16usize {
                        let emit = tables.emission(sec.get(x, ly, z));
                        if emit > 0 {
                            let y = MIN_WORLD_Y + (sec_idx as i32) * 16 + ly as i32;
                            set_nibble(&mut block_sections[sec_idx + 1], x, ly, z, emit);
                            queue.push_back((x as i32, y, z as i32, emit));
                        }
                    }
                }
            }
        }

        // Seed cross-chunk block light from adjacent chunks' Vanilla light borders when available.
        let border_specs: [(usize, usize, usize, bool); 4] = [
            (0, 15, 0, true),
            (1, 0, 15, true),
            (2, 15, 0, false),
            (3, 0, 15, false),
        ];
        for (n_idx, n_coord, our_coord, along_z) in border_specs {
            let Some(nb) = neighbors[n_idx] else {
                continue;
            };
            let Some(vl) = nb.vanilla_light.as_deref() else {
                continue;
            };
            if vl.block_sections.len() != OVERWORLD_SECTIONS + 2 {
                continue;
            }
            for sec_idx in 0..OVERWORLD_SECTIONS {
                if vl.block_sections[sec_idx + 1].iter().all(|&b| b == 0) {
                    continue;
                }
                for ly in 0..16usize {
                    let y = MIN_WORLD_Y + (sec_idx as i32) * 16 + ly as i32;
                    for t in 0..16usize {
                        let (nx, nz, ox, oz) = if along_z {
                            (n_coord, t, our_coord, t)
                        } else {
                            (t, n_coord, t, our_coord)
                        };
                        let nlight = get_nibble(&vl.block_sections[sec_idx + 1], nx, ly, nz);
                        if nlight <= 1 {
                            continue;
                        }
                        let opacity = tables.opacity(self.sections[sec_idx].get(ox, ly, oz));
                        if opacity >= 15 {
                            continue;
                        }
                        let next_level = nlight.saturating_sub(1 + opacity);
                        let cur = get_nibble(&block_sections[sec_idx + 1], ox, ly, oz);
                        if next_level > cur {
                            set_nibble(&mut block_sections[sec_idx + 1], ox, ly, oz, next_level);
                            queue.push_back((ox as i32, y, oz as i32, next_level));
                        }
                    }
                }
            }
        }

        while let Some((x, y, z, level)) = queue.pop_front() {
            if level <= 1 {
                continue;
            }
            for (dx, dy, dz) in [
                (1, 0, 0),
                (-1, 0, 0),
                (0, 1, 0),
                (0, -1, 0),
                (0, 0, 1),
                (0, 0, -1),
            ] {
                let nx = x + dx;
                let ny = y + dy;
                let nz = z + dz;
                if !(0..16).contains(&nx)
                    || !(0..16).contains(&nz)
                    || !(MIN_WORLD_Y..MAX_WORLD_Y).contains(&ny)
                {
                    continue;
                }
                let nsec = ((ny - MIN_WORLD_Y) / 16) as usize;
                let nly = ((ny - MIN_WORLD_Y) % 16) as usize;
                let nstate = self.sections[nsec].get(nx as usize, nly, nz as usize);
                let opacity = tables.opacity(nstate);
                if opacity >= 15 {
                    continue;
                }
                let next_level = level.saturating_sub(1 + opacity);
                if next_level == 0 {
                    continue;
                }
                let cur = get_nibble(&block_sections[nsec + 1], nx as usize, nly, nz as usize);
                if next_level > cur {
                    set_nibble(
                        &mut block_sections[nsec + 1],
                        nx as usize,
                        nly,
                        nz as usize,
                        next_level,
                    );
                    queue.push_back((nx, ny, nz, next_level));
                }
            }
        }

        let mut block_light_mask: u32 = 0;
        let mut empty_block_light_mask: u32 = 0;
        let mut block_lights = Vec::new();
        let block_sections: Vec<[u8; 2048]> = if full_range {
            block_sections
        } else {
            block_sections[sec_start..sec_end + 2].to_vec()
        };
        for (idx, arr) in block_sections.into_iter().enumerate() {
            if arr.iter().all(|&b| b == 0) {
                empty_block_light_mask |= 1u32 << idx;
            } else {
                block_light_mask |= 1u32 << idx;
                block_lights.push(arr.to_vec());
            }
        }

        let motion_blocking = self.packed_motion_blocking_heightmap_for(dim_min_y, dim_max_y);
        let heightmaps = vec![HeightmapEntry {
            kind: VarInt(4), // MOTION_BLOCKING
            data: motion_blocking,
        }];

        LevelChunkWithLight {
            chunk_x,
            chunk_z,
            heightmaps,
            data: data.to_vec(),
            sky_light_mask: sky_light_mask.to_le_bytes().to_vec(),
            block_light_mask: block_light_mask.to_le_bytes().to_vec(),
            empty_sky_light_mask: empty_sky_light_mask.to_le_bytes().to_vec(),
            empty_block_light_mask: empty_block_light_mask.to_le_bytes().to_vec(),
            sky_lights,
            block_lights,
        }
    }

    fn packed_motion_blocking_heightmap(&self) -> Vec<i64> {
        self.packed_motion_blocking_heightmap_for(MIN_WORLD_Y, MAX_WORLD_Y)
    }

    fn packed_motion_blocking_heightmap_for(&self, min_y: i32, max_y: i32) -> Vec<i64> {
        // 9 bits per column (values 0..384), 7 columns per i64 -> 37 i64s for 256 columns.
        let mut longs = vec![0i64; 37];
        for z in 0..16 {
            for x in 0..16 {
                let mut height_val: u64 = 0;
                for y in (min_y..max_y).rev() {
                    if self.get_block(x, y, z) != 0 {
                        height_val = (y - min_y + 1) as u64;
                        break;
                    }
                }
                let col_idx = z * 16 + x;
                let long_idx = col_idx / 7;
                let bit_offset = (col_idx % 7) * 9;
                longs[long_idx] |= ((height_val & 0x1FF) as i64) << bit_offset;
            }
        }
        longs
    }

    /// Encodes modified block sections to compact zlib-compressed bytes for `.mca` storage.
    pub fn encode_storage_bytes(&self) -> std::io::Result<Vec<u8>> {
        let mut raw = BytesMut::with_capacity(4096);
        raw.put_u32(0x5241_4431); // "RAD1" section snapshot header
        for sec in &self.sections {
            match sec {
                ChunkSection::Uniform(id) => {
                    raw.put_u8(0);
                    raw.put_u16(*id);
                }
                ChunkSection::Blocks(arr) => {
                    raw.put_u8(1);
                    for &id in arr.iter() {
                        raw.put_u16(id);
                    }
                }
            }
        }
        // Biome storage is appended only when it carries information; legacy
        // all-plains columns keep the compact pre-biome payload size.
        if self
            .biomes
            .iter()
            .any(|section| section.0.iter().any(|&id| id != 0))
        {
            for section in &self.biomes {
                for id in section.0 {
                    raw.put_u16(id);
                }
            }
        }
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(&raw)?;
        enc.finish()
    }

    /// Decodes a chunk from zlib-compressed `.mca` payload bytes with bounded decompression using `provider`.
    pub fn decode_storage_bytes_checked_with(
        compressed: &[u8],
        provider: &dyn rad_core::registry_provider::RegistryProvider,
    ) -> std::result::Result<Self, AnvilDecodeError> {
        let mut dec = ZlibDecoder::new(compressed).take(MAX_CHUNK_STORAGE_RAW_BYTES as u64 + 1);
        let mut raw = Vec::new();
        if dec.read_to_end(&mut raw).is_err() || raw.len() > MAX_CHUNK_STORAGE_RAW_BYTES {
            return Err(AnvilDecodeError::ForeignOrCorrupt);
        }
        if raw.first() == Some(&0x0A) {
            return Self::decode_vanilla_nbt_chunk_with(&raw, provider);
        }
        if raw.len() < 4 || &raw[..4] != b"RAD1" {
            return Err(AnvilDecodeError::ForeignOrCorrupt);
        }
        let mut cursor = 4usize;
        let mut sections = Vec::with_capacity(OVERWORLD_SECTIONS);
        for _ in 0..OVERWORLD_SECTIONS {
            let tag = *raw.get(cursor).ok_or(AnvilDecodeError::ForeignOrCorrupt)?;
            cursor += 1;
            if tag == 0 {
                let slice = raw
                    .get(cursor..cursor + 2)
                    .ok_or(AnvilDecodeError::ForeignOrCorrupt)?;
                let bytes: [u8; 2] = slice
                    .try_into()
                    .map_err(|_| AnvilDecodeError::ForeignOrCorrupt)?;
                cursor += 2;
                sections.push(ChunkSection::Uniform(u16::from_be_bytes(bytes)));
            } else if tag == 1 {
                let mut arr = Box::new([0u16; 4096]);
                for slot in arr.iter_mut() {
                    let slice = raw
                        .get(cursor..cursor + 2)
                        .ok_or(AnvilDecodeError::ForeignOrCorrupt)?;
                    let bytes: [u8; 2] = slice
                        .try_into()
                        .map_err(|_| AnvilDecodeError::ForeignOrCorrupt)?;
                    cursor += 2;
                    *slot = u16::from_be_bytes(bytes);
                }
                sections.push(ChunkSection::Blocks(arr));
            } else {
                return Err(AnvilDecodeError::ForeignOrCorrupt);
            }
        }
        let mut biomes = Vec::with_capacity(OVERWORLD_SECTIONS);
        if cursor < raw.len() {
            let expected = OVERWORLD_SECTIONS * BIOME_CELLS * 2;
            if raw.len() - cursor != expected {
                return Err(AnvilDecodeError::ForeignOrCorrupt);
            }
            for _ in 0..OVERWORLD_SECTIONS {
                let mut ids = [0u16; BIOME_CELLS];
                for slot in ids.iter_mut() {
                    let slice = raw
                        .get(cursor..cursor + 2)
                        .ok_or(AnvilDecodeError::ForeignOrCorrupt)?;
                    let bytes: [u8; 2] = slice
                        .try_into()
                        .map_err(|_| AnvilDecodeError::ForeignOrCorrupt)?;
                    cursor += 2;
                    *slot = u16::from_be_bytes(bytes);
                }
                biomes.push(SectionBiomes(ids));
            }
        } else {
            biomes.resize(OVERWORLD_SECTIONS, SectionBiomes::default());
        }
        Ok(Self {
            sections,
            block_entities: Vec::new(),
            block_ticks: Vec::new(),
            vanilla_light: None,
            biomes,
            structure_starts: Vec::new(),
            structure_references: std::collections::BTreeMap::new(),
            entities: Vec::new(),
            dirty: false,
            revision: 0,
        })
    }

    fn decode_vanilla_nbt_chunk_with(
        raw: &[u8],
        provider: &dyn rad_core::registry_provider::RegistryProvider,
    ) -> std::result::Result<Self, AnvilDecodeError> {
        Self::decode_vanilla_nbt_chunk_with_metadata_and_provider(raw, provider)
            .map(|imp| imp.column)
    }

    /// Decodes a vanilla Anvil NBT chunk using `provider` while preserving `DataVersion`, `block_entities`, and `biomes`.
    pub fn decode_vanilla_nbt_chunk_with_metadata_and_provider(
        raw: &[u8],
        provider: &dyn rad_core::registry_provider::RegistryProvider,
    ) -> std::result::Result<VanillaImportChunk, AnvilDecodeError> {
        use rad_core::nbt::{NbtTag, decode_named_nbt};

        let mut cursor = raw;
        let Ok((_, NbtTag::Compound(root))) = decode_named_nbt(&mut cursor) else {
            return Err(AnvilDecodeError::ForeignOrCorrupt);
        };
        let Some(NbtTag::List(nbt_sections)) = root.get("sections") else {
            return Err(AnvilDecodeError::ForeignOrCorrupt);
        };
        let data_version = match root.get("DataVersion") {
            Some(NbtTag::Int(v)) => Some(*v),
            _ => None,
        };
        let status = match root.get("Status") {
            Some(NbtTag::String(s)) => Some(s.clone()),
            _ => None,
        };
        if let Some(status_name) = status.as_deref()
            && status_name != "minecraft:full"
        {
            tracing::warn!(
                status = status_name,
                "importing Anvil chunk whose Status is not minecraft:full; decoding its sections as stored"
            );
        }
        let heightmaps = match root.get("Heightmaps") {
            Some(NbtTag::Compound(map)) => Some(map.clone()),
            _ => None,
        };
        // `isLightOn=false` marks chunks whose stored light must be discarded
        // and recomputed (vanilla relights on load); honour it instead of
        // trusting the placeholder arrays a light-less export writes.
        let light_on = match root.get("isLightOn") {
            Some(NbtTag::Byte(v)) => Some(*v != 0),
            _ => None,
        };
        let block_entities = match root.get("block_entities") {
            Some(NbtTag::List(list)) => list
                .iter()
                .filter_map(|tag| match tag {
                    NbtTag::Compound(map) => Some(map.clone()),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        let block_ticks = match root.get("block_ticks") {
            Some(NbtTag::List(list)) => list
                .iter()
                .filter_map(|tag| match tag {
                    NbtTag::Compound(map) => Some(map.clone()),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        // Structure starts/references and generation entities ride on the
        // column so a save can write them back. Bounded and tolerant: a
        // foreign `structures` shape yields empty vectors instead of an
        // import error (only the block sections are load-critical).
        let structures_tag = match root.get("structures") {
            Some(NbtTag::Compound(map)) => Some(map),
            _ => None,
        };
        let structure_starts = structure_data::structure_starts_from_nbt(
            structures_tag.and_then(|map| map.get("starts")),
        );
        let structure_references = structure_data::structure_references_from_nbt(
            structures_tag.and_then(|map| map.get("References")),
        );
        let entities = structure_data::template_entities_from_nbt(root.get("Entities"));

        let mut section_biomes = Vec::new();
        let mut unmapped_properties: Vec<String> = Vec::new();
        let mut biomes = vec![SectionBiomes::default(); OVERWORLD_SECTIONS];
        let mut sections = vec![ChunkSection::Uniform(0); OVERWORLD_SECTIONS];
        let total_light_sections = OVERWORLD_SECTIONS + 2;
        let mut vanilla_sky = vec![[0u8; 2048]; total_light_sections];
        vanilla_sky[total_light_sections - 1].fill(0xFF);
        let mut vanilla_block = vec![[0u8; 2048]; total_light_sections];
        let mut has_vanilla_light = false;
        for sec_tag in nbt_sections {
            let NbtTag::Compound(sec) = sec_tag else {
                continue;
            };
            let Some(NbtTag::Byte(y_idx)) = sec.get("Y") else {
                continue;
            };
            let sec_pos = i32::from(*y_idx) + 4;
            if !(0..OVERWORLD_SECTIONS as i32).contains(&sec_pos) {
                continue;
            }
            if let Some(NbtTag::ByteArray(bytes)) = sec.get("SkyLight")
                && bytes.len() == 2048
            {
                for (dst, &src) in vanilla_sky[sec_pos as usize + 1].iter_mut().zip(bytes) {
                    *dst = src as u8;
                }
                has_vanilla_light = true;
            }
            if let Some(NbtTag::ByteArray(bytes)) = sec.get("BlockLight")
                && bytes.len() == 2048
            {
                for (dst, &src) in vanilla_block[sec_pos as usize + 1].iter_mut().zip(bytes) {
                    *dst = src as u8;
                }
                has_vanilla_light = true;
            }
            if let Some(NbtTag::Compound(biome_data)) = sec.get("biomes")
                && let Some(NbtTag::List(b_pal)) = biome_data.get("palette")
            {
                let names: Vec<String> = b_pal
                    .iter()
                    .filter_map(|t| match t {
                        NbtTag::String(s) => Some(s.clone()),
                        _ => None,
                    })
                    .collect();
                if !names.is_empty() {
                    section_biomes.push((*y_idx, names.clone()));
                    let palette: Vec<u16> = names
                        .iter()
                        .map(|name| {
                            provider
                                .biome_by_name(name)
                                .and_then(|id| u16::try_from(id).ok())
                                .unwrap_or(0)
                        })
                        .collect();
                    let cells: Vec<u16> = if palette.len() == 1 {
                        vec![palette[0]; BIOME_CELLS]
                    } else {
                        let bits = ((palette.len() - 1).ilog2() as usize + 1).max(1);
                        // 64 biome cells can reference at most 64 palette
                        // entries; anything wider is malformed input.
                        if bits >= 64 {
                            return Err(AnvilDecodeError::ForeignOrCorrupt);
                        }
                        let per_long = 64 / bits;
                        let mask = (1u64 << bits) - 1;
                        let mut cells = Vec::with_capacity(BIOME_CELLS);
                        match biome_data.get("data") {
                            Some(NbtTag::LongArray(longs)) => {
                                for idx in 0..BIOME_CELLS {
                                    let word =
                                        longs.get(idx / per_long).copied().unwrap_or(0) as u64;
                                    let pal_idx =
                                        ((word >> ((idx % per_long) * bits)) & mask) as usize;
                                    cells.push(palette.get(pal_idx).copied().unwrap_or(palette[0]));
                                }
                            }
                            _ => cells.extend(vec![palette[0]; BIOME_CELLS]),
                        }
                        cells
                    };
                    if let Some(section) = biomes.get_mut(sec_pos as usize) {
                        section.0.copy_from_slice(&cells);
                    }
                }
            }
            let Some(NbtTag::Compound(bs)) = sec.get("block_states") else {
                continue;
            };
            let Some(NbtTag::List(palette_tags)) = bs.get("palette") else {
                continue;
            };
            if palette_tags.is_empty() {
                continue;
            }
            // A section has 4,096 cells, so an indirect palette can never
            // legitimately exceed that; larger palettes are malformed input
            // (budgeted decode, R-A6) and must fail without panicking.
            if palette_tags.len() > 4096 {
                return Err(AnvilDecodeError::ForeignOrCorrupt);
            }
            let mut palette = Vec::with_capacity(palette_tags.len());
            for entry in palette_tags {
                let state = match entry {
                    NbtTag::String(name) => vanilla_block_entry_to_state_tracked(
                        name,
                        None,
                        provider,
                        &mut unmapped_properties,
                    )
                    .ok_or_else(|| {
                        tracing::warn!(
                            block = name,
                            "Anvil palette references unknown block; quarantining chunk"
                        );
                        AnvilDecodeError::ForeignOrCorrupt
                    })?,
                    NbtTag::Compound(map) => {
                        let name = match map
                            .get("Name")
                            .or_else(|| map.get("id"))
                            .or_else(|| map.get(""))
                        {
                            Some(NbtTag::String(name)) => name,
                            _ => return Err(AnvilDecodeError::ForeignOrCorrupt),
                        };
                        let props = match map.get("Properties").or_else(|| map.get("properties")) {
                            Some(NbtTag::Compound(p)) => Some(p),
                            _ => None,
                        };
                        vanilla_block_entry_to_state_tracked(
                            name,
                            props,
                            provider,
                            &mut unmapped_properties,
                        )
                        .ok_or_else(|| {
                            tracing::warn!(
                                block = name,
                                "Anvil palette references unknown block; quarantining chunk"
                            );
                            AnvilDecodeError::ForeignOrCorrupt
                        })?
                    }
                    _ => return Err(AnvilDecodeError::ForeignOrCorrupt),
                };
                palette.push(state);
            }
            if palette.len() == 1 {
                sections[sec_pos as usize] = ChunkSection::Uniform(palette[0]);
                continue;
            }
            let Some(NbtTag::LongArray(longs)) = bs.get("data") else {
                return Err(AnvilDecodeError::ForeignOrCorrupt);
            };
            let bits = ((palette.len() - 1).ilog2() as usize + 1).max(4);
            let per_long = 64 / bits;
            let mask = (1u64 << bits) - 1;
            let mut arr = Box::new([0u16; 4096]);
            for (idx, slot) in arr.iter_mut().enumerate() {
                let long_idx = idx / per_long;
                let bit_off = (idx % per_long) * bits;
                let word = longs
                    .get(long_idx)
                    .copied()
                    .ok_or(AnvilDecodeError::ForeignOrCorrupt)? as u64;
                let pal_idx = ((word >> bit_off) & mask) as usize;
                *slot = *palette
                    .get(pal_idx)
                    .ok_or(AnvilDecodeError::ForeignOrCorrupt)?;
            }
            sections[sec_pos as usize] = ChunkSection::Blocks(arr);
        }

        if !unmapped_properties.is_empty() {
            tracing::warn!(
                count = unmapped_properties.len(),
                first = %unmapped_properties[0],
                "Anvil import dropped unmapped block-state properties (reported, not silent)"
            );
        }
        // Stored light is trusted only when the chunk is marked lit and full:
        // `isLightOn` must be true and `Status` must be `minecraft:full`.
        // Anything else (unset/0 marker, partial status) means the arrays are
        // placeholders or stale, so the chunk is relit on first load and saved
        // lit afterwards. A lit full chunk keeps its stored light untouched.
        let light_is_trustworthy =
            light_on == Some(true) && status.as_deref() == Some("minecraft:full");
        let vanilla_light = if has_vanilla_light && light_is_trustworthy {
            Some(Box::new(VanillaChunkLight {
                sky_sections: vanilla_sky,
                block_sections: vanilla_block,
            }))
        } else {
            None
        };

        Ok(VanillaImportChunk {
            column: Self {
                sections,
                block_entities: block_entities.clone(),
                block_ticks,
                vanilla_light,
                biomes,
                structure_starts,
                structure_references,
                entities,
                dirty: false,
                revision: 0,
            },
            data_version,
            block_entities,
            section_biomes,
            unmapped_properties,
            heightmaps,
            status,
        })
    }

    /// Exports this [`ChunkColumn`] into standard vanilla Anvil Named-NBT bytes using `provider`,
    /// preserving all unknown root and section fields from `template_raw_nbt` when supplied.
    #[allow(dead_code)]
    pub fn export_to_vanilla_nbt_with(
        &self,
        template_raw_nbt: Option<&[u8]>,
        chunk_x: i32,
        chunk_z: i32,
        provider: &dyn rad_core::registry_provider::RegistryProvider,
    ) -> std::result::Result<Vec<u8>, AnvilDecodeError> {
        self.export_to_vanilla_nbt_window_with(
            template_raw_nbt,
            chunk_x,
            chunk_z,
            provider,
            0..OVERWORLD_SECTIONS,
            None,
        )
    }

    /// Like [`Self::export_to_vanilla_nbt_with`] but restricted to the
    /// section window of `dim` (Nether/End: container sections `4..20`,
    /// `yPos = 0`), matching how vanilla lays out dimension chunks.
    /// Production saving goes through
    /// [`Self::export_to_vanilla_storage_bytes_for_dimension_with_light`]
    /// (world/mod.rs threads the dimension and stored light through it).
    #[allow(dead_code)]
    pub fn export_to_vanilla_nbt_for_dimension(
        &self,
        template_raw_nbt: Option<&[u8]>,
        chunk_x: i32,
        chunk_z: i32,
        provider: &dyn rad_core::registry_provider::RegistryProvider,
        dim: DimensionId,
    ) -> std::result::Result<Vec<u8>, AnvilDecodeError> {
        self.export_to_vanilla_nbt_window_with(
            template_raw_nbt,
            chunk_x,
            chunk_z,
            provider,
            Self::section_range_for(dim.min_y(), dim.height()),
            None,
        )
    }

    #[allow(dead_code)]
    fn export_to_vanilla_nbt_window_with(
        &self,
        template_raw_nbt: Option<&[u8]>,
        chunk_x: i32,
        chunk_z: i32,
        provider: &dyn rad_core::registry_provider::RegistryProvider,
        section_range: std::ops::Range<usize>,
        light_override: Option<&VanillaChunkLight>,
    ) -> std::result::Result<Vec<u8>, AnvilDecodeError> {
        use rad_core::nbt::{NbtTag, decode_named_nbt, encode_named_nbt};
        use std::collections::BTreeMap;

        let (root_name, mut root) = if let Some(raw) = template_raw_nbt {
            let mut cursor = raw;
            match decode_named_nbt(&mut cursor) {
                Ok((name, NbtTag::Compound(map))) => (name, map),
                _ => return Err(AnvilDecodeError::ForeignOrCorrupt),
            }
        } else {
            let mut map = BTreeMap::new();
            map.insert("DataVersion".to_owned(), NbtTag::Int(5023));
            map.insert("xPos".to_owned(), NbtTag::Int(chunk_x));
            map.insert(
                "yPos".to_owned(),
                NbtTag::Int(section_range.start as i32 - 4),
            );
            map.insert("zPos".to_owned(), NbtTag::Int(chunk_z));
            map.insert("LastUpdate".to_owned(), NbtTag::Long(0));
            map.insert("InhabitedTime".to_owned(), NbtTag::Long(0));
            map.insert(
                "Status".to_owned(),
                NbtTag::String("minecraft:full".to_owned()),
            );
            (String::new(), map)
        };

        let existing_sections = match root.remove("sections") {
            Some(NbtTag::List(list)) => list,
            _ => Vec::new(),
        };
        let mut by_y: BTreeMap<i8, BTreeMap<String, NbtTag>> = BTreeMap::new();
        for tag in existing_sections {
            if let NbtTag::Compound(sec) = tag
                && let Some(NbtTag::Byte(y_idx)) = sec.get("Y")
            {
                by_y.insert(*y_idx, sec);
            }
        }

        // Light sources, in priority order: `light_override` (the live
        // `ChunkLightStorage` threaded from `WorldState`'s save path),
        // then `ChunkColumn::vanilla_light` (preserved on import,
        // cleared on any block edit by `set_block`), then template
        // section arrays.
        // Stored light wins over the column-preserved arrays: the
        // production save path (world/mod.rs) passes the live
        // `ChunkLightStorage::to_vanilla()` here; other callers fall
        // back to `vanilla_light`/template arrays below.
        let stored_light = light_override.or(self.vanilla_light.as_deref());
        let mut light_valid = stored_light.is_some();

        let mut out_sections = Vec::new();
        for sec_idx in section_range.clone() {
            let Some(section) = self.sections.get(sec_idx) else {
                continue;
            };
            let y_idx = (sec_idx as i32 - 4) as i8;
            let has_existing = by_y.contains_key(&y_idx);
            let is_empty_air = matches!(section, ChunkSection::Uniform(0));
            let stored_nonzero = stored_light.is_some_and(|vl| {
                vl.sky_sections
                    .get(sec_idx + 1)
                    .is_some_and(|arr| arr.iter().any(|&b| b != 0))
                    || vl
                        .block_sections
                        .get(sec_idx + 1)
                        .is_some_and(|arr| arr.iter().any(|&b| b != 0))
            });
            if !has_existing && is_empty_air && !stored_nonzero {
                continue;
            }
            let bs = region::encode_section_block_states_with(section, provider)?;
            let mut sec_map = by_y.remove(&y_idx).unwrap_or_default();
            sec_map.insert("Y".to_owned(), NbtTag::Byte(y_idx));
            sec_map.insert("block_states".to_owned(), NbtTag::Compound(bs));
            // Write biome palette and data array for this section.
            if let Some(section_biomes) = self.biomes.get(sec_idx) {
                let mut palette_map: BTreeMap<u16, u64> = BTreeMap::new();
                let mut palette_list = Vec::new();
                let mut data_indices = Vec::with_capacity(BIOME_CELLS);
                for &id in &section_biomes.0 {
                    let idx = if let Some(&existing) = palette_map.get(&id) {
                        existing
                    } else {
                        let next = palette_list.len() as u64;
                        palette_map.insert(id, next);
                        palette_list.push(id);
                        next
                    };
                    data_indices.push(idx);
                }
                let mut biomes_map = BTreeMap::new();
                biomes_map.insert(
                    "palette".to_owned(),
                    NbtTag::List(
                        palette_list
                            .iter()
                            .map(|&id| {
                                provider
                                    .biome_name_by_id(id as i32)
                                    .map(NbtTag::String)
                                    .unwrap_or(NbtTag::String("minecraft:plains".to_owned()))
                            })
                            .collect(),
                    ),
                );
                if palette_list.len() > 1 {
                    // Encode data array as LongArray (protocol 777 uses long array for biomes).
                    let bits = ((palette_list.len() - 1).ilog2() as usize + 1).max(1);
                    let entries_per_long = 64 / bits;
                    let long_count = BIOME_CELLS.div_ceil(entries_per_long);
                    let mut longs = Vec::with_capacity(long_count);
                    for l in 0..long_count {
                        let mut word: u64 = 0;
                        for j in 0..entries_per_long {
                            let cell = l * entries_per_long + j;
                            if cell < BIOME_CELLS {
                                word |= data_indices[cell] << (j * bits);
                            }
                        }
                        longs.push(word as i64);
                    }
                    biomes_map.insert("data".to_owned(), NbtTag::LongArray(longs));
                }
                sec_map.insert("biomes".to_owned(), NbtTag::Compound(biomes_map));
            } else if !sec_map.contains_key("biomes") {
                let mut biomes = BTreeMap::new();
                biomes.insert(
                    "palette".to_owned(),
                    NbtTag::List(vec![NbtTag::String("minecraft:plains".to_owned())]),
                );
                sec_map.insert("biomes".to_owned(), NbtTag::Compound(biomes));
            }
            // SkyLight/BlockLight: stored light when present, else keep a
            // valid template array (marked stale via `isLightOn` below),
            // else zero placeholder arrays so the section is vanilla-shaped
            // and relit on load instead of trusted as-is.
            let stored_sky = stored_light.and_then(|vl| vl.sky_sections.get(sec_idx + 1));
            let stored_block = stored_light.and_then(|vl| vl.block_sections.get(sec_idx + 1));
            if let (Some(sky), Some(block)) = (stored_sky, stored_block) {
                sec_map.insert(
                    "SkyLight".to_owned(),
                    NbtTag::ByteArray(sky.iter().map(|&b| b as i8).collect()),
                );
                sec_map.insert(
                    "BlockLight".to_owned(),
                    NbtTag::ByteArray(block.iter().map(|&b| b as i8).collect()),
                );
            } else {
                light_valid = false;
                if !matches!(
                    sec_map.get("SkyLight"),
                    Some(NbtTag::ByteArray(arr)) if arr.len() == 2048
                ) {
                    sec_map.insert("SkyLight".to_owned(), NbtTag::ByteArray(vec![0i8; 2048]));
                }
                if !matches!(
                    sec_map.get("BlockLight"),
                    Some(NbtTag::ByteArray(arr)) if arr.len() == 2048
                ) {
                    sec_map.insert("BlockLight".to_owned(), NbtTag::ByteArray(vec![0i8; 2048]));
                }
            }
            out_sections.push(NbtTag::Compound(sec_map));
        }

        // Preserve any out-of-range sections from the original template untouched.
        for (_, extra_sec) in by_y {
            out_sections.push(NbtTag::Compound(extra_sec));
        }

        // Heightmaps: always recompute MOTION_BLOCKING for the written
        // window (other template heightmap types are preserved untouched).
        let dim_min_y = MIN_WORLD_Y + section_range.start as i32 * 16;
        let dim_max_y = MIN_WORLD_Y + section_range.end as i32 * 16;
        let mut heightmaps = match root.remove("Heightmaps") {
            Some(NbtTag::Compound(map)) => map,
            _ => BTreeMap::new(),
        };
        heightmaps.insert(
            "MOTION_BLOCKING".to_owned(),
            NbtTag::LongArray(self.packed_motion_blocking_heightmap_for(dim_min_y, dim_max_y)),
        );
        root.insert("Heightmaps".to_owned(), NbtTag::Compound(heightmaps));
        root.insert(
            "isLightOn".to_owned(),
            NbtTag::Byte(if light_valid { 1 } else { 0 }),
        );

        root.insert("sections".to_owned(), NbtTag::List(out_sections));
        if !self.block_entities.is_empty() {
            root.insert(
                "block_entities".to_owned(),
                NbtTag::List(
                    self.block_entities
                        .iter()
                        .cloned()
                        .map(NbtTag::Compound)
                        .collect(),
                ),
            );
        } else if template_raw_nbt.is_none() {
            root.remove("block_entities");
        }
        if !self.block_ticks.is_empty() {
            root.insert(
                "block_ticks".to_owned(),
                NbtTag::List(
                    self.block_ticks
                        .iter()
                        .cloned()
                        .map(NbtTag::Compound)
                        .collect(),
                ),
            );
        } else if template_raw_nbt.is_none() {
            root.remove("block_ticks");
        }
        // Structure starts/references: merge into any template `structures`
        // compound so unknown ids and unknown per-start fields survive. When
        // the column carries nothing, the template compound is left exactly
        // as-is (pass-through), and a fresh column writes no tag at all.
        if !self.structure_starts.is_empty() || !self.structure_references.is_empty() {
            let mut structures_tag = match root.remove("structures") {
                Some(NbtTag::Compound(map)) => map,
                _ => BTreeMap::new(),
            };
            if !self.structure_starts.is_empty() {
                let mut starts = match structures_tag.remove("starts") {
                    Some(NbtTag::Compound(map)) => map,
                    _ => BTreeMap::new(),
                };
                for start in &self.structure_starts {
                    starts.insert(start.kind_id.clone(), start.to_nbt());
                }
                structures_tag.insert("starts".to_owned(), NbtTag::Compound(starts));
            }
            if !self.structure_references.is_empty() {
                let mut references = match structures_tag.remove("References") {
                    Some(NbtTag::Compound(map)) => map,
                    _ => BTreeMap::new(),
                };
                if let NbtTag::Compound(encoded) =
                    structure_data::structure_references_to_nbt(&self.structure_references)
                {
                    for (kind_id, value) in encoded {
                        references.insert(kind_id, value);
                    }
                }
                structures_tag.insert("References".to_owned(), NbtTag::Compound(references));
            }
            root.insert("structures".to_owned(), NbtTag::Compound(structures_tag));
        }
        // Generation entities: the root `Entities` list (see
        // `ChunkColumn::entities`). Empty columns preserve a template list.
        if !self.entities.is_empty() {
            root.insert(
                "Entities".to_owned(),
                structure_data::template_entities_to_nbt(&self.entities),
            );
        } else if template_raw_nbt.is_none() {
            root.remove("Entities");
        }

        let mut out = BytesMut::new();
        encode_named_nbt(&root_name, &NbtTag::Compound(root), &mut out)
            .map_err(|_| AnvilDecodeError::ForeignOrCorrupt)?;
        Ok(out.to_vec())
    }

    /// Exports this [`ChunkColumn`] as a zlib-compressed vanilla Anvil `.mca` payload using `provider`.
    #[allow(dead_code)]
    pub fn export_to_vanilla_storage_bytes_with(
        &self,
        template_raw_nbt: Option<&[u8]>,
        chunk_x: i32,
        chunk_z: i32,
        provider: &dyn rad_core::registry_provider::RegistryProvider,
    ) -> std::result::Result<Vec<u8>, AnvilDecodeError> {
        let raw_nbt =
            self.export_to_vanilla_nbt_with(template_raw_nbt, chunk_x, chunk_z, provider)?;
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&raw_nbt)
            .map_err(|_| AnvilDecodeError::ForeignOrCorrupt)?;
        enc.finish().map_err(|_| AnvilDecodeError::ForeignOrCorrupt)
    }

    /// Dimension-window variant of [`Self::export_to_vanilla_storage_bytes_with`].
    #[allow(dead_code)]
    pub fn export_to_vanilla_storage_bytes_for_dimension(
        &self,
        template_raw_nbt: Option<&[u8]>,
        chunk_x: i32,
        chunk_z: i32,
        provider: &dyn rad_core::registry_provider::RegistryProvider,
        dim: DimensionId,
    ) -> std::result::Result<Vec<u8>, AnvilDecodeError> {
        let raw_nbt = self.export_to_vanilla_nbt_for_dimension(
            template_raw_nbt,
            chunk_x,
            chunk_z,
            provider,
            dim,
        )?;
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&raw_nbt)
            .map_err(|_| AnvilDecodeError::ForeignOrCorrupt)?;
        enc.finish().map_err(|_| AnvilDecodeError::ForeignOrCorrupt)
    }

    /// Production-save entry point: dimension window plus an explicit
    /// light override (the live stored light from `WorldState`, already
    /// converted via `ChunkLightStorage::to_vanilla`). `None` light
    /// falls back to the column/template behaviour of
    /// [`Self::export_to_vanilla_storage_bytes_for_dimension`].
    #[allow(dead_code)]
    pub fn export_to_vanilla_storage_bytes_for_dimension_with_light(
        &self,
        template_raw_nbt: Option<&[u8]>,
        chunk_x: i32,
        chunk_z: i32,
        provider: &dyn rad_core::registry_provider::RegistryProvider,
        dim: DimensionId,
        light: Option<&VanillaChunkLight>,
    ) -> std::result::Result<Vec<u8>, AnvilDecodeError> {
        let raw_nbt = self.export_to_vanilla_nbt_window_with(
            template_raw_nbt,
            chunk_x,
            chunk_z,
            provider,
            Self::section_range_for(dim.min_y(), dim.height()),
            light,
        )?;
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&raw_nbt)
            .map_err(|_| AnvilDecodeError::ForeignOrCorrupt)?;
        enc.finish().map_err(|_| AnvilDecodeError::ForeignOrCorrupt)
    }
}

#[cfg(test)]
mod biome_tests {
    use super::*;

    fn read_varint(buf: &[u8], offset: &mut usize) -> i32 {
        let mut value = 0i32;
        let mut shift = 0;
        loop {
            let byte = buf[*offset];
            *offset += 1;
            value |= i32::from(byte & 0x7F) << shift;
            if byte & 0x80 == 0 {
                return value;
            }
            shift += 7;
        }
    }

    fn read_u64(buf: &[u8], offset: &mut usize) -> u64 {
        let bytes: [u8; 8] = buf[*offset..*offset + 8].try_into().unwrap();
        *offset += 8;
        u64::from_be_bytes(bytes)
    }

    fn decode_biome_container(bytes: &[u8]) -> Vec<u16> {
        let mut offset = 0usize;
        let bits = bytes[offset];
        offset += 1;
        let mut palette = Vec::new();
        if bits == 0 {
            palette.push(u16::try_from(read_varint(bytes, &mut offset)).unwrap());
            return vec![palette[0]; BIOME_CELLS];
        }
        if bits <= 3 {
            let len = usize::try_from(read_varint(bytes, &mut offset)).unwrap();
            for _ in 0..len {
                palette.push(u16::try_from(read_varint(bytes, &mut offset)).unwrap());
            }
        }
        let entries_per_long = 64 / usize::from(bits);
        let long_count = BIOME_CELLS.div_ceil(entries_per_long);
        let words: Vec<u64> = (0..long_count)
            .map(|_| read_u64(bytes, &mut offset))
            .collect();
        assert_eq!(offset, bytes.len(), "container fully consumed");
        let mask = (1u64 << bits) - 1;
        (0..BIOME_CELLS)
            .map(|cell| {
                let word = words[cell / entries_per_long];
                let shift = (cell % entries_per_long) as u32 * u32::from(bits);
                let raw = ((word >> shift) & mask) as u16;
                if palette.is_empty() {
                    raw
                } else {
                    palette[usize::from(raw)]
                }
            })
            .collect()
    }

    #[test]
    fn biome_container_roundtrips_single_indirect_and_direct_palettes() {
        let uniform = SectionBiomes::uniform(39);
        let mut out = BytesMut::new();
        encode_biome_container(&uniform, &mut out, 64);
        assert_eq!(out[0], 0);
        assert_eq!(decode_biome_container(&out), uniform.0.to_vec());

        let mut few = SectionBiomes::uniform(1);
        few.set(0, 0, 0, 2);
        few.set(3, 3, 3, 3);
        let mut out = BytesMut::new();
        encode_biome_container(&few, &mut out, 64);
        assert_eq!(out[0], 2);
        assert_eq!(decode_biome_container(&out), few.0.to_vec());

        let mut many = SectionBiomes::uniform(0);
        for (cell, id) in many.0.iter_mut().enumerate() {
            *id = u16::try_from(cell % 20).unwrap();
        }
        let mut out = BytesMut::new();
        encode_biome_container(&many, &mut out, 64);
        assert!(out[0] >= 4);
        assert_eq!(decode_biome_container(&out), many.0.to_vec());
    }

    #[test]
    fn rad1_storage_roundtrips_biomes() {
        let provider = crate::world_core::test_support::synthetic_26_3_test_provider();
        let mut column = ChunkColumn::flat();
        column.set_biome_column(3, 4, 7);
        let compressed = column.encode_storage_bytes().unwrap();
        let decoded =
            ChunkColumn::decode_storage_bytes_checked_with(&compressed, &provider).unwrap();
        assert_eq!(decoded.get_biome(3, 64, 4), 7);
        assert_eq!(decoded.get_biome(4, 64, 4), 0);
        assert_eq!(decoded.get_block(3, 64, 4), column.get_block(3, 64, 4));

        // Legacy RAD1 payloads without biome data still decode as plains.
        let mut legacy = ChunkColumn::flat();
        legacy.set_biome_column(3, 4, 0);
        let compressed = legacy.encode_storage_bytes().unwrap();
        let decoded =
            ChunkColumn::decode_storage_bytes_checked_with(&compressed, &provider).unwrap();
        assert_eq!(decoded.get_biome(3, 64, 4), 0);
    }

    #[test]
    fn chunk_biomes_survive_checkpoint_roundtrip_and_legacy_input() {
        let mut column = ChunkColumn::flat();
        column.set_biome_column(3, 4, 7);
        assert_eq!(column.get_biome(3, 64, 4), 7);
        assert_eq!(column.get_biome(4, 64, 4), 0);

        let mut bytes = Vec::new();
        column.encode_raw_checkpoint(&mut bytes);
        let decoded = ChunkColumn::decode_raw_checkpoint(&bytes).unwrap();
        assert_eq!(decoded.get_biome(3, 64, 4), 7);

        // Checkpoints written before biome storage still decode.
        let legacy_len = bytes.len() - column.sections.len() * BIOME_CELLS * 2;
        let legacy = ChunkColumn::decode_raw_checkpoint(&bytes[..legacy_len]).unwrap();
        assert_eq!(legacy.get_biome(3, 64, 4), 0);
    }

    fn mask_u32(bytes: &[u8]) -> u32 {
        u32::from_le_bytes(bytes.try_into().expect("4-byte light mask"))
    }

    #[test]
    fn dimension_window_slices_sections_light_and_heightmap() {
        assert_eq!(ChunkColumn::section_range_for(-64, 384), 0..24);
        assert_eq!(ChunkColumn::section_range_for(0, 256), 4..20);

        let provider = crate::world_core::test_support::synthetic_26_3_test_provider();
        let tables = LightTables::from_provider(&provider);
        // Boundary-distinct column: solid container section 3 (below the
        // 4..20 window), air elsewhere, plus marker blocks that pin the
        // heightmap in/out of the window and the light slice offset. A
        // slice shifted by one section moves the dark below-window
        // section to a different output light index and changes the
        // exact masks / marker nibbles asserted below.
        let mut column = ChunkColumn::from_sections(
            (0..OVERWORLD_SECTIONS)
                .map(|idx| ChunkSection::Uniform(if idx == 3 { 1 } else { 0 }))
                .collect(),
        );
        assert!(column.set_block(0, 255, 0, 1)); // top of window, column 0
        assert!(column.set_block(1, 10, 1, 1)); // inside window, column 17
        assert!(column.set_block(2, -1, 2, 1)); // below window, column 34
        assert!(column.set_block(3, 256, 3, 1)); // above window, column 51

        let full = column.to_packet_with_tables_and_neighbors(0, 0, &tables, [None; 4]);
        assert_eq!(
            mask_u32(&full.sky_light_mask) | mask_u32(&full.empty_sky_light_mask),
            (1u32 << 26) - 1
        );

        let dim = column.to_packet_with_tables_and_neighbors_dim(
            0,
            0,
            &tables,
            [None; 4],
            ChunkColumn::section_range_for(0, 256),
        );
        // 16 window sections + below/above = 18 light sections. Output
        // section 0 is container 3 (solid, skylight-dark, hence empty);
        // output sections 1..=17 (container 4..20) carry sky.
        assert_eq!(mask_u32(&dim.sky_light_mask), 0x3_FFFE);
        assert_eq!(mask_u32(&dim.empty_sky_light_mask), 0x1);
        // Marker bytes pin the slice offset: first sky array is
        // container 4 (marker block at local (0,0,0) darkens byte 0
        // below the all-15s air value) and last is container 20 (marker
        // at local (3,0,3) darkens byte 25). A slice shifted either way
        // would put an all-air section at one of these ends (0xFF).
        assert_eq!(dim.sky_lights.len(), 17);
        assert_ne!(dim.sky_lights[0][0], 0xFF);
        assert_ne!(dim.sky_lights[16][25], 0xFF);
        assert_eq!(mask_u32(&dim.block_light_mask), 0);
        assert_eq!(mask_u32(&dim.empty_block_light_mask), (1u32 << 18) - 1);
        assert!(dim.data.len() < full.data.len());

        // Heightmap is window-relative (min_y = 0) and ignores blocks
        // outside 0..256: column 0 tops at 255 -> 256, column 17 at
        // y=10 -> 11, columns 34/51 (outside-only blocks) -> 0.
        let height_at = |pkt: &LevelChunkWithLight, x: usize, z: usize| -> i64 {
            let col = z * 16 + x;
            let word = pkt.heightmaps[0].data[col / 7] as u64;
            ((word >> ((col % 7) * 9)) & 0x1FF) as i64
        };
        assert_eq!(height_at(&dim, 0, 0), 256);
        assert_eq!(height_at(&dim, 1, 1), 11);
        assert_eq!(height_at(&dim, 2, 2), 0);
        assert_eq!(height_at(&dim, 3, 3), 0);
        // Full-range encoding keeps the container base (-64): 255 -> 320,
        // and sees the above-window marker (256 -> 321) the dim scan hid.
        assert_eq!(height_at(&full, 0, 0), 320);
        assert_eq!(height_at(&full, 3, 3), 321);

        // Edge windows at both container ends stay in bounds and emit
        // window+2 light sections.
        for window in [0..4usize, 20..24usize] {
            let pkt = column.to_packet_with_tables_and_neighbors_dim(
                0,
                0,
                &tables,
                [None; 4],
                window.clone(),
            );
            let count = (window.end - window.start + 2) as u32;
            assert_eq!(
                mask_u32(&pkt.sky_light_mask) | mask_u32(&pkt.empty_sky_light_mask),
                (1u32 << count) - 1
            );
        }
    }
}

#[cfg(test)]
mod packet_cache_tests {
    use super::*;

    const TABLES_ID: usize = 0xCA11;

    fn tables() -> LightTables {
        let provider = crate::world_core::test_support::synthetic_26_3_test_provider();
        LightTables::from_provider(&provider)
    }

    fn direct_framed(
        column: &ChunkColumn,
        cx: i32,
        cz: i32,
        tables: &LightTables,
        neighbors: [Option<&ChunkColumn>; 4],
        range: std::ops::Range<usize>,
    ) -> Bytes {
        let pkt = column.to_packet_with_tables_and_neighbors_dim(cx, cz, tables, neighbors, range);
        let mut out = BytesMut::new();
        rad_core::codec::encode_packet(&pkt, &mut out).expect("packet encodes");
        out.freeze()
    }

    /// Mirrors the streamer encode path: cache lookup first, full encode
    /// plus insert on a miss. Returns the framed bytes and whether the
    /// entry was already cached.
    fn cached_framed(
        cache: &ChunkPacketCache,
        column: &ChunkColumn,
        cx: i32,
        cz: i32,
        tables: &LightTables,
        neighbors: [Option<&ChunkColumn>; 4],
        range: std::ops::Range<usize>,
    ) -> (Bytes, bool) {
        cached_framed_dim(
            cache,
            DimensionId::Overworld,
            column,
            cx,
            cz,
            tables,
            neighbors,
            range,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn cached_framed_dim(
        cache: &ChunkPacketCache,
        dim: DimensionId,
        column: &ChunkColumn,
        cx: i32,
        cz: i32,
        tables: &LightTables,
        neighbors: [Option<&ChunkColumn>; 4],
        range: std::ops::Range<usize>,
    ) -> (Bytes, bool) {
        let key = column.packet_cache_key(dim, cx, cz, TABLES_ID, neighbors, &range);
        if let Some(hit) = cache.get(&key) {
            return (hit, true);
        }
        let bytes = direct_framed(column, cx, cz, tables, neighbors, range);
        cache.insert(key, bytes.clone());
        (bytes, false)
    }

    fn vanilla_light_with_sky_border() -> VanillaChunkLight {
        let mut sky = vec![[0u8; 2048]; OVERWORLD_SECTIONS + 2];
        // West border (x = 15) fully lit in container section 19
        // (internal light section 20), every local y and z.
        for ly in 0..16usize {
            for z in 0..16usize {
                set_nibble(&mut sky[20], 15, ly, z, 15);
            }
        }
        VanillaChunkLight {
            sky_sections: sky,
            block_sections: vec![[0u8; 2048]; OVERWORLD_SECTIONS + 2],
        }
    }

    #[test]
    fn cache_hit_is_byte_identical_to_direct_encode() {
        let tables = tables();
        let cache = ChunkPacketCache::new();
        let mut column = ChunkColumn::flat();
        assert!(column.set_block(8, 64, 8, 1));
        assert!(column.set_block(0, 100, 0, 1));
        column.set_biome_column(3, 4, 7);
        let range = 0..OVERWORLD_SECTIONS;

        let (first, hit) = cached_framed(&cache, &column, 2, -3, &tables, [None; 4], range.clone());
        assert!(!hit);
        let (second, hit) =
            cached_framed(&cache, &column, 2, -3, &tables, [None; 4], range.clone());
        assert!(hit, "second encode of the same column must reuse the cache");
        assert_eq!(first, second);
        assert_eq!(
            second,
            direct_framed(&column, 2, -3, &tables, [None; 4], range),
            "cached bytes must be identical to a fresh uncached encode"
        );
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn block_mutation_bumps_revision_and_misses_cache() {
        let tables = tables();
        let cache = ChunkPacketCache::new();
        let mut column = ChunkColumn::flat();
        let range = 0..OVERWORLD_SECTIONS;

        let (before, _) = cached_framed(&cache, &column, 0, 0, &tables, [None; 4], range.clone());
        assert!(column.set_block(5, 64, 5, 1), "set_block bumps revision");
        let (after, hit) = cached_framed(&cache, &column, 0, 0, &tables, [None; 4], range.clone());
        assert!(!hit, "revision bump must miss the stale entry");
        assert_ne!(before, after);
        assert_eq!(
            after,
            direct_framed(&column, 0, 0, &tables, [None; 4], range),
            "post-mutation cached bytes must equal a fresh encode"
        );
    }

    #[test]
    fn dirty_toggle_with_vanilla_light_misses_cache() {
        // Saving clears `dirty` without bumping `revision`; with preserved
        // light present that alone switches the encoder between the
        // vanilla fast path and recomputation, so the key must change.
        let tables = tables();
        let cache = ChunkPacketCache::new();
        let mut column = ChunkColumn::flat();
        let mut sky = vec![[0u8; 2048]; OVERWORLD_SECTIONS + 2];
        sky[OVERWORLD_SECTIONS + 1].fill(0xFF);
        column.vanilla_light = Some(Box::new(VanillaChunkLight {
            sky_sections: sky,
            block_sections: vec![[0u8; 2048]; OVERWORLD_SECTIONS + 2],
        }));
        let range = 0..OVERWORLD_SECTIONS;

        let (clean, _) = cached_framed(&cache, &column, 0, 0, &tables, [None; 4], range.clone());
        column.dirty = true;
        let (dirty, hit) = cached_framed(&cache, &column, 0, 0, &tables, [None; 4], range.clone());
        assert!(!hit, "dirty toggle must not hit the clean fast-path entry");
        assert_ne!(clean, dirty);
        assert_eq!(
            dirty,
            direct_framed(&column, 0, 0, &tables, [None; 4], range),
            "dirty encode must match a fresh recomputed encode"
        );
    }

    #[test]
    fn neighbor_vanilla_light_change_misses_and_matches_direct() {
        let tables = tables();
        let cache = ChunkPacketCache::new();
        // Air column with a solid canopy in container section 20: the
        // pocket in section 19 is dark from the vertical pass, so only
        // border seeding from the west neighbour can light it.
        let column = ChunkColumn::from_sections(
            (0..OVERWORLD_SECTIONS)
                .map(|idx| ChunkSection::Uniform(if idx == 20 { 1 } else { 0 }))
                .collect(),
        );
        let mut west = ChunkColumn::flat();
        let range = 0..OVERWORLD_SECTIONS;

        let (without, _) = cached_framed(
            &cache,
            &column,
            0,
            0,
            &tables,
            [Some(&west), None, None, None],
            range.clone(),
        );
        west.vanilla_light = Some(Box::new(vanilla_light_with_sky_border()));
        let (with, hit) = cached_framed(
            &cache,
            &column,
            0,
            0,
            &tables,
            [Some(&west), None, None, None],
            range.clone(),
        );
        assert!(!hit, "neighbour light change must miss the stale entry");
        assert_ne!(
            without, with,
            "border seeding from the neighbour light must change the packet"
        );
        assert_eq!(
            with,
            direct_framed(
                &column,
                0,
                0,
                &tables,
                [Some(&west), None, None, None],
                range
            ),
            "cached bytes after neighbour change must equal a fresh encode"
        );
    }

    #[test]
    fn dimension_window_cached_separately_and_identically() {
        let tables = tables();
        let cache = ChunkPacketCache::new();
        let mut column = ChunkColumn::from_sections(
            (0..OVERWORLD_SECTIONS)
                .map(|idx| ChunkSection::Uniform(if idx == 3 { 1 } else { 0 }))
                .collect(),
        );
        assert!(column.set_block(0, 255, 0, 1));
        assert!(column.set_block(1, 10, 1, 1));

        let window = ChunkColumn::section_range_for(0, 256);
        assert_eq!(window, 4..20);
        let (first, hit) = cached_framed(&cache, &column, 1, 1, &tables, [None; 4], window.clone());
        assert!(!hit);
        let (second, hit) =
            cached_framed(&cache, &column, 1, 1, &tables, [None; 4], window.clone());
        assert!(hit);
        assert_eq!(first, second);
        assert_eq!(
            second,
            direct_framed(&column, 1, 1, &tables, [None; 4], window),
            "windowed cached bytes must equal a fresh windowed encode"
        );

        let full_range = 0..OVERWORLD_SECTIONS;
        let (full, hit) = cached_framed(
            &cache,
            &column,
            1,
            1,
            &tables,
            [None; 4],
            full_range.clone(),
        );
        assert!(!hit, "full-range key must not collide with the window key");
        assert_ne!(first, full);
        assert_eq!(
            full,
            direct_framed(&column, 1, 1, &tables, [None; 4], full_range)
        );
    }

    #[test]
    fn nether_and_end_same_coordinates_and_window_do_not_alias() {
        // Plan item A2 bug 1: Nether and End both use the `4..20` section
        // window, so without the dimension in the key their packets at the
        // same `(cx, cz)` would collide and one dimension's packet could
        // be served for the other's column.
        let tables = tables();
        let cache = ChunkPacketCache::new();
        let mut column = ChunkColumn::flat();
        assert!(column.set_block(8, 100, 8, 1));
        let window = ChunkColumn::section_range_for(
            DimensionId::Nether.min_y(),
            DimensionId::Nether.height(),
        );
        assert_eq!(window, 4..20);
        assert_eq!(
            window,
            ChunkColumn::section_range_for(DimensionId::End.min_y(), DimensionId::End.height())
        );

        let nether_key =
            column.packet_cache_key(DimensionId::Nether, 1, 1, TABLES_ID, [None; 4], &window);
        let end_key =
            column.packet_cache_key(DimensionId::End, 1, 1, TABLES_ID, [None; 4], &window);
        assert_ne!(nether_key, end_key, "dimension must separate the keys");

        let (nether, hit) = cached_framed_dim(
            &cache,
            DimensionId::Nether,
            &column,
            1,
            1,
            &tables,
            [None; 4],
            window.clone(),
        );
        assert!(!hit);
        let (end, hit) = cached_framed_dim(
            &cache,
            DimensionId::End,
            &column,
            1,
            1,
            &tables,
            [None; 4],
            window.clone(),
        );
        assert!(!hit, "End encode must miss the Nether entry, not alias it");
        // Identical column content and window produce identical bytes;
        // the entries must nevertheless be kept separate.
        assert_eq!(nether, end);
        assert_eq!(cache.len(), 2, "one entry per dimension");

        let (nether2, hit) = cached_framed_dim(
            &cache,
            DimensionId::Nether,
            &column,
            1,
            1,
            &tables,
            [None; 4],
            window.clone(),
        );
        assert!(hit, "second Nether encode reuses the Nether entry");
        let (end2, hit) = cached_framed_dim(
            &cache,
            DimensionId::End,
            &column,
            1,
            1,
            &tables,
            [None; 4],
            window,
        );
        assert!(hit, "second End encode reuses the End entry");
        assert_eq!(nether2, nether);
        assert_eq!(end2, end);
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn remove_chunk_drops_only_matching_dimension_and_coord() {
        // Plan item A2 bug 2 (cache-level half): eviction invalidation
        // must drop exactly the evicted coordinate's entries — across
        // windows/tables — and leave other dimensions/coordinates alone.
        let cache = ChunkPacketCache::new();
        let column = ChunkColumn::flat();
        let full = 0..OVERWORLD_SECTIONS;
        let nether =
            column.packet_cache_key(DimensionId::Nether, 2, 3, TABLES_ID, [None; 4], &full);
        let end = column.packet_cache_key(DimensionId::End, 2, 3, TABLES_ID, [None; 4], &full);
        let other_coord =
            column.packet_cache_key(DimensionId::Nether, 9, 3, TABLES_ID, [None; 4], &full);
        cache.insert(nether.clone(), Bytes::from_static(b"nether"));
        cache.insert(end.clone(), Bytes::from_static(b"end"));
        cache.insert(other_coord.clone(), Bytes::from_static(b"other"));
        assert_eq!(cache.len(), 3);

        assert_eq!(cache.remove_chunk(DimensionId::Nether, 2, 3), 1);
        assert!(cache.get(&nether).is_none(), "evicted coord entry gone");
        assert!(cache.get(&end).is_some(), "other dimension untouched");
        assert!(cache.get(&other_coord).is_some(), "other coord untouched");
        assert_eq!(cache.remove_chunk(DimensionId::Nether, 2, 3), 0);
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn cache_evicts_half_past_entry_bound() {
        let cache = ChunkPacketCache::new();
        let column = ChunkColumn::flat();
        for cx in 0..(CHUNK_PACKET_CACHE_CAPACITY as i32 + 16) {
            let key = column.packet_cache_key(
                DimensionId::Overworld,
                cx,
                0,
                TABLES_ID,
                [None; 4],
                &(0..OVERWORLD_SECTIONS),
            );
            cache.insert(key, Bytes::from_static(b"x"));
        }
        assert!(
            cache.len() <= CHUNK_PACKET_CACHE_CAPACITY,
            "cache must stay within its entry bound, got {}",
            cache.len()
        );
        assert!(cache.len() < CHUNK_PACKET_CACHE_CAPACITY + 16);
    }

    #[test]
    fn cache_evicts_past_byte_bound() {
        let cache = ChunkPacketCache::new();
        let column = ChunkColumn::flat();
        let chunk = Bytes::from(vec![7u8; 100_000]);
        let inserts = CHUNK_PACKET_CACHE_MAX_BYTES / 100_000 + 8;
        for cx in 0..inserts as i32 {
            let key = column.packet_cache_key(
                DimensionId::Overworld,
                cx,
                0,
                TABLES_ID,
                [None; 4],
                &(0..OVERWORLD_SECTIONS),
            );
            cache.insert(key, chunk.clone());
        }
        assert!(
            cache.len() < inserts,
            "byte bound must evict entries, kept {} of {inserts}",
            cache.len()
        );
    }
}

#[cfg(test)]
mod fuzz_regression_tests {
    use super::*;

    // Plan 11.1 deterministic fuzz regression (hand-rolled, no deps).
    struct FuzzRng(u64);
    impl FuzzRng {
        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
        fn below(&mut self, n: usize) -> usize {
            if n == 0 {
                0
            } else {
                (self.next_u64() % n as u64) as usize
            }
        }
        fn byte(&mut self) -> u8 {
            (self.next_u64() >> 56) as u8
        }
    }

    fn fuzz_flip(rng: &mut FuzzRng, data: &mut [u8], flips: usize) {
        if data.is_empty() {
            return;
        }
        for _ in 0..flips {
            let pos = rng.below(data.len());
            data[pos] ^= rng.byte() | 1;
        }
    }

    fn fuzz_zlib(data: &[u8]) -> Vec<u8> {
        use std::io::Write as _;
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    }

    fn fuzz_inflate(data: &[u8]) -> Vec<u8> {
        use std::io::Read as _;
        let mut dec = ZlibDecoder::new(data);
        let mut out = Vec::new();
        dec.read_to_end(&mut out).unwrap();
        out
    }

    #[test]
    fn fuzz_regression_decode_storage_bytes_checked_with_no_panic() {
        let provider = crate::world_core::test_support::synthetic_26_3_test_provider();
        let mut column = ChunkColumn::flat();
        assert!(column.set_block(3, 64, 4, 1));
        let valid_compressed = column.encode_storage_bytes().unwrap();
        let valid_raw = fuzz_inflate(&valid_compressed);
        let mut rng = FuzzRng(0xA17F_7101);

        // Phase 1: purely random bytes (mostly zlib rejects).
        for _ in 0..800 {
            let len = rng.below(129);
            let data: Vec<u8> = (0..len).map(|_| rng.byte()).collect();
            let _ = ChunkColumn::decode_storage_bytes_checked_with(&data, &provider);
        }
        // Phase 2: mutations of a valid zlib stream.
        for _ in 0..600 {
            let mut data = valid_compressed.clone();
            let flips = 1 + rng.below(4);
            fuzz_flip(&mut rng, &mut data, flips);
            if rng.below(4) == 0 {
                data.truncate(rng.below(data.len() + 1));
            }
            let _ = ChunkColumn::decode_storage_bytes_checked_with(&data, &provider);
        }
        // Phase 3: mutations of the decompressed RAD1 payload, re-wrapped
        // in valid zlib so the RAD1 parser itself (not just inflate) runs.
        for _ in 0..700 {
            let mut raw = valid_raw.clone();
            let flips = 1 + rng.below(4);
            fuzz_flip(&mut rng, &mut raw, flips);
            if rng.below(8) == 0 && !raw.is_empty() {
                raw[0] = 0x0A; // occasionally steer into the vanilla-NBT branch
            }
            if rng.below(4) == 0 {
                raw.truncate(rng.below(raw.len() + 1));
            }
            let data = fuzz_zlib(&raw);
            let _ = ChunkColumn::decode_storage_bytes_checked_with(&data, &provider);
        }
    }

    #[test]
    fn fuzz_regression_read_chunk_payload_checked_corrupt_region_no_panic() {
        let uniq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("rad_anvil_fuzz_{}_{uniq}", std::process::id()));
        let region_dir = dir.join("region");
        std::fs::create_dir_all(&region_dir).unwrap();
        let path = region_dir.join("r.0.0.mca");

        let payload = ChunkColumn::flat().encode_storage_bytes().unwrap();
        let mut base = vec![0u8; HEADER_BYTES + 2 * SECTOR_BYTES];
        // Chunk (0,0) header entry: offset sector 2, count 2 sectors.
        base[2] = 2;
        base[3] = 2;
        base[HEADER_BYTES..HEADER_BYTES + 4]
            .copy_from_slice(&u32::try_from(payload.len() + 1).unwrap().to_be_bytes());
        base[HEADER_BYTES + 4] = 2; // zlib
        base[HEADER_BYTES + 5..HEADER_BYTES + 5 + payload.len()].copy_from_slice(&payload);

        let mut rng = FuzzRng(0xA17F_7102);
        for i in 0..300 {
            let mut data = base.clone();
            let flips = 1 + rng.below(6);
            for _ in 0..flips {
                let pos = match rng.below(3) {
                    0 => rng.below(8),                 // header entries
                    1 => HEADER_BYTES + rng.below(16), // len/type prefix
                    _ => rng.below(data.len()),        // anywhere
                };
                data[pos] ^= rng.byte() | 1;
            }
            if rng.below(5) == 0 {
                data.truncate(rng.below(data.len() + 1));
            }
            std::fs::write(&path, &data).unwrap();
            let (cx, cz) = match i % 5 {
                0..=2 => (0, 0),
                3 => (1, 0),
                _ => (0, 1),
            };
            let _ = AnvilRegion::read_chunk_payload_checked(&dir, cx, cz);
            let _ = AnvilRegion::read_all_payloads_from_file(&path);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// Orphaned for a long time (never declared, so these ~450 lines of
// anvil tests never compiled or ran). Wired in during wave-5
// integration; keep it compiling as APIs evolve.
#[cfg(test)]
mod tests;
