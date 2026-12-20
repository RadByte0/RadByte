//! Region .mca file I/O, storage format inspection, and vanilla Anvil import/export.

use super::*;

/// Underlying on-disk chunk payload encoding format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum StorageFormat {
    /// RadServer compact `RAD1` section snapshot format.
    Rad1,
    /// Vanilla Minecraft Anvil Named-NBT chunk format.
    VanillaAnvil,
    /// Unrecognized or corrupt payload.
    Unknown,
}

/// Inspects raw decompressed chunk payload bytes to distinguish `RAD1` from vanilla NBT.
#[allow(dead_code)]
#[must_use]
pub fn detect_storage_format(raw: &[u8]) -> StorageFormat {
    if raw.len() >= 4 && &raw[..4] == b"RAD1" {
        StorageFormat::Rad1
    } else if raw.first() == Some(&0x0A) {
        StorageFormat::VanillaAnvil
    } else {
        StorageFormat::Unknown
    }
}

/// Compression id stored in the low 7 bits of an Anvil record's compression byte.
const COMPRESSION_GZIP: u8 = 1;
/// zlib/DEFLATE compression id (the only format RadByte writes).
const COMPRESSION_ZLIB: u8 = 2;
/// Uncompressed payload.
const COMPRESSION_NONE: u8 = 3;
/// LZ4 block compression.
const COMPRESSION_LZ4: u8 = 4;
/// High bit of the compression byte: the payload lives in an external
/// `c.<x>.<z>.mcc` file next to the region file instead of inside it.
const EXTERNAL_CHUNK_FLAG: u8 = 0x80;
/// Upper bound on a record decoded by the region layer (gzip/LZ4/uncompressed)
/// before it is re-normalized to zlib.
const MAX_NORMALIZED_RECORD_BYTES: usize = 16 * 1024 * 1024;

/// Re-compresses `bytes` as zlib so every read path keeps returning the single
/// payload format its callers decompress.
fn zlib_compress(bytes: &[u8]) -> std::result::Result<Vec<u8>, AnvilDecodeError> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder
        .write_all(bytes)
        .map_err(|_| AnvilDecodeError::ForeignOrCorrupt)?;
    encoder
        .finish()
        .map_err(|_| AnvilDecodeError::ForeignOrCorrupt)
}

/// Decodes a raw LZ4 block (Anvil's LZ4 compression id stores block format).
///
/// Standard LZ4 block format: sequences of a token (literal length in the high
/// nibble, match length minus 4 in the low nibble, 15 meaning "extended"),
/// literal bytes, a 2-byte little-endian match offset and an overlapping match
/// copy. The final sequence carries literals only. Returns `None` for
/// malformed input or when the output exceeds `max_output`.
fn decode_lz4_block(input: &[u8], max_output: usize) -> Option<Vec<u8>> {
    const MIN_MATCH: usize = 4;
    let mut out: Vec<u8> = Vec::new();
    let mut cursor = 0usize;
    while cursor < input.len() {
        let token = *input.get(cursor)?;
        cursor += 1;
        let mut literal_len = usize::from(token >> 4);
        if literal_len == 15 {
            loop {
                let extra = *input.get(cursor)?;
                cursor += 1;
                literal_len = literal_len.checked_add(usize::from(extra))?;
                if extra != 255 {
                    break;
                }
            }
        }
        let literals_end = cursor.checked_add(literal_len)?;
        if out.len().saturating_add(literal_len) > max_output {
            return None;
        }
        out.extend_from_slice(input.get(cursor..literals_end)?);
        cursor = literals_end;
        if cursor == input.len() {
            return Some(out);
        }
        let offset = usize::from(u16::from_le_bytes([
            *input.get(cursor)?,
            *input.get(cursor + 1)?,
        ]));
        cursor += 2;
        if offset == 0 || offset > out.len() {
            return None;
        }
        let mut match_len = usize::from(token & 0x0F) + MIN_MATCH;
        if token & 0x0F == 15 {
            loop {
                let extra = *input.get(cursor)?;
                cursor += 1;
                match_len = match_len.checked_add(usize::from(extra))?;
                if extra != 255 {
                    break;
                }
            }
        }
        // Bound the match before copying: a malformed block can declare a
        // match far larger than `max_output`, and growing the vector first
        // would allocate it all before the post-copy check rejects it.
        if out.len().saturating_add(match_len) > max_output {
            return None;
        }
        let match_start = out.len() - offset;
        for step in 0..match_len {
            let byte = out[match_start + step];
            out.push(byte);
        }
    }
    Some(out)
}

/// Normalizes a stored record payload to zlib.
///
/// The read API returns a single zlib-compressed payload because its callers
/// (world load, entity load) feed it straight into a `ZlibDecoder`. Records
/// stored as gzip, uncompressed or LZ4 are decoded here and re-compressed to
/// zlib; zlib records are returned untouched. An unknown compression id is a
/// corrupt record, never a silent drop.
fn normalize_record_payload(
    compression: u8,
    payload: Vec<u8>,
) -> std::result::Result<Vec<u8>, AnvilDecodeError> {
    match compression {
        COMPRESSION_ZLIB => Ok(payload),
        COMPRESSION_NONE => zlib_compress(&payload),
        COMPRESSION_GZIP => {
            let mut raw = Vec::new();
            flate2::read::GzDecoder::new(payload.as_slice())
                .take(MAX_NORMALIZED_RECORD_BYTES as u64 + 1)
                .read_to_end(&mut raw)
                .map_err(|_| AnvilDecodeError::ForeignOrCorrupt)?;
            if raw.len() > MAX_NORMALIZED_RECORD_BYTES {
                return Err(AnvilDecodeError::ForeignOrCorrupt);
            }
            zlib_compress(&raw)
        }
        COMPRESSION_LZ4 => {
            let raw = decode_lz4_block(&payload, MAX_NORMALIZED_RECORD_BYTES)
                .ok_or(AnvilDecodeError::ForeignOrCorrupt)?;
            zlib_compress(&raw)
        }
        _ => Err(AnvilDecodeError::ForeignOrCorrupt),
    }
}

/// 64-bit FNV-1a content hash used to name quarantined records.
///
/// Implemented locally (rather than via `DefaultHasher`) so the name is stable
/// across runs and toolchains, which is what makes repeated loads of the same
/// corrupt record deduplicate to one stored copy.
fn content_hash(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Test-only fault injection seam for the crash-safety ordering tests.
#[cfg(test)]
mod fault_injection {
    use std::cell::Cell;
    thread_local! {
        static AFTER_PAYLOAD_SYNC: Cell<bool> = const { Cell::new(false) };
    }

    /// Arms a fault for the next batch write on this thread: the write
    /// returns an error right after the payload sync, i.e. before the header
    /// entries are committed, exactly like a writer killed at that point.
    pub(super) fn arm_after_payload_sync() {
        AFTER_PAYLOAD_SYNC.with(|flag| flag.set(true));
    }

    pub(super) fn take_after_payload_sync() -> bool {
        AFTER_PAYLOAD_SYNC.with(|flag| flag.replace(false))
    }
}

/// Test-only counter of successful directory-sync attempts (R10).
///
/// `File::open` on a directory fails on Windows, so this only ever increments
/// where the platform exposes directory handles (Unix) - exactly the platform
/// limit [`AnvilRegion::sync_dir_best_effort`] documents.
#[cfg(test)]
mod dir_sync_probe {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static DIR_SYNCS: AtomicUsize = AtomicUsize::new(0);

    pub(super) fn record() {
        DIR_SYNCS.fetch_add(1, Ordering::Relaxed);
    }

    /// Only the Unix-gated directory-sync test reads the counter.
    #[cfg(unix)]
    pub(super) fn count() -> usize {
        DIR_SYNCS.load(Ordering::Relaxed)
    }
}

/// Full vanilla Anvil NBT chunk import preserving metadata, block entities, and biomes.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct VanillaImportChunk {
    /// Imported voxel sections.
    pub column: ChunkColumn,
    /// `DataVersion` tag if present in vanilla NBT root.
    pub data_version: Option<i32>,
    /// Preserved vanilla `block_entities` compound tags.
    pub block_entities: Vec<std::collections::BTreeMap<String, rad_core::nbt::NbtTag>>,
    /// Preserved biome palette names per section `(section_y, palette_names)`.
    pub section_biomes: Vec<(i8, Vec<String>)>,
    /// Block-state properties that could not be mapped onto a registry state
    /// (unknown property name, unknown value, or a property the provider has
    /// no table for), one entry per affected palette entry, formatted
    /// `block_name[property=value]`. Import never loses these silently: the
    /// affected palette entry falls back to its default state (plus any
    /// recognised properties) and is reported here and logged.
    pub unmapped_properties: Vec<String>,
    /// Preserved vanilla `Heightmaps` compound, when present. Heightmaps are
    /// recomputed on export, so this is informational on import.
    pub heightmaps: Option<std::collections::BTreeMap<String, rad_core::nbt::NbtTag>>,
    /// Chunk `Status` tag (e.g. `minecraft:full`), when present.
    pub status: Option<String>,
}

/// Resolves a vanilla palette entry `(Name, Properties)` to a block state.
///
/// The provider's property table is authoritative when present: every
/// recognised `(property, value)` pair is applied to the block's default
/// state with [`RegistryProvider::state_with_properties`](rad_core::registry_provider::RegistryProvider::state_with_properties),
/// which covers stairs/doors/beds/repeaters/pistons/etc. generically.
/// Providers without a property table (synthetic fixtures) fall back to the
/// historical hand-written arithmetic for the few blocks they model.
/// Properties that cannot be honoured are appended to `unmapped` in
/// `block_name[property=value]` form instead of being dropped silently;
/// `None` is returned only for unknown block names (the caller quarantines
/// the chunk rather than guessing a state).
pub(super) fn vanilla_block_entry_to_state_tracked(
    name: &str,
    props: Option<&std::collections::BTreeMap<String, rad_core::nbt::NbtTag>>,
    provider: &dyn rad_core::registry_provider::RegistryProvider,
    unmapped: &mut Vec<String>,
) -> Option<u16> {
    use rad_core::nbt::NbtTag;

    let key = name.strip_prefix("minecraft:").unwrap_or(name);
    match key {
        "air" | "cave_air" | "void_air" => provider
            .block_by_name("minecraft:air")
            .map(|b| b.default_state)
            .or(Some(0)),
        _ => {
            let full_name = if name.contains(':') {
                name.to_owned()
            } else {
                format!("minecraft:{name}")
            };
            let def = provider.block_by_name(&full_name)?;
            let Some(props) = props.filter(|p| !p.is_empty()) else {
                return Some(def.default_state);
            };
            // String-valued properties only; anything else is unmapped.
            let mut pairs: Vec<(&str, &str)> = Vec::with_capacity(props.len());
            for (k, v) in props {
                match v {
                    NbtTag::String(s) => pairs.push((k, s)),
                    _ => unmapped.push(format!("{full_name}[{k}=<non-string>]")),
                }
            }
            // Generic provider-driven resolution.
            if let Some(declared) = provider.block_properties(&full_name)
                && !declared.is_empty()
            {
                let mut known: Vec<(&str, &str)> = Vec::with_capacity(pairs.len());
                for &(k, v) in &pairs {
                    let valid = declared
                        .iter()
                        .find(|p| p.name == k)
                        .is_some_and(|p| p.values.iter().any(|allowed| allowed == v));
                    if valid {
                        known.push((k, v));
                    } else {
                        unmapped.push(format!("{full_name}[{k}={v}]"));
                    }
                }
                if let Some(state) = provider.state_with_properties(def.default_state, &known)
                    && state >= def.min_state
                    && state <= def.max_state
                {
                    return Some(state);
                }
                // Provider table exists but could not resolve: fall through
                // to the legacy arithmetic with the known pairs only.
                // (Unknown pairs are already recorded above.)
            }
            let prop_str = |k: &str| pairs.iter().find(|&&(pk, _)| pk == k).map(|&(_, v)| v);
            let (candidate, handled_key): (Option<u16>, Option<&str>) = match key {
                "wheat" => (
                    prop_str("age")
                        .and_then(|s| s.parse::<u16>().ok())
                        .map(|age| def.min_state + age.min(7)),
                    Some("age"),
                ),
                "water" => (
                    prop_str("level")
                        .and_then(|s| s.parse::<u16>().ok())
                        .map(|lvl| def.min_state + lvl.min(15)),
                    Some("level"),
                ),
                "redstone_lamp" => (
                    match prop_str("lit") {
                        Some("true") => Some(def.min_state),
                        Some("false") => Some(def.max_state),
                        _ => None,
                    },
                    Some("lit"),
                ),
                "redstone_wire" => (
                    prop_str("power")
                        .and_then(|s| s.parse::<u16>().ok())
                        .map(|p| {
                            if p > 0 {
                                def.max_state
                            } else {
                                def.default_state
                            }
                        }),
                    Some("power"),
                ),
                "oak_log" | "spruce_log" | "birch_log" => (
                    match prop_str("axis") {
                        Some("x") => Some(def.min_state),
                        Some("y") => Some(def.default_state),
                        Some("z") => Some(def.max_state),
                        _ => None,
                    },
                    Some("axis"),
                ),
                "lever" => (
                    match prop_str("powered") {
                        Some("true") => Some(def.default_state + 1),
                        Some("false") => Some(def.default_state),
                        _ => None,
                    },
                    Some("powered"),
                ),
                _ => (None, None),
            };
            let in_range = candidate.filter(|&st| st >= def.min_state && st <= def.max_state);
            // Pairs the generic branch already reported stay reported once.
            let report = |unmapped: &mut Vec<String>, k: &str, v: &str| {
                let entry = format!("{full_name}[{k}={v}]");
                if !unmapped.contains(&entry) {
                    unmapped.push(entry);
                }
            };
            if in_range.is_none() || handled_key.is_none() {
                // Nothing (valid) was honoured: report every property.
                for &(k, v) in &pairs {
                    report(unmapped, k, v);
                }
            } else if let Some(handled) = handled_key {
                // The handled property mapped; report any extras.
                for &(k, v) in &pairs {
                    if k != handled {
                        report(unmapped, k, v);
                    }
                }
            }
            Some(in_range.unwrap_or(def.default_state))
        }
    }
}

#[allow(dead_code)]
fn state_to_vanilla_block_entry_with(
    state_id: u16,
    provider: &dyn rad_core::registry_provider::RegistryProvider,
) -> std::result::Result<std::collections::BTreeMap<String, rad_core::nbt::NbtTag>, AnvilDecodeError>
{
    use rad_core::nbt::NbtTag;
    use std::collections::BTreeMap;

    let def = provider
        .block_by_state(state_id)
        .ok_or(AnvilDecodeError::ForeignOrCorrupt)?;
    let key = def.name.strip_prefix("minecraft:").unwrap_or(&def.name);
    let mut entry = BTreeMap::new();
    entry.insert("Name".to_owned(), NbtTag::String(def.name.clone()));

    let mut props = BTreeMap::new();
    // Generic provider-driven properties win when the provider carries a
    // property table for this block (the real 26.3 package does); the
    // hand-written arithmetic below is only a fallback for providers
    // without one (synthetic fixtures).
    let has_table = provider
        .block_properties(&def.name)
        .is_some_and(|declared| !declared.is_empty());
    if has_table && let Some(declared) = provider.block_properties(&def.name) {
        for property in declared {
            if let Some(value) = provider.state_property(state_id, &property.name) {
                props.insert(property.name.clone(), NbtTag::String(value.to_owned()));
            }
        }
    }
    if has_table && !props.is_empty() {
        entry.insert("Properties".to_owned(), NbtTag::Compound(props));
        return Ok(entry);
    }
    props.clear();
    match key {
        "wheat" => {
            let age = state_id.saturating_sub(def.min_state).min(7);
            props.insert("age".to_owned(), NbtTag::String(age.to_string()));
        }
        "water" => {
            let lvl = state_id.saturating_sub(def.min_state).min(15);
            props.insert("level".to_owned(), NbtTag::String(lvl.to_string()));
        }
        "redstone_lamp" => {
            let lit = if state_id == def.min_state {
                "true"
            } else {
                "false"
            };
            props.insert("lit".to_owned(), NbtTag::String(lit.to_owned()));
        }
        "redstone_wire" => {
            let power = if state_id == def.max_state { "15" } else { "0" };
            props.insert("power".to_owned(), NbtTag::String(power.to_owned()));
        }
        "oak_log" | "spruce_log" | "birch_log" => {
            let axis = if state_id == def.min_state {
                "x"
            } else if state_id == def.max_state {
                "z"
            } else {
                "y"
            };
            props.insert("axis".to_owned(), NbtTag::String(axis.to_owned()));
        }
        "lever" => {
            let powered = if state_id == def.default_state + 1 {
                "true"
            } else {
                "false"
            };
            props.insert("powered".to_owned(), NbtTag::String(powered.to_owned()));
        }
        _ => {}
    }
    if !props.is_empty() {
        entry.insert("Properties".to_owned(), NbtTag::Compound(props));
    }
    Ok(entry)
}

#[allow(dead_code)]
pub(super) fn encode_section_block_states_with(
    section: &ChunkSection,
    provider: &dyn rad_core::registry_provider::RegistryProvider,
) -> std::result::Result<std::collections::BTreeMap<String, rad_core::nbt::NbtTag>, AnvilDecodeError>
{
    use rad_core::nbt::NbtTag;
    use std::collections::{BTreeMap, HashMap};

    let mut palette_states: Vec<u16> = Vec::new();
    let mut palette_tags: Vec<NbtTag> = Vec::new();
    let mut bs = BTreeMap::new();

    match section {
        ChunkSection::Uniform(state) => {
            palette_tags.push(NbtTag::Compound(state_to_vanilla_block_entry_with(
                *state, provider,
            )?));
            bs.insert("palette".to_owned(), NbtTag::List(palette_tags));
        }
        ChunkSection::Blocks(arr) => {
            let mut state_to_idx: HashMap<u16, usize> = HashMap::new();
            let mut indices = Vec::with_capacity(4096);
            for &st in arr.iter() {
                let idx = if let Some(&existing) = state_to_idx.get(&st) {
                    existing
                } else {
                    let next = palette_states.len();
                    palette_states.push(st);
                    palette_tags.push(NbtTag::Compound(state_to_vanilla_block_entry_with(
                        st, provider,
                    )?));
                    state_to_idx.insert(st, next);
                    next
                };
                indices.push(idx);
            }
            bs.insert("palette".to_owned(), NbtTag::List(palette_tags));
            if palette_states.len() > 1 {
                let bits = ((palette_states.len() - 1).ilog2() as usize + 1).max(4);
                let per_long = 64 / bits;
                let num_longs = 4096usize.div_ceil(per_long);
                let mut longs = vec![0i64; num_longs];
                for (block_idx, &pal_idx) in indices.iter().enumerate() {
                    let long_idx = block_idx / per_long;
                    let bit_off = (block_idx % per_long) * bits;
                    longs[long_idx] |= ((pal_idx as u64) << bit_off) as i64;
                }
                bs.insert("data".to_owned(), NbtTag::LongArray(longs));
            }
        }
    }

    Ok(bs)
}

/// Maximum number of region headers retained by the read-path header cache.
const HEADER_CACHE_MAX_ENTRIES: usize = 128;

/// A cached 8 KiB region header plus the file metadata it was read under.
///
/// A hit is used only when the live `(len, modified)` metadata matches
/// exactly, so any rewrite that changes the file length or modification
/// time invalidates the entry. Writers additionally remove the entry
/// outright on every commit (see `invalidate_header_cache`), which also
/// covers same-length rewrites (hole reuse) whose modification time may
/// fall in the same filesystem timestamp tick as the cached read. This
/// cache is read-path only: the writer always reads the on-disk header
/// from its own handle and never consults it, so the
/// append-before-header commit ordering is untouched. Modification by
/// another *process* can still race the `(len, modified)` validation;
/// that residual risk is unchanged (see `read_header_cached`).
struct CachedHeader {
    len: u64,
    modified: std::time::SystemTime,
    header: [u8; HEADER_BYTES],
    /// Location-table validation for `header` at `len`, computed once when
    /// the entry is inserted. Recomputing it on every single-record read
    /// would repeat the `O(n log n)` overlap scan of the whole 4 KiB table
    /// for every chunk fetched.
    issues: std::sync::Arc<[(usize, HeaderIssue)]>,
}

fn header_cache() -> &'static std::sync::RwLock<std::collections::HashMap<PathBuf, CachedHeader>> {
    static CACHE: std::sync::OnceLock<
        std::sync::RwLock<std::collections::HashMap<PathBuf, CachedHeader>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::RwLock::new(std::collections::HashMap::new()))
}

/// Drops any cached header for `path`. Called by the writer (under the
/// per-region lock, so a same-process reader cannot re-cache a stale
/// header between the invalidation and the writer finishing) whenever
/// the on-disk location entries or the file length may have changed:
/// before the changed entries are written, after they are synced, and
/// again after a tail truncation. Removal (rather than updating the
/// entry with freshly-stat'ed metadata) is the sound choice — the next
/// read simply re-reads the 8 KiB header from disk. The `(len, modified)`
/// check in `read_header_cached` remains as a second line of defence for
/// paths that never go through this writer (external modification,
/// whose races remain a documented residual).
fn invalidate_header_cache(path: &Path) {
    let mut cache = header_cache()
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.remove(path);
}

/// Locks `mutex`, recovering the inner value if a previous holder panicked
/// while holding it instead of propagating the poison as a panic on every
/// subsequent lock. Mirrors `lock_or_recover` in `net/mod.rs`.
fn lock_or_recover<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            tracing::warn!("mutex poisoned by a panicked holder; recovering guarded value");
            poisoned.into_inner()
        }
    }
}

/// Registry of per-region-file writer locks, keyed by the region path as
/// constructed by the callers (`world_dir.join(subdir).join(file)` in the
/// batch writer, the same construction the read paths use), so the
/// `save_all` spawn-blocking batch writer and the synchronous eviction
/// flush in `world/mod.rs` serialize on the same lock for a given `.mca`
/// file. Entries are never removed: a process touches a bounded set of
/// region files, and removing an entry while another thread still holds
/// a clone of its `Arc` would let a third caller create a second lock
/// for the same file. A `std` mutex is fine — every holder is doing
/// synchronous file I/O and never holds it across an `.await`.
fn region_locks() -> &'static std::sync::Mutex<
    std::collections::HashMap<PathBuf, std::sync::Arc<std::sync::Mutex<()>>>,
> {
    static LOCKS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<PathBuf, std::sync::Arc<std::sync::Mutex<()>>>>,
    > = std::sync::OnceLock::new();
    LOCKS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Returns the shared lock serializing writers of the region file at
/// `path`, creating it on first use. The path is used as given (cloned):
/// all in-process callers build it the same way, so keys match across
/// the read and write paths. Path spellings that differ textually for
/// the same file (relative vs absolute, `..` segments) would get
/// distinct locks; no current caller mixes spellings for one world.
fn region_lock(path: &Path) -> std::sync::Arc<std::sync::Mutex<()>> {
    let mut locks = lock_or_recover(region_locks());
    locks
        .entry(path.to_path_buf())
        .or_insert_with(|| std::sync::Arc::new(std::sync::Mutex::new(())))
        .clone()
}

/// One present location-table entry: header byte index, start sector, sector count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HeaderEntry {
    index: usize,
    offset: u32,
    sectors: u32,
}

impl HeaderEntry {
    /// Half-open sector range `[start, end)` referenced by this entry.
    fn range(self) -> (u64, u64) {
        (
            u64::from(self.offset),
            u64::from(self.offset) + u64::from(self.sectors),
        )
    }
}

/// Why a location-table entry cannot be trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeaderIssue {
    /// Start sector below 2 (inside the 8 KiB header).
    OffsetBelowTwo,
    /// Non-zero offset with a zero sector count.
    ZeroSectorCount,
    /// Range starts at or past EOF.
    BeyondEof,
    /// Range intersects another entry's range.
    Overlap,
}

/// Present location-table entries (offset or sector count non-zero).
fn header_entries(header: &[u8; HEADER_BYTES]) -> Vec<HeaderEntry> {
    let mut entries = Vec::new();
    for index in (0..HEADER_BYTES / 2).step_by(4) {
        let offset = (u32::from(header[index]) << 16)
            | (u32::from(header[index + 1]) << 8)
            | u32::from(header[index + 2]);
        let sectors = u32::from(header[index + 3]);
        if offset == 0 && sectors == 0 {
            continue;
        }
        entries.push(HeaderEntry {
            index,
            offset,
            sectors,
        });
    }
    entries
}

/// Validates the location table against the file length.
///
/// An entry is corrupt when it starts below sector 2, has a zero sector count,
/// starts at or past EOF, or overlaps any other entry. Overlapping entries are
/// the dangerous case: a naive writer could reuse sectors that another entry
/// still reads.
fn header_issues(header: &[u8; HEADER_BYTES], file_len: u64) -> Vec<(usize, HeaderIssue)> {
    let entries = header_entries(header);
    let mut issues = Vec::new();
    for entry in &entries {
        if entry.offset < 2 {
            issues.push((entry.index, HeaderIssue::OffsetBelowTwo));
        }
        if entry.sectors == 0 {
            issues.push((entry.index, HeaderIssue::ZeroSectorCount));
            continue;
        }
        let (start, _end) = entry.range();
        // The record must at least begin inside the file; a payload that runs
        // past EOF is judged by the read path, which tolerates a short final
        // sector but rejects one missing a whole sector.
        if start * SECTOR_BYTES as u64 >= file_len {
            issues.push((entry.index, HeaderIssue::BeyondEof));
        }
    }
    // Overlap detection in `O(n log n)` (a malicious header can fill all 4096
    // entries): an entry overlaps an earlier one iff the maximum end before it
    // exceeds its start, and a later one iff the minimum later start is below
    // its end.
    let mut ranges: Vec<(u64, u64, usize)> = entries
        .iter()
        .filter(|entry| entry.sectors > 0)
        .map(|entry| {
            let (start, end) = entry.range();
            (start, end, entry.index)
        })
        .collect();
    ranges.sort_unstable();
    let mut overlapping = vec![false; ranges.len()];
    let mut prefix_max_end = 0u64;
    for (position, &(start, end, _)) in ranges.iter().enumerate() {
        if position > 0 && prefix_max_end > start {
            overlapping[position] = true;
        }
        prefix_max_end = prefix_max_end.max(end);
    }
    let mut suffix_min_start = u64::MAX;
    for position in (0..ranges.len()).rev() {
        let (start, end, _) = ranges[position];
        if position + 1 < ranges.len() && suffix_min_start < end {
            overlapping[position] = true;
        }
        suffix_min_start = suffix_min_start.min(start);
    }
    for (&is_overlapping, &(_, _, index)) in overlapping.iter().zip(&ranges) {
        if is_overlapping {
            issues.push((index, HeaderIssue::Overlap));
        }
    }
    issues
}

/// A validated region header: the 8 KiB location table, its issue list, and
/// the file length both were checked against.
struct RegionHeaderView {
    header: [u8; HEADER_BYTES],
    issues: std::sync::Arc<[(usize, HeaderIssue)]>,
    file_len: u64,
}

/// Anvil `.mca` region file helper.
pub struct AnvilRegion;

impl AnvilRegion {
    /// Returns the 8 KiB region header for an already-open file together
    /// with its location-table validation, serving a metadata-validated
    /// cached copy when `(len, modified)` still match and reading the header
    /// (then caching it) otherwise. Returns `None` when the header cannot be
    /// read (short/corrupt file), matching the previous unconditional
    /// `read_exact` behaviour at both call sites.
    ///
    /// On a cache miss the header read and cache insertion happen under
    /// the per-region lock (the same lock writers hold), so a concurrent
    /// same-process writer cannot commit and invalidate the cache between
    /// this read and the insertion and thereby leave a stale header
    /// resurrected in the cache: the writer either finished before this
    /// read (the fresh header is cached) or runs after it (its
    /// invalidation removes the entry). The batch writer never calls
    /// this while holding the lock — it reads the header directly from
    /// its own handle — so the non-reentrant `std` mutex cannot
    /// self-deadlock. Writers of *other* processes are not excluded by
    /// this lock; the post-read metadata re-check below only narrows
    /// that residual race.
    fn read_header_cached(file: &mut File, path: &Path) -> Option<RegionHeaderView> {
        let metadata = file.metadata().ok();
        let modified = metadata.as_ref().and_then(|meta| meta.modified().ok());
        if let (Some(meta), Some(modified_time)) = (metadata.as_ref(), modified) {
            let cache = header_cache()
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(hit) = cache.get(path)
                && hit.len == meta.len()
                && hit.modified == modified_time
            {
                return Some(RegionHeaderView {
                    header: hit.header,
                    issues: std::sync::Arc::clone(&hit.issues),
                    file_len: hit.len,
                });
            }
        }
        // Cache miss: serialize with same-process writers for the
        // read+insert (see the doc comment above). Re-stat and re-check
        // the cache under the lock — a writer that ran while this thread
        // waited invalidated the old entry, and a reader that ran first
        // may have populated a fresh one.
        let region = region_lock(path);
        let _region_guard = lock_or_recover(&region);
        let metadata = file.metadata().ok();
        let modified = metadata.as_ref().and_then(|meta| meta.modified().ok());
        if let (Some(meta), Some(modified_time)) = (metadata.as_ref(), modified) {
            let cache = header_cache()
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(hit) = cache.get(path)
                && hit.len == meta.len()
                && hit.modified == modified_time
            {
                return Some(RegionHeaderView {
                    header: hit.header,
                    issues: std::sync::Arc::clone(&hit.issues),
                    file_len: hit.len,
                });
            }
        }
        let mut header = [0u8; HEADER_BYTES];
        file.seek(SeekFrom::Start(0)).ok()?;
        file.read_exact(&mut header).ok()?;
        // Validate against the length observed after the read; a racing
        // external writer can still change the file, exactly as before.
        let file_len = file.metadata().map(|meta| meta.len()).unwrap_or(0);
        let issues: std::sync::Arc<[(usize, HeaderIssue)]> =
            header_issues(&header, file_len).into();
        // Cache the header only if the file metadata is unchanged since
        // the read: an external writer racing this read must not leave
        // a header cached under pre-write `(len, modified)`.
        let unchanged = match (metadata.as_ref(), modified, file.metadata().ok()) {
            (Some(before), Some(before_modified), Some(after)) => {
                before.len() == after.len() && after.modified().ok() == Some(before_modified)
            }
            _ => false,
        };
        if unchanged && let (Some(meta), Some(modified_time)) = (metadata.as_ref(), modified) {
            let mut cache = header_cache()
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !cache.contains_key(path) && cache.len() >= HEADER_CACHE_MAX_ENTRIES {
                // Bounded cache: drop half the entries (arbitrary order).
                let evict: Vec<PathBuf> = cache
                    .keys()
                    .take(HEADER_CACHE_MAX_ENTRIES / 2)
                    .cloned()
                    .collect();
                for key in evict {
                    cache.remove(&key);
                }
            }
            cache.insert(
                path.to_path_buf(),
                CachedHeader {
                    len: meta.len(),
                    modified: modified_time,
                    header,
                    issues: std::sync::Arc::clone(&issues),
                },
            );
        }
        Some(RegionHeaderView {
            header,
            issues,
            file_len,
        })
    }

    fn region_path_in(world_dir: &Path, subdir: &str, chunk_x: i32, chunk_z: i32) -> PathBuf {
        let rx = chunk_x.div_euclid(32);
        let rz = chunk_z.div_euclid(32);
        world_dir.join(subdir).join(format!("r.{rx}.{rz}.mca"))
    }

    #[cfg(test)]
    fn region_path(world_dir: &Path, chunk_x: i32, chunk_z: i32) -> PathBuf {
        Self::region_path_in(world_dir, "region", chunk_x, chunk_z)
    }

    fn header_index(chunk_x: i32, chunk_z: i32) -> usize {
        let lx = chunk_x.rem_euclid(32) as usize;
        let lz = chunk_z.rem_euclid(32) as usize;
        (lx + lz * 32) * 4
    }

    /// Reads raw compressed chunk payload from `<world_dir>/region/*.mca`, distinguishing absent (`Ok(None)`)
    /// from corrupt/oversized sectors (`Err(AnvilDecodeError::ForeignOrCorrupt)`).
    pub fn read_chunk_payload_checked(
        world_dir: &Path,
        chunk_x: i32,
        chunk_z: i32,
    ) -> std::result::Result<Option<Vec<u8>>, AnvilDecodeError> {
        Self::read_subdir_chunk_payload_checked(world_dir, "region", chunk_x, chunk_z)
    }

    /// Reads raw compressed chunk payload from `<world_dir>/<subdir>/*.mca`.
    ///
    /// Supports external (`.mcc`) records and every known compression id; the
    /// returned payload is always zlib so callers keep one decompression path.
    /// Unreadable records are quarantined and reported as
    /// [`AnvilDecodeError::ForeignOrCorrupt`].
    pub fn read_subdir_chunk_payload_checked(
        world_dir: &Path,
        subdir: &str,
        chunk_x: i32,
        chunk_z: i32,
    ) -> std::result::Result<Option<Vec<u8>>, AnvilDecodeError> {
        let path = Self::region_path_in(world_dir, subdir, chunk_x, chunk_z);
        let mut file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(AnvilDecodeError::ForeignOrCorrupt),
        };
        let Some(RegionHeaderView {
            header,
            issues,
            file_len,
        }) = Self::read_header_cached(&mut file, &path)
        else {
            return Err(AnvilDecodeError::ForeignOrCorrupt);
        };

        let idx = Self::header_index(chunk_x, chunk_z);
        let offset_sectors = (u32::from(header[idx]) << 16)
            | (u32::from(header[idx + 1]) << 8)
            | u32::from(header[idx + 2]);
        let sector_count = u32::from(header[idx + 3]);
        if offset_sectors == 0 && sector_count == 0 {
            return Ok(None);
        }
        if issues.iter().any(|&(index, _)| index == idx) {
            Self::quarantine_record(
                &path,
                subdir,
                chunk_x,
                chunk_z,
                offset_sectors,
                sector_count,
            );
            return Err(AnvilDecodeError::ForeignOrCorrupt);
        }
        let record = Self::read_region_record(
            &mut file,
            file_len,
            &path,
            chunk_x,
            chunk_z,
            offset_sectors,
            sector_count,
        );
        match record
            .and_then(|(compression, payload)| normalize_record_payload(compression, payload))
        {
            Ok(payload) => Ok(Some(payload)),
            Err(error) => {
                Self::quarantine_record(
                    &path,
                    subdir,
                    chunk_x,
                    chunk_z,
                    offset_sectors,
                    sector_count,
                );
                Err(error)
            }
        }
    }

    /// Reads the 5-byte record prefix, tolerating a file that ends inside its
    /// final sector by zero-filling the missing tail.
    fn read_short_tolerant(
        file: &mut File,
        buf: &mut [u8],
    ) -> std::result::Result<(), AnvilDecodeError> {
        let want = buf.len();
        let mut got = 0usize;
        while got < want {
            match file.read(&mut buf[got..]) {
                Ok(0) => break,
                Ok(read) => got += read,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(AnvilDecodeError::ForeignOrCorrupt),
            }
        }
        let missing = want - got;
        if missing == 0 {
            return Ok(());
        }
        // Only a short final sector is tolerated; a full missing sector is a
        // truncated file and stays an error.
        if missing >= SECTOR_BYTES {
            return Err(AnvilDecodeError::ForeignOrCorrupt);
        }
        buf[got..].fill(0);
        Ok(())
    }

    /// Reads one stored record (in-region or external `.mcc`), returning its
    /// compression id (external flag stripped) and raw payload bytes.
    fn read_region_record(
        file: &mut File,
        file_len: u64,
        region_path: &Path,
        chunk_x: i32,
        chunk_z: i32,
        offset_sectors: u32,
        sector_count: u32,
    ) -> std::result::Result<(u8, Vec<u8>), AnvilDecodeError> {
        let start = u64::from(offset_sectors) * SECTOR_BYTES as u64;
        if start >= file_len {
            return Err(AnvilDecodeError::ForeignOrCorrupt);
        }
        file.seek(SeekFrom::Start(start))
            .map_err(|_| AnvilDecodeError::ForeignOrCorrupt)?;
        let mut len_buf = [0u8; 5];
        Self::read_short_tolerant(file, &mut len_buf)?;
        let declared_len = u32::from_be_bytes([len_buf[0], len_buf[1], len_buf[2], len_buf[3]]);
        if declared_len == 0 {
            return Err(AnvilDecodeError::ForeignOrCorrupt);
        }
        let compression_byte = len_buf[4];
        let compression = compression_byte & !EXTERNAL_CHUNK_FLAG;
        if compression_byte & EXTERNAL_CHUNK_FLAG != 0 {
            let mcc_path = region_path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join(format!("c.{chunk_x}.{chunk_z}.mcc"));
            let raw = std::fs::read(&mcc_path).map_err(|_| AnvilDecodeError::ForeignOrCorrupt)?;
            if raw.len() > MAX_NORMALIZED_RECORD_BYTES {
                return Err(AnvilDecodeError::ForeignOrCorrupt);
            }
            return Ok((compression, raw));
        }
        let payload_len = declared_len as usize - 1;
        if payload_len + 5 > sector_count as usize * SECTOR_BYTES {
            return Err(AnvilDecodeError::ForeignOrCorrupt);
        }
        let available = file_len.saturating_sub(start + 5);
        let mut payload = vec![0u8; payload_len];
        if available < payload_len as u64 {
            // Short final sector: read what exists, zero-fill the rest, but
            // only when the missing tail fits inside that last sector.
            if payload_len as u64 - available >= SECTOR_BYTES as u64 {
                return Err(AnvilDecodeError::ForeignOrCorrupt);
            }
            let short = usize::try_from(available).unwrap_or(payload_len);
            if short > 0 {
                file.read_exact(&mut payload[..short])
                    .map_err(|_| AnvilDecodeError::ForeignOrCorrupt)?;
            }
            payload[short..].fill(0);
        } else {
            file.read_exact(&mut payload)
                .map_err(|_| AnvilDecodeError::ForeignOrCorrupt)?;
        }
        Ok((compression, payload))
    }

    /// Stores one quarantined blob under `dir`, named `stem_<content hash>.bin`.
    ///
    /// Deduplicated by content hash, so loading the same corrupt record twice
    /// stores exactly one copy. Best effort: failures are logged, never fatal.
    fn quarantine_blob(dir: &Path, stem: &str, bytes: &[u8]) {
        let suffix = format!("_{:016x}.bin", content_hash(bytes));
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                if entry.file_name().to_string_lossy().ends_with(&suffix) {
                    return;
                }
            }
        }
        let target = dir.join(format!("{stem}{suffix}"));
        match std::fs::write(&target, bytes) {
            Ok(()) => {
                tracing::warn!(path = %target.display(), "quarantined unreadable region record");
            }
            Err(error) => {
                tracing::warn!(%error, "failed to quarantine unreadable region record");
            }
        }
    }

    /// Copies the raw sectors of an unreadable record to `<world_dir>/unreadable/`.
    ///
    /// For an external record the region file only holds a stub; the real
    /// payload lives in `c.<x>.<z>.mcc`, so that file is quarantined too
    /// (under a distinct `_external` name) or the saved stub would be
    /// useless. Deduplicated by content hash; best effort by design: a
    /// failed quarantine must never turn a corrupt chunk into a failure for
    /// the rest of the world.
    fn quarantine_record(
        region_path: &Path,
        subdir: &str,
        chunk_x: i32,
        chunk_z: i32,
        offset_sectors: u32,
        sector_count: u32,
    ) {
        let Some(world_dir) = region_path.parent().and_then(Path::parent) else {
            return;
        };
        let Ok(mut file) = File::open(region_path) else {
            return;
        };
        let Ok(file_len) = file.metadata().map(|meta| meta.len()) else {
            return;
        };
        let start = u64::from(offset_sectors) * SECTOR_BYTES as u64;
        let end = (u64::from(offset_sectors) + u64::from(sector_count)) * SECTOR_BYTES as u64;
        let end = end.min(file_len);
        // Entries below the header have no record bytes of their own; the
        // header itself is left untouched.
        if sector_count == 0 || start < HEADER_BYTES as u64 || start >= end {
            return;
        }
        if file.seek(SeekFrom::Start(start)).is_err() {
            return;
        }
        let mut raw = Vec::new();
        if file.take(end - start).read_to_end(&mut raw).is_err() {
            return;
        }
        let dir = world_dir.join("unreadable");
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let rx = chunk_x.div_euclid(32);
        let rz = chunk_z.div_euclid(32);
        let stem = format!("{subdir}_r.{rx}.{rz}_c.{chunk_x}.{chunk_z}");
        Self::quarantine_blob(&dir, &stem, &raw);
        // The 5-byte record prefix carries the external bit; when set the
        // payload is the `.mcc` file next to the region file.
        if raw.len() >= 5 && raw[4] & EXTERNAL_CHUNK_FLAG != 0 {
            let mcc_path = region_path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join(format!("c.{chunk_x}.{chunk_z}.mcc"));
            match std::fs::read(&mcc_path) {
                Ok(payload) => {
                    Self::quarantine_blob(&dir, &format!("{stem}_external"), &payload);
                }
                Err(error) => {
                    tracing::warn!(path = %mcc_path.display(), %error, "external chunk payload unreadable while quarantining");
                }
            }
        }
    }

    /// Reads all valid chunk payloads from a single `.mca` file in one pass.
    ///
    /// External records and all known compression ids are normalized to zlib;
    /// corrupt entries (invalid location table, bad record) are quarantined
    /// under `unreadable/` and skipped, exactly like the single-record path.
    pub fn read_all_payloads_from_file(path: &Path) -> Vec<Vec<u8>> {
        let Ok(mut file) = File::open(path) else {
            return Vec::new();
        };
        let Some(RegionHeaderView {
            header,
            issues,
            file_len,
        }) = Self::read_header_cached(&mut file, path)
        else {
            return Vec::new();
        };
        let corrupt: std::collections::BTreeSet<usize> =
            issues.iter().map(|&(index, _)| index).collect();
        let (region_x, region_z) = Self::region_coords_from_path(path).unwrap_or((0, 0));
        let subdir = path
            .parent()
            .and_then(Path::file_name)
            .and_then(std::ffi::OsStr::to_str)
            .unwrap_or("region");
        let mut out = Vec::new();
        for idx in (0..HEADER_BYTES / 2).step_by(4) {
            let offset_sectors = (u32::from(header[idx]) << 16)
                | (u32::from(header[idx + 1]) << 8)
                | u32::from(header[idx + 2]);
            let sector_count = u32::from(header[idx + 3]);
            let local_x = ((idx / 4) % 32) as i32;
            let local_z = ((idx / 4) / 32) as i32;
            let chunk_x = region_x * 32 + local_x;
            let chunk_z = region_z * 32 + local_z;
            if corrupt.contains(&idx) {
                // Same treatment as a single-record read of this entry: the
                // raw bytes are set aside before the record is dropped.
                tracing::warn!(
                    chunk_x,
                    chunk_z,
                    "skipping corrupt region record during full scan"
                );
                Self::quarantine_record(
                    path,
                    subdir,
                    chunk_x,
                    chunk_z,
                    offset_sectors,
                    sector_count,
                );
                continue;
            }
            if offset_sectors < 2 || sector_count == 0 {
                continue;
            }
            match Self::read_region_record(
                &mut file,
                file_len,
                path,
                chunk_x,
                chunk_z,
                offset_sectors,
                sector_count,
            )
            .and_then(|(compression, payload)| normalize_record_payload(compression, payload))
            {
                Ok(normalized) => out.push(normalized),
                Err(_) => Self::quarantine_record(
                    path,
                    subdir,
                    chunk_x,
                    chunk_z,
                    offset_sectors,
                    sector_count,
                ),
            }
        }
        out
    }

    /// Region coordinates parsed from an `r.<x>.<z>.mca` file name.
    fn region_coords_from_path(path: &Path) -> Option<(i32, i32)> {
        let stem = path.file_stem()?.to_str()?;
        let rest = stem.strip_prefix("r.")?;
        let (x, z) = rest.split_once('.')?;
        Some((x.parse().ok()?, z.parse().ok()?))
    }

    /// Reads raw compressed chunk payload from `.mca` (returns `None` if absent).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn read_chunk_payload(world_dir: &Path, chunk_x: i32, chunk_z: i32) -> Option<Vec<u8>> {
        Self::read_chunk_payload_checked(world_dir, chunk_x, chunk_z)
            .ok()
            .flatten()
    }

    /// Writes a zlib-compressed chunk payload into `<world_dir>/region/r.<rx>.<rz>.mca`, writing the
    /// replacement to free/appended sectors (never over live sectors) and rejecting payloads exceeding
    /// 255 sectors (`1020 KiB`).
    /// Crash-durability ordering and limitations: see `write_subdir_chunk_payload_batch`.
    pub fn write_chunk_payload(
        world_dir: &Path,
        chunk_x: i32,
        chunk_z: i32,
        zlib_payload: &[u8],
    ) -> std::io::Result<()> {
        Self::write_subdir_chunk_payload(world_dir, "region", chunk_x, chunk_z, zlib_payload)
    }

    /// Writes a zlib-compressed chunk payload into `<world_dir>/<subdir>/r.<rx>.<rz>.mca`.
    pub fn write_subdir_chunk_payload(
        world_dir: &Path,
        subdir: &str,
        chunk_x: i32,
        chunk_z: i32,
        zlib_payload: &[u8],
    ) -> std::io::Result<()> {
        Self::write_subdir_chunk_payload_batch(
            world_dir,
            subdir,
            &[(chunk_x, chunk_z, zlib_payload)],
        )
    }

    /// Best-effort sync of directory entries in `dir`.
    ///
    /// The repo has no shared directory-sync helper. On Unix, opening the directory and
    /// calling `sync_all` persists entries created inside it (a new `.mca` file, or the
    /// region subdirectory itself in its parent). On Windows, `File::open` on a directory
    /// generally fails / directory sync is unsupported in `std`, so this is a no-op there
    /// and new-file creation durability is platform-dependent. Errors are ignored so
    /// filesystems without directory-sync support do not break saves.
    fn sync_dir_best_effort(dir: &Path) {
        if let Ok(dir) = File::open(dir) {
            #[cfg(test)]
            dir_sync_probe::record();
            let _ = dir.sync_all();
        }
    }

    /// Writes an external chunk payload to a synced temporary sibling.
    ///
    /// The caller publishes it with [`Self::commit_external_payload`] either
    /// before the header commit (when no external payload exists yet, so
    /// nothing readable can be replaced) or after it (when the old payload is
    /// still the version the on-disk header points at, and must stay readable
    /// until the new header is durable). Returns the temporary path.
    fn write_external_payload_tmp(path: &Path, payload: &[u8]) -> std::io::Result<PathBuf> {
        let tmp = path.with_extension("mcc.tmp");
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        file.write_all(payload)?;
        file.sync_all()?;
        Ok(tmp)
    }

    /// Renames a synced temporary external payload over its final name and
    /// makes the directory entry durable (best effort, see
    /// [`Self::sync_dir_best_effort`]).
    fn commit_external_payload(tmp: &Path, path: &Path) -> std::io::Result<()> {
        std::fs::rename(tmp, path)?;
        if let Some(parent) = path.parent() {
            Self::sync_dir_best_effort(parent);
        }
        Ok(())
    }

    /// First sector of a run of `needed` sectors within `[2, limit_end)` not
    /// covered by any `[start, end)` range in `taken`, or `None` if every run
    /// is too short. Ranges may overlap and be unsorted (corrupt headers can
    /// reference the same sectors from several entries).
    fn first_free_run(taken: &[(u32, u32)], needed: u32, limit_end: u32) -> Option<u32> {
        let mut ranges: Vec<(u32, u32)> = taken
            .iter()
            .copied()
            .filter(|&(start, end)| end > 2 && start < limit_end)
            .map(|(start, end)| (start.max(2), end.min(limit_end)))
            .filter(|&(start, end)| start < end)
            .collect();
        ranges.sort_unstable();
        let mut cursor = 2u32;
        for (start, end) in ranges {
            if start > cursor && start - cursor >= needed {
                return Some(cursor);
            }
            cursor = cursor.max(end);
        }
        if limit_end.saturating_sub(cursor) >= needed {
            Some(cursor)
        } else {
            None
        }
    }

    /// Writes a batch of zlib-compressed chunk payloads into `<world_dir>/<subdir>/r.<rx>.<rz>.mca`,
    /// grouping by region file so each `.mca` file and its 8 KiB header are opened once per batch.
    ///
    /// Payloads that do not fit in 255 sectors are stored externally in
    /// `c.<x>.<z>.mcc` (Anvil external chunk format): the external payload is
    /// written to a synced temporary sibling, then a one-sector stub with the
    /// external bit set in its compression byte is committed in the region
    /// file. When an older external payload exists, the on-disk header still
    /// points at it until that commit, so the temporary is renamed over it
    /// only afterwards; a fresh external file is published before the commit
    /// because nothing readable can be replaced. A stale external file is
    /// deleted only after the header no longer points at it.
    ///
    /// Crash-durability ordering per region file (no on-disk format change;
    /// the file stays a standard Anvil `.mca` that other readers can read):
    /// replacement payloads are written only to sectors the on-disk header
    /// does not reference at batch start — an unreferenced hole left by an
    /// earlier relocation, or fresh sectors appended past EOF — never to a
    /// live chunk's sectors (including the rewritten chunk's own old ones,
    /// which stay referenced until the header commits). Then `sync_all()`
    /// makes payloads and any file extension durable, then only the changed
    /// 4-byte location entries (and their timestamp entries) are written, then
    /// a second `sync_all()` makes the header update durable. Finally, if the
    /// highest referenced sector now ends before EOF, the unreferenced tail is
    /// truncated and synced again; interior holes are left in place (standard
    /// readers ignore unreferenced sectors) and become reusable by later
    /// batches. That is two or three storage flushes per region file per batch
    /// call (grouped by region, not per chunk); the flush latency is the
    /// accepted cost of crash safety. New files/subdirectories additionally
    /// get the best-effort directory sync described on `sync_dir_best_effort`.
    ///
    /// This is *not* full transactionality:
    /// - Power loss during the payload write leaves the old header entry
    ///   pointing at the old, untouched payload, so readers still see the
    ///   previous chunk version (the half-written sectors are unreferenced).
    /// - The 4-byte location-entry write is not atomic at the storage
    ///   layer; a torn write (or torn underlying filesystem block) can in
    ///   the worst case corrupt that chunk's entry. Entries of chunks not
    ///   in this batch cannot be affected: they are never rewritten.
    ///   Timestamps are informational only; readers locate chunks from the
    ///   location table.
    /// - A batch spanning several region files commits file by file (each
    ///   file fully synced before the next); there is no cross-file journal.
    ///
    /// Concurrency: every write entry point funnels through this batch
    /// function (`write_chunk_payload` → `write_subdir_chunk_payload` →
    /// here), and each region file's whole write phase — header read,
    /// payload writes, syncs, location-entry writes, tail truncation —
    /// runs under that file's per-region lock (`region_lock`), released
    /// between region files so a multi-region batch never holds two
    /// region locks at once. This serializes the `save_all` batch writer
    /// (spawn-blocking) against the synchronous eviction flush, which
    /// otherwise could interleave sector writes/truncation on the same
    /// `.mca` and corrupt it. The lock is in-process only; concurrent
    /// writers in other processes remain uncoordinated (residual risk).
    /// The read-path header cache entry for the file is invalidated
    /// under the same lock (see `invalidate_header_cache`).
    pub fn write_subdir_chunk_payload_batch(
        world_dir: &Path,
        subdir: &str,
        chunks: &[(i32, i32, &[u8])],
    ) -> std::io::Result<()> {
        if chunks.is_empty() {
            return Ok(());
        }
        type RegionChunkBatch<'a> = Vec<(i32, i32, &'a [u8])>;
        let mut by_region: std::collections::BTreeMap<(i32, i32), RegionChunkBatch<'_>> =
            std::collections::BTreeMap::new();
        for &(cx, cz, payload) in chunks {
            by_region
                .entry((cx.div_euclid(32), cz.div_euclid(32)))
                .or_default()
                .push((cx, cz, payload));
        }

        let zero_pad = [0u8; SECTOR_BYTES];
        for ((rx, rz), region_chunks) in by_region {
            let path = world_dir.join(subdir).join(format!("r.{rx}.{rz}.mca"));
            // Serialize the whole per-file write phase (directory/file
            // creation, header read, payload writes, syncs, location-entry
            // writes, tail truncation, cache invalidation) against any
            // other same-process writer of this region file. The guard is
            // scoped to this loop iteration: it is released before the
            // next region file is processed, so no lock-ordering hazard
            // arises across regions.
            let region = region_lock(&path);
            let _region_guard = lock_or_recover(&region);
            let parent_preexisted = path.parent().is_none_or(|parent| parent.exists());
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }

            let mut file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)?;

            let file_len = file.metadata()?.len() as usize;
            // Empty right after create(true) (new file) or a pre-existing empty
            // file: its directory entry may need syncing once content is durable.
            let file_was_empty = file_len == 0;
            if file_len != 0 && file_len < HEADER_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "truncated Anvil region header",
                ));
            }
            let mut header = [0u8; HEADER_BYTES];
            if file_len >= HEADER_BYTES {
                file.seek(SeekFrom::Start(0))?;
                file.read_exact(&mut header)?;
            } else {
                file.set_len(HEADER_BYTES as u64)?;
            }

            let mut next_append_sector =
                u32::try_from(file_len.max(HEADER_BYTES).div_ceil(SECTOR_BYTES)).map_err(|_| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "Anvil region offset too large",
                    )
                })?;
            // Sectors referenced by the on-disk header at batch start, plus
            // sectors reserved by this batch as allocations are made. A
            // replacement payload must never land in these ranges: they hold
            // the currently readable chunk versions until the header commit
            // below repoints the entries. Ranges from corrupt/overlapping
            // entries are all treated as taken (conservative). Only complete
            // sectors below EOF are hole candidates; a partial final sector
            // (file length not a sector multiple) is never allocated into,
            // preserving the append-past-partial-sector behaviour.
            let mut taken: Vec<(u32, u32)> = Vec::new();
            for idx in (0..HEADER_BYTES / 2).step_by(4) {
                let offset = (u32::from(header[idx]) << 16)
                    | (u32::from(header[idx + 1]) << 8)
                    | u32::from(header[idx + 2]);
                let sectors = u32::from(header[idx + 3]);
                if offset >= 2 && sectors > 0 {
                    taken.push((offset, offset + sectors));
                }
            }
            let complete_eof_sector = u32::try_from(file_len / SECTOR_BYTES).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "Anvil region offset too large",
                )
            })?;
            let mut changed_records: Vec<(usize, i32, i32, bool)> = Vec::new();
            // External payloads staged in a synced temp file because an old
            // payload is still the readable version under the on-disk header:
            // they are renamed into place only after the header commit.
            let mut deferred_external: std::collections::BTreeMap<(i32, i32), PathBuf> =
                std::collections::BTreeMap::new();

            for (chunk_x, chunk_z, zlib_payload) in region_chunks {
                let fits_inline =
                    (5 + zlib_payload.len()).div_ceil(SECTOR_BYTES).max(1) <= usize::from(u8::MAX);
                // Oversized records go to an external `.mcc` file (synced
                // before the header commit); the region file keeps a
                // one-sector stub whose compression byte carries the external
                // bit.
                let (declared_len, compression_byte, stored_payload): (u32, u8, &[u8]) =
                    if fits_inline {
                        (
                            (1 + zlib_payload.len()) as u32,
                            COMPRESSION_ZLIB,
                            zlib_payload,
                        )
                    } else {
                        let mcc_path = path
                            .parent()
                            .unwrap_or_else(|| Path::new("."))
                            .join(format!("c.{chunk_x}.{chunk_z}.mcc"));
                        let tmp = Self::write_external_payload_tmp(&mcc_path, zlib_payload)?;
                        if mcc_path.exists() {
                            // A crash before the header commit must leave the
                            // OLD external payload readable: the on-disk
                            // header still points at it. Stage the new one
                            // and publish it only after the commit below.
                            deferred_external.insert((chunk_x, chunk_z), tmp);
                        } else {
                            // Nothing readable to replace: make the external
                            // file exist before the header can reference it.
                            Self::commit_external_payload(&tmp, &mcc_path)?;
                        }
                        (1, EXTERNAL_CHUNK_FLAG | COMPRESSION_ZLIB, &[])
                    };
                let total_chunk_bytes = 5 + stored_payload.len();
                let needed_sectors_usize = total_chunk_bytes.div_ceil(SECTOR_BYTES).max(1);
                let needed_sectors = u8::try_from(needed_sectors_usize).map_err(|_| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "chunk payload exceeds 255 Anvil sectors",
                    )
                })?;

                let idx = Self::header_index(chunk_x, chunk_z);

                // Allocate an unreferenced hole first, else append past EOF.
                // The chunk's own current sectors are in `taken` (snapshot of
                // the on-disk header), so they cannot be chosen here, and
                // sectors allocated earlier in this batch are reserved in
                // `taken` as soon as they are picked.
                let sector_offset = Self::first_free_run(
                    &taken,
                    u32::from(needed_sectors),
                    complete_eof_sector.max(2),
                )
                .unwrap_or_else(|| {
                    let off = next_append_sector;
                    next_append_sector =
                        next_append_sector.saturating_add(u32::from(needed_sectors));
                    off
                });
                taken.push((
                    sector_offset,
                    sector_offset.saturating_add(u32::from(needed_sectors)),
                ));
                changed_records.push((idx, chunk_x, chunk_z, !fits_inline));
                if sector_offset > 0x00FF_FFFF {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "Anvil region offset exceeds 24 bits",
                    ));
                }

                file.seek(SeekFrom::Start(
                    u64::from(sector_offset) * SECTOR_BYTES as u64,
                ))?;
                file.write_all(&declared_len.to_be_bytes())?;
                file.write_all(&[compression_byte])?;
                file.write_all(stored_payload)?;
                let rem = total_chunk_bytes % SECTOR_BYTES;
                if rem != 0 {
                    file.write_all(&zero_pad[..SECTOR_BYTES - rem])?;
                }

                header[idx] = ((sector_offset >> 16) & 0xFF) as u8;
                header[idx + 1] = ((sector_offset >> 8) & 0xFF) as u8;
                header[idx + 2] = (sector_offset & 0xFF) as u8;
                header[idx + 3] = needed_sectors;
            }

            // Publish ordering: payloads (and the file extension from
            // `set_len` on a new file / appending past EOF) must be durable
            // before the header entries that point at them are written.
            // Payloads were written only to sectors no on-disk entry
            // referenced at batch start, so power loss before this point
            // keeps every old entry pointing at its intact old payload.
            file.sync_all()?;

            // Fault-injection seam: models a writer killed between the
            // payload sync and the header commit. Nothing below has touched
            // the on-disk header yet, so the previous chunk versions must
            // stay readable.
            #[cfg(test)]
            if fault_injection::take_after_payload_sync() {
                return Err(std::io::Error::other("injected fault after payload sync"));
            }

            // The on-disk header is about to change: drop any cached copy
            // now (under the region lock) so that even a failed commit
            // below cannot leave readers serving the stale header. The
            // entry is removed again after the sync and after any
            // truncation, covering every successful-write path.
            invalidate_header_cache(&path);

            // Write only the changed location entries plus their timestamp
            // entries (deduplicated; a chunk repeated in one batch publishes
            // its last payload). Neighbouring entries keep their on-disk
            // bytes, so header damage from a torn write can only affect
            // entries this batch intentionally repoints.
            let now_secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_secs())
                .unwrap_or(0);
            let timestamp = u32::try_from(now_secs).unwrap_or(u32::MAX).to_be_bytes();
            let mut written_indices = std::collections::BTreeSet::new();
            for &(idx, _, _, _) in &changed_records {
                if written_indices.insert(idx) {
                    file.seek(SeekFrom::Start(idx as u64))?;
                    file.write_all(&header[idx..idx + 4])?;
                    file.seek(SeekFrom::Start((HEADER_BYTES / 2 + idx) as u64))?;
                    file.write_all(&timestamp)?;
                }
            }
            // `sync_all`, unlike the previous `flush()` (a no-op on an
            // unbuffered `File`), makes the header update durable before
            // success is reported to callers that clear dirty flags.
            file.sync_all()?;
            // Successful header commit: no cached header may describe the
            // pre-write location entries (a same-length hole-reuse commit
            // might not change `(len, modified)` at all).
            invalidate_header_cache(&path);

            // The header commit above is durable: an external chunk file that
            // the committed header no longer references (the chunk shrank
            // back inline) can now be deleted safely. Only the final write of
            // each chunk in this batch decides.
            let mut final_records: std::collections::BTreeMap<usize, (i32, i32, bool)> =
                std::collections::BTreeMap::new();
            for &(idx, chunk_x, chunk_z, external) in &changed_records {
                final_records.insert(idx, (chunk_x, chunk_z, external));
            }
            for (chunk_x, chunk_z, external) in final_records.into_values() {
                let mcc_path = path
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .join(format!("c.{chunk_x}.{chunk_z}.mcc"));
                if external {
                    // The header is durable: publish the staged external
                    // payload now. Until this rename the old payload remains
                    // the readable version under the new header.
                    if let Some(tmp) = deferred_external.remove(&(chunk_x, chunk_z)) {
                        Self::commit_external_payload(&tmp, &mcc_path)?;
                    }
                    continue;
                }
                // Inline record: the committed header no longer references the
                // external file, so it (and any staged temp) can go.
                if let Some(tmp) = deferred_external.remove(&(chunk_x, chunk_z)) {
                    let _ = std::fs::remove_file(tmp);
                }
                if mcc_path.exists()
                    && let Err(error) = std::fs::remove_file(&mcc_path)
                {
                    tracing::warn!(path = %mcc_path.display(), %error, "failed to remove stale external chunk");
                }
            }

            // Reclaim an unreferenced EOF tail (e.g. the last chunk moved
            // into a hole below its old sectors). Only sectors at or beyond
            // the end of every live entry in the final header are dropped,
            // so truncation can never cut live data; an entry pointing past
            // EOF (corrupt header) makes the computed end exceed the file
            // length and disables truncation. Interior holes stay in place
            // for later batches to reuse and are ignored by readers.
            let live_end_sector = (0..HEADER_BYTES / 2)
                .step_by(4)
                .filter_map(|idx| {
                    let offset = (u32::from(header[idx]) << 16)
                        | (u32::from(header[idx + 1]) << 8)
                        | u32::from(header[idx + 2]);
                    let sectors = u32::from(header[idx + 3]);
                    (offset >= 2 && sectors > 0).then(|| offset + sectors)
                })
                .max()
                .unwrap_or(2);
            let live_end_bytes = u64::from(live_end_sector) * SECTOR_BYTES as u64;
            if live_end_bytes >= HEADER_BYTES as u64 && live_end_bytes < file.metadata()?.len() {
                file.set_len(live_end_bytes)?;
                file.sync_all()?;
                // Truncation changed the file length (possibly within the
                // same timestamp tick as a cached read): drop the cached
                // header again so no reader can validate against the
                // pre-truncation metadata.
                invalidate_header_cache(&path);
            }

            if file_was_empty && let Some(parent) = path.parent() {
                Self::sync_dir_best_effort(parent);
            }
            if !parent_preexisted
                && let Some(grandparent) = path.parent().and_then(|parent| parent.parent())
            {
                Self::sync_dir_best_effort(grandparent);
            }
        }
        Ok(())
    }
}

#[inline]
pub(super) fn set_nibble(arr: &mut [u8; 2048], x: usize, y: usize, z: usize, val: u8) {
    let idx = (y << 8) | (z << 4) | x;
    let byte = idx >> 1;
    let v = val & 0x0F;
    if idx & 1 == 0 {
        arr[byte] = (arr[byte] & 0xF0) | v;
    } else {
        arr[byte] = (arr[byte] & 0x0F) | (v << 4);
    }
}

#[inline]
pub(super) fn get_nibble(arr: &[u8], x: usize, y: usize, z: usize) -> u8 {
    let idx = (y << 8) | (z << 4) | x;
    let b = arr[idx >> 1];
    if idx & 1 == 0 {
        b & 0x0F
    } else {
        (b >> 4) & 0x0F
    }
}

/// Returns block light emission level (`0..=15`) for block `state_id` using `provider`.
#[must_use]
pub fn block_light_emission_with(
    state_id: u16,
    provider: &dyn rad_core::registry_provider::RegistryProvider,
) -> u8 {
    let Some(def) = provider.block_by_state(state_id) else {
        return 0;
    };
    match def.name.as_str() {
        "minecraft:glowstone"
        | "minecraft:lava"
        | "minecraft:fire"
        | "minecraft:sea_lantern"
        | "minecraft:shroomlight"
        | "minecraft:jack_o_lantern"
        | "minecraft:beacon"
        | "minecraft:end_rod"
        | "minecraft:lantern" => 15,
        "minecraft:redstone_lamp" if state_id == def.min_state => 15,
        "minecraft:torch" | "minecraft:wall_torch" | "minecraft:end_portal" => 14,
        "minecraft:nether_portal" => 11,
        "minecraft:soul_torch" | "minecraft:soul_wall_torch" | "minecraft:soul_lantern" => 10,
        "minecraft:redstone_torch" if state_id == def.min_state => 7,
        "minecraft:brewing_stand" => 1,
        _ => 0,
    }
}

/// Returns light opacity (`0` transparent, `1` translucent, `15` opaque) for block `state_id` using `provider`.
#[must_use]
pub fn block_light_opacity_with(
    state_id: u16,
    provider: &dyn rad_core::registry_provider::RegistryProvider,
) -> u8 {
    if state_id == 0 {
        return 0;
    }
    let Some(def) = provider.block_by_state(state_id) else {
        return 15;
    };
    match def.name.as_str() {
        "minecraft:air"
        | "minecraft:cave_air"
        | "minecraft:void_air"
        | "minecraft:glass"
        | "minecraft:torch"
        | "minecraft:wall_torch"
        | "minecraft:redstone_torch"
        | "minecraft:redstone_wire"
        | "minecraft:lever"
        | "minecraft:wheat"
        | "minecraft:fire"
        | "minecraft:nether_portal"
        | "minecraft:end_portal"
        | "minecraft:pink_petals"
        | "minecraft:wildflowers"
        | "minecraft:leaf_litter"
        | "minecraft:bush"
        | "minecraft:firefly_bush"
        | "minecraft:short_dry_grass"
        | "minecraft:tall_dry_grass"
        | "minecraft:cactus_flower"
        | "minecraft:lily_pad"
        | "minecraft:glow_lichen"
        | "minecraft:sculk_vein" => 0,
        "minecraft:water" | "minecraft:ice" | "minecraft:cobweb" => 1,
        name if name.ends_with("_leaves") => 1,
        name if name.ends_with("_glass") || name.ends_with("_pane") => 0,
        _ => {
            // Non-full cubes (grass, flowers, ferns, rails, fences, slabs, stairs, etc.) do not block skylight.
            match rad_version::shapes::block_collision_shape_with(state_id, provider) {
                Some(shape) => {
                    let boxes = shape.as_boxes();
                    if boxes.len() == 1 && boxes[0] == rad_version::shapes::BlockBox::FULL {
                        15
                    } else {
                        0
                    }
                }
                None => 15,
            }
        }
    }
}

/// Precomputed per-block-state light opacity and emission lookup tables (`O(1)` indexing).
#[derive(Debug, Clone)]
pub struct LightTables {
    opacity: Vec<u8>,
    emission: Vec<u8>,
    /// Number of entries in the `minecraft:worldgen/biome` registry.
    /// Used for direct-palette biome encoding (bits per entry = ceil(log2(biome_registry_size))).
    pub biome_registry_size: usize,
}

impl LightTables {
    /// Builds lookup tables covering all block states registered in `provider` (up to `32768`).
    #[must_use]
    pub fn from_provider(provider: &dyn rad_core::registry_provider::RegistryProvider) -> Self {
        const TABLE_LEN: usize = 32_768;
        let mut opacity = Vec::with_capacity(TABLE_LEN);
        let mut emission = Vec::with_capacity(TABLE_LEN);
        for raw in 0..TABLE_LEN {
            let state = raw as u16;
            opacity.push(block_light_opacity_with(state, provider));
            emission.push(block_light_emission_with(state, provider));
        }
        let biome_registry_size = provider
            .biome_names()
            .map(|names| names.len())
            .unwrap_or(64); // Vanilla default fallback
        Self {
            opacity,
            emission,
            biome_registry_size,
        }
    }

    /// Returns precomputed light opacity (`0`, `1`, or `15`) for `state_id`.
    #[inline]
    #[must_use]
    pub fn opacity(&self, state_id: u16) -> u8 {
        self.opacity
            .get(usize::from(state_id))
            .copied()
            .unwrap_or(15)
    }

    /// Returns precomputed light emission (`0..=15`) for `state_id`.
    #[inline]
    #[must_use]
    pub fn emission(&self, state_id: u16) -> u8 {
        self.emission
            .get(usize::from(state_id))
            .copied()
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod storage_boundary_tests {
    use super::*;
    static NEXT_DIRECTORY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn temporary_world() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "radbyte-region-review-{}-{}-{}",
            std::process::id(),
            NEXT_DIRECTORY.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(path.join("region")).unwrap();
        path
    }

    #[test]
    fn rejects_payload_crossing_sector_and_zero_declared_length() {
        let world = temporary_world();
        let path = AnvilRegion::region_path(&world, 0, 0);
        let mut bytes = vec![0; HEADER_BYTES + 2 * SECTOR_BYTES];
        bytes[2] = 2;
        bytes[3] = 1;
        bytes[HEADER_BYTES..HEADER_BYTES + 4].copy_from_slice(&4093u32.to_be_bytes());
        bytes[HEADER_BYTES + 4] = 2;
        std::fs::write(&path, &bytes).unwrap();
        assert!(AnvilRegion::read_chunk_payload_checked(&world, 0, 0).is_err());
        bytes[HEADER_BYTES..HEADER_BYTES + 4].fill(0);
        std::fs::write(&path, &bytes).unwrap();
        assert!(AnvilRegion::read_chunk_payload_checked(&world, 0, 0).is_err());
        std::fs::remove_dir_all(world).unwrap();
    }

    #[test]
    fn appends_after_partial_sector_without_overwriting_existing_bytes() {
        let world = temporary_world();
        AnvilRegion::write_chunk_payload(&world, 0, 0, b"first").unwrap();
        let path = AnvilRegion::region_path(&world, 0, 0);
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(&[0xAB]).unwrap();
        drop(file);
        AnvilRegion::write_chunk_payload(&world, 1, 0, b"second").unwrap();
        assert_eq!(
            std::fs::read(&path).unwrap()[HEADER_BYTES + SECTOR_BYTES],
            0xAB
        );
        assert_eq!(
            AnvilRegion::read_chunk_payload_checked(&world, 0, 0)
                .unwrap()
                .unwrap(),
            b"first"
        );
        assert_eq!(
            AnvilRegion::read_chunk_payload_checked(&world, 1, 0)
                .unwrap()
                .unwrap(),
            b"second"
        );
        std::fs::remove_dir_all(world).unwrap();
    }

    // Behavioural coverage for the write paths that now sync before/after the
    // header update: fresh directory + file creation, growth relocation to
    // appended sectors, and free-sector reuse on shrink. Durability / fsync
    // ordering itself has no unit-test seam and is deliberately not asserted
    // here; the companion test below asserts the observable invariant that a
    // rewrite never touches the sectors the old header entry points at.
    #[test]
    fn write_path_covers_create_grow_and_free_sector_reuse() {
        // Unlike `temporary_world`, nothing exists yet: create_dir_all and
        // new-file creation (plus best-effort directory sync) are exercised.
        let world = std::env::temp_dir().join(format!(
            "radbyte-region-fresh-{}-{}-{}",
            std::process::id(),
            NEXT_DIRECTORY.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = AnvilRegion::region_path(&world, 0, 0);

        AnvilRegion::write_chunk_payload(&world, 0, 0, b"first").unwrap();
        assert_eq!(
            AnvilRegion::read_chunk_payload_checked(&world, 0, 0)
                .unwrap()
                .unwrap(),
            b"first"
        );

        // Grow past the existing single sector: payload + 5-byte prefix needs
        // 2 sectors, so the chunk relocates to appended sectors (header first,
        // then 1 abandoned sector, then 2 new sectors = 5 sectors total).
        let big = vec![b'x'; SECTOR_BYTES];
        AnvilRegion::write_chunk_payload(&world, 0, 0, &big).unwrap();
        assert_eq!(
            AnvilRegion::read_chunk_payload_checked(&world, 0, 0)
                .unwrap()
                .unwrap(),
            big
        );
        assert_eq!(
            std::fs::metadata(&path).unwrap().len() as usize,
            HEADER_BYTES + 3 * SECTOR_BYTES
        );

        // Shrink back to one sector: the replacement reuses the sector the
        // growth relocation abandoned (now an unreferenced hole) instead of
        // the chunk's live sectors, and the orphaned tail sectors beyond the
        // last live entry are truncated after the header commit.
        AnvilRegion::write_chunk_payload(&world, 0, 0, b"small").unwrap();
        assert_eq!(
            AnvilRegion::read_chunk_payload_checked(&world, 0, 0)
                .unwrap()
                .unwrap(),
            b"small"
        );
        assert_eq!(
            std::fs::metadata(&path).unwrap().len() as usize,
            HEADER_BYTES + SECTOR_BYTES
        );
        std::fs::remove_dir_all(world).unwrap();
    }

    // Crash-safety invariant observable without power-loss injection: a
    // rewrite must leave the previous version's sectors byte-identical (so a
    // crash before the header commit still reads the old payload) and must
    // repoint the header entry at different sectors. Covers grow, shrink,
    // and interleaved rewrites of several chunks in one region file.
    #[test]
    fn rewrites_preserve_old_sectors_and_read_back_latest() {
        let world = temporary_world();
        let path = AnvilRegion::region_path(&world, 0, 0);
        let entry_range = |bytes: &[u8], cx: i32, cz: i32| {
            let idx = AnvilRegion::header_index(cx, cz);
            let offset = ((u32::from(bytes[idx]) << 16)
                | (u32::from(bytes[idx + 1]) << 8)
                | u32::from(bytes[idx + 2])) as usize;
            let sectors = bytes[idx + 3] as usize;
            (
                offset * SECTOR_BYTES..(offset + sectors) * SECTOR_BYTES,
                offset,
            )
        };
        let assert_latest = |expected: &[(i32, i32, &[u8])]| {
            for &(cx, cz, payload) in expected {
                assert_eq!(
                    AnvilRegion::read_chunk_payload_checked(&world, cx, cz)
                        .unwrap()
                        .unwrap(),
                    payload,
                    "chunk ({cx}, {cz})"
                );
            }
        };

        AnvilRegion::write_chunk_payload(&world, 0, 0, b"alpha-v1").unwrap();
        AnvilRegion::write_chunk_payload(&world, 1, 0, b"beta-v1").unwrap();
        AnvilRegion::write_chunk_payload(&world, 2, 0, b"gamma-v1").unwrap();

        // Grow (0,0) past its single sector: old sector bytes must survive.
        let before = std::fs::read(&path).unwrap();
        let (old_range, old_offset) = entry_range(&before, 0, 0);
        let alpha_v2 = vec![b'y'; SECTOR_BYTES];
        AnvilRegion::write_chunk_payload(&world, 0, 0, &alpha_v2).unwrap();
        let after = std::fs::read(&path).unwrap();
        assert_eq!(&after[old_range.clone()], &before[old_range]);
        assert_ne!(entry_range(&after, 0, 0).1, old_offset);
        assert_latest(&[
            (0, 0, &alpha_v2[..]),
            (1, 0, b"beta-v1"),
            (2, 0, b"gamma-v1"),
        ]);

        // Shrink (0,0) again: reads back the small payload (the replacement
        // lands in the hole the growth abandoned; the now-unreferenced tail
        // may then be truncated after the header commit, so byte-level
        // preservation is only asserted for the still-referenced case above).
        AnvilRegion::write_chunk_payload(&world, 0, 0, b"alpha-v3").unwrap();
        assert_latest(&[(0, 0, b"alpha-v3"), (1, 0, b"beta-v1"), (2, 0, b"gamma-v1")]);

        // Interleave rewrites of the other chunks (grow and shrink) and
        // confirm every chunk still reads back its latest payload.
        let beta_v2 = vec![b'z'; SECTOR_BYTES + 1];
        AnvilRegion::write_chunk_payload(&world, 1, 0, &beta_v2).unwrap();
        AnvilRegion::write_chunk_payload(&world, 2, 0, b"gamma-v2").unwrap();
        AnvilRegion::write_chunk_payload(&world, 0, 0, &alpha_v2).unwrap();
        assert_latest(&[
            (0, 0, &alpha_v2[..]),
            (1, 0, &beta_v2[..]),
            (2, 0, b"gamma-v2"),
        ]);
        AnvilRegion::write_chunk_payload(&world, 1, 0, b"beta-v3").unwrap();
        assert_latest(&[
            (0, 0, &alpha_v2[..]),
            (1, 0, b"beta-v3"),
            (2, 0, b"gamma-v2"),
        ]);
        std::fs::remove_dir_all(world).unwrap();
    }

    #[test]
    fn batch_write_spans_multiple_region_files() {
        let world = temporary_world();
        let batch: [(i32, i32, &[u8]); 3] = [
            (0, 0, &b"alpha"[..]),
            (1, 0, &b"beta"[..]),
            (32, 0, &b"gamma"[..]),
        ];
        AnvilRegion::write_subdir_chunk_payload_batch(&world, "region", &batch).unwrap();
        for (cx, cz, payload) in batch {
            assert_eq!(
                AnvilRegion::read_chunk_payload_checked(&world, cx, cz)
                    .unwrap()
                    .unwrap(),
                payload
            );
        }
        std::fs::remove_dir_all(world).unwrap();
    }

    #[test]
    fn header_cache_invalidates_after_rewrite_with_changed_length() {
        let world = temporary_world();
        AnvilRegion::write_chunk_payload(&world, 0, 0, b"first-version").unwrap();
        // First read populates the metadata-validated header cache.
        assert_eq!(
            AnvilRegion::read_chunk_payload_checked(&world, 0, 0)
                .unwrap()
                .unwrap(),
            b"first-version"
        );
        // A second chunk in the same region file changes the file length,
        // so the cached header must be revalidated (and re-read) rather
        // than serving the stale entry: with a stale header the new chunk
        // would be reported absent and the old chunk's sector could be
        // misread.
        AnvilRegion::write_chunk_payload(&world, 1, 0, b"second-chunk-payload").unwrap();
        assert_eq!(
            AnvilRegion::read_chunk_payload_checked(&world, 0, 0)
                .unwrap()
                .unwrap(),
            b"first-version"
        );
        assert_eq!(
            AnvilRegion::read_chunk_payload_checked(&world, 1, 0)
                .unwrap()
                .unwrap(),
            b"second-chunk-payload"
        );
        // Growing (0,0) past one sector relocates it to appended sectors
        // and changes the file length again; the read must follow the new
        // header entry, not the cached one.
        let big = vec![b'y'; SECTOR_BYTES];
        AnvilRegion::write_chunk_payload(&world, 0, 0, &big).unwrap();
        assert_eq!(
            AnvilRegion::read_chunk_payload_checked(&world, 0, 0)
                .unwrap()
                .unwrap(),
            big
        );
        assert_eq!(
            AnvilRegion::read_chunk_payload_checked(&world, 1, 0)
                .unwrap()
                .unwrap(),
            b"second-chunk-payload"
        );
        std::fs::remove_dir_all(world).unwrap();
    }

    // Concurrent same-process writers (the `save_all` batch writer vs the
    // synchronous eviction flush shape): four threads hammer one region
    // file, each owning a distinct chunk and all rewriting one shared
    // chunk with mixed-size payloads (forcing appends, relocations and
    // hole reuse). One thread goes through the batch API while the
    // others use single-chunk writes. After joining, every distinct
    // chunk must hold its owner's last payload, the shared chunk must
    // hold exactly one written version (never a torn mix), and
    // `read_all_payloads_from_file` must parse every present chunk.
    #[test]
    fn concurrent_writers_same_region_never_tear_payloads() {
        fn make_payload(shared: bool, thread: usize, iteration: usize) -> Vec<u8> {
            let size = match iteration % 3 {
                0 => SECTOR_BYTES + 17 + thread,
                1 => 53,
                _ => SECTOR_BYTES / 2,
            };
            let prefix = format!(
                "{}-{thread}-{iteration}-",
                if shared { "shared" } else { "distinct" }
            );
            let fill = b'a' + (((thread * 7 + iteration) % 26) as u8);
            let mut payload = prefix.into_bytes();
            payload.resize(size, fill);
            payload
        }

        let world = temporary_world();
        const THREADS: usize = 4;
        const ITERATIONS: usize = 12;
        const SHARED: (i32, i32) = (8, 0);

        let shared_versions: Vec<Vec<u8>> = (0..THREADS)
            .flat_map(|thread| {
                (0..ITERATIONS).map(move |iteration| make_payload(true, thread, iteration))
            })
            .collect();

        std::thread::scope(|scope| {
            for thread in 0..THREADS {
                let world = &world;
                scope.spawn(move || {
                    for iteration in 0..ITERATIONS {
                        let distinct = make_payload(false, thread, iteration);
                        let shared = make_payload(true, thread, iteration);
                        if thread == THREADS - 1 {
                            AnvilRegion::write_subdir_chunk_payload_batch(
                                world,
                                "region",
                                &[
                                    (thread as i32, 0, &distinct[..]),
                                    (SHARED.0, SHARED.1, &shared[..]),
                                ],
                            )
                            .unwrap();
                        } else {
                            AnvilRegion::write_chunk_payload(world, thread as i32, 0, &distinct)
                                .unwrap();
                            AnvilRegion::write_chunk_payload(world, SHARED.0, SHARED.1, &shared)
                                .unwrap();
                        }
                    }
                });
            }
        });

        // Distinct chunks have a single writer: the final read (through
        // the header cache) must be that writer's last payload exactly.
        for thread in 0..THREADS {
            assert_eq!(
                AnvilRegion::read_chunk_payload_checked(&world, thread as i32, 0)
                    .unwrap()
                    .unwrap(),
                make_payload(false, thread, ITERATIONS - 1),
                "distinct chunk written by thread {thread}"
            );
        }
        // The contended chunk must be byte-identical to one written
        // version — a torn/interleaved write would match none of them.
        let shared_final = AnvilRegion::read_chunk_payload_checked(&world, SHARED.0, SHARED.1)
            .unwrap()
            .unwrap();
        assert!(
            shared_versions.contains(&shared_final),
            "shared chunk read back a torn payload (len {})",
            shared_final.len()
        );

        // Header consistency over the whole file: every present entry
        // parses and every payload is an intact written version.
        let path = AnvilRegion::region_path(&world, 0, 0);
        let all = AnvilRegion::read_all_payloads_from_file(&path);
        assert_eq!(all.len(), THREADS + 1, "present chunk count");
        let mut allowed = shared_versions.clone();
        for thread in 0..THREADS {
            allowed.push(make_payload(false, thread, ITERATIONS - 1));
        }
        for payload in &all {
            assert!(
                allowed.contains(payload),
                "read_all_payloads_from_file returned a torn payload (len {})",
                payload.len()
            );
        }
        for thread in 0..THREADS {
            assert!(
                all.contains(&make_payload(false, thread, ITERATIONS - 1)),
                "read_all_payloads_from_file missing distinct chunk {thread} final payload"
            );
        }
        assert!(all.contains(&shared_final));
        std::fs::remove_dir_all(world).unwrap();
    }

    // Hole reuse must be visible to the cache-backed read path: after A
    // shrinks out of its large sectors, B is written into the resulting
    // hole (file length unchanged, so `(len, modified)` validation alone
    // could serve the pre-B cached header on a coarse timestamp tick).
    // Every read below goes through `read_chunk_payload_checked`, i.e.
    // the header cache, and must observe the new layout.
    #[test]
    fn hole_reuse_reread_uses_fresh_header_not_cache() {
        let world = temporary_world();
        let path = AnvilRegion::region_path(&world, 0, 0);
        let entry_offset = |bytes: &[u8], cx: i32, cz: i32| -> usize {
            let idx = AnvilRegion::header_index(cx, cz);
            ((u32::from(bytes[idx]) << 16)
                | (u32::from(bytes[idx + 1]) << 8)
                | u32::from(bytes[idx + 2])) as usize
        };
        let assert_reads = |expected_a: &[u8], expected_b: Option<&[u8]>| {
            assert_eq!(
                AnvilRegion::read_chunk_payload_checked(&world, 0, 0)
                    .unwrap()
                    .unwrap()
                    .as_slice(),
                expected_a,
                "chunk A"
            );
            if let Some(expected_b) = expected_b {
                assert_eq!(
                    AnvilRegion::read_chunk_payload_checked(&world, 1, 0)
                        .unwrap()
                        .unwrap()
                        .as_slice(),
                    expected_b,
                    "chunk B"
                );
            }
        };

        // A large (2 sectors), then read it so the header cache holds the
        // entry pointing at those sectors.
        let large_a = vec![b'A'; SECTOR_BYTES + 100];
        AnvilRegion::write_chunk_payload(&world, 0, 0, &large_a).unwrap();
        assert_reads(&large_a, None);
        let hole_offset = entry_offset(&std::fs::read(&path).unwrap(), 0, 0);

        // Rewrite A small: the replacement appends past EOF (live sectors
        // are never overwritten), leaving A's old 2 sectors as a hole.
        // A stale cached header would still read back the large payload.
        let small_a = b"a-small".to_vec();
        AnvilRegion::write_chunk_payload(&world, 0, 0, &small_a).unwrap();
        assert_reads(&small_a, None);
        let len_before_b = std::fs::metadata(&path).unwrap().len();

        // Write B with a 2-sector payload sized to the hole: it must land
        // at the hole start (not append), so the file length is unchanged
        // and only the invalidated cache can reveal B's new entry.
        let payload_b = vec![b'B'; SECTOR_BYTES + 904];
        AnvilRegion::write_chunk_payload(&world, 1, 0, &payload_b).unwrap();
        assert_eq!(
            entry_offset(&std::fs::read(&path).unwrap(), 1, 0),
            hole_offset,
            "B should reuse A's abandoned hole"
        );
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            len_before_b,
            "hole reuse must not grow the file"
        );
        assert_reads(&small_a, Some(&payload_b));
        let all = AnvilRegion::read_all_payloads_from_file(&path);
        assert_eq!(all.len(), 2);
        assert!(all.contains(&small_a));
        assert!(all.contains(&payload_b));

        // Churn once more: growing B relocates it to appended sectors
        // (new hole at the old offset), and rewriting A large reuses that
        // hole. Both reads must still resolve through the fresh header.
        let payload_b2 = vec![b'C'; SECTOR_BYTES + 10];
        AnvilRegion::write_chunk_payload(&world, 1, 0, &payload_b2).unwrap();
        assert_reads(&small_a, Some(&payload_b2));
        let large_a2 = vec![b'D'; SECTOR_BYTES + 10];
        AnvilRegion::write_chunk_payload(&world, 0, 0, &large_a2).unwrap();
        assert_eq!(
            entry_offset(&std::fs::read(&path).unwrap(), 0, 0),
            hole_offset,
            "A's rewrite should reuse the hole B vacated"
        );
        assert_reads(&large_a2, Some(&payload_b2));
        let all = AnvilRegion::read_all_payloads_from_file(&path);
        assert_eq!(all.len(), 2);
        assert!(all.contains(&large_a2));
        assert!(all.contains(&payload_b2));
        std::fs::remove_dir_all(world).unwrap();
    }

    #[test]
    fn refuses_to_overwrite_truncated_region_header() {
        let world = temporary_world();
        let path = AnvilRegion::region_path(&world, 0, 0);
        std::fs::write(&path, b"existing-damaged-header").unwrap();
        assert!(AnvilRegion::write_chunk_payload(&world, 0, 0, b"chunk").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"existing-damaged-header");
        std::fs::remove_dir_all(world).unwrap();
    }

    fn read_dir_count(dir: &Path) -> usize {
        std::fs::read_dir(dir).map_or(0, |entries| entries.count())
    }

    fn entry_parts(bytes: &[u8], cx: i32, cz: i32) -> (u32, u32) {
        let idx = AnvilRegion::header_index(cx, cz);
        let offset = (u32::from(bytes[idx]) << 16)
            | (u32::from(bytes[idx + 1]) << 8)
            | u32::from(bytes[idx + 2]);
        (offset, u32::from(bytes[idx + 3]))
    }

    fn set_entry(bytes: &mut [u8], cx: i32, cz: i32, offset: u32, sectors: u8) {
        let idx = AnvilRegion::header_index(cx, cz);
        bytes[idx] = ((offset >> 16) & 0xFF) as u8;
        bytes[idx + 1] = ((offset >> 8) & 0xFF) as u8;
        bytes[idx + 2] = (offset & 0xFF) as u8;
        bytes[idx + 3] = sectors;
    }

    /// Builds a one-record region file with an explicit compression id.
    fn craft_region(world: &Path, compression: u8, payload: &[u8]) -> PathBuf {
        let path = AnvilRegion::region_path(world, 0, 0);
        let sectors = (5 + payload.len()).div_ceil(SECTOR_BYTES).max(1);
        let mut bytes = vec![0u8; HEADER_BYTES + sectors * SECTOR_BYTES];
        set_entry(&mut bytes, 0, 0, 2, u8::try_from(sectors).unwrap());
        bytes[HEADER_BYTES..HEADER_BYTES + 4]
            .copy_from_slice(&u32::try_from(1 + payload.len()).unwrap().to_be_bytes());
        bytes[HEADER_BYTES + 4] = compression;
        bytes[HEADER_BYTES + 5..HEADER_BYTES + 5 + payload.len()].copy_from_slice(payload);
        std::fs::write(&path, &bytes).unwrap();
        invalidate_header_cache(&path);
        path
    }

    fn zlib_decode(payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        ZlibDecoder::new(payload).read_to_end(&mut out).unwrap();
        out
    }

    #[test]
    fn crash_between_payload_sync_and_header_commit_keeps_old_chunk() {
        let world = temporary_world();
        let path = AnvilRegion::region_path(&world, 0, 0);
        AnvilRegion::write_chunk_payload(&world, 0, 0, b"old-version").unwrap();
        let before = std::fs::read(&path).unwrap();

        fault_injection::arm_after_payload_sync();
        let big = vec![b'n'; SECTOR_BYTES];
        let error = AnvilRegion::write_chunk_payload(&world, 0, 0, &big).unwrap_err();
        assert!(error.to_string().contains("injected fault"));

        // The header was never rewritten: the old chunk stays readable from
        // its untouched sectors and the location table is byte-identical.
        let after = std::fs::read(&path).unwrap();
        assert_eq!(after[..HEADER_BYTES], before[..HEADER_BYTES]);
        assert_eq!(
            AnvilRegion::read_chunk_payload_checked(&world, 0, 0)
                .unwrap()
                .unwrap(),
            b"old-version"
        );

        // A full run afterwards publishes the new payload.
        AnvilRegion::write_chunk_payload(&world, 0, 0, &big).unwrap();
        assert_eq!(
            AnvilRegion::read_chunk_payload_checked(&world, 0, 0)
                .unwrap()
                .unwrap(),
            big
        );
        std::fs::remove_dir_all(world).unwrap();
    }

    #[test]
    fn external_chunk_roundtrip_and_stale_delete() {
        let world = temporary_world();
        let path = AnvilRegion::region_path(&world, 0, 0);
        let mcc = path.parent().unwrap().join("c.0.0.mcc");
        // Over 255 sectors forces the external `.mcc` format.
        let big: Vec<u8> = (0..1_100_000u32).map(|i| (i % 251) as u8).collect();
        AnvilRegion::write_chunk_payload(&world, 0, 0, &big).unwrap();
        assert!(mcc.exists(), "oversized chunk must be stored externally");
        assert_eq!(
            AnvilRegion::read_chunk_payload_checked(&world, 0, 0)
                .unwrap()
                .unwrap(),
            big
        );
        // The in-region stub carries the external bit in its compression byte.
        let bytes = std::fs::read(&path).unwrap();
        let (offset, _) = entry_parts(&bytes, 0, 0);
        assert_eq!(bytes[offset as usize * SECTOR_BYTES + 4], 0x82);
        // The whole-file scan follows the external file too.
        assert_eq!(AnvilRegion::read_all_payloads_from_file(&path), vec![big]);
        // Rewriting small publishes inline and removes the stale external file.
        AnvilRegion::write_chunk_payload(&world, 0, 0, b"small").unwrap();
        assert!(
            !mcc.exists(),
            "stale external chunk must be deleted after the header commit"
        );
        assert_eq!(
            AnvilRegion::read_chunk_payload_checked(&world, 0, 0)
                .unwrap()
                .unwrap(),
            b"small"
        );
        std::fs::remove_dir_all(world).unwrap();
    }

    #[test]
    fn reads_every_known_compression_id_and_reports_unknown() {
        let world = temporary_world();
        let raw = b"same-nbt-bytes";
        let gzip = {
            let mut enc = flate2::write::GzEncoder::new(Vec::new(), Compression::fast());
            enc.write_all(raw).unwrap();
            enc.finish().unwrap()
        };
        let zlib = {
            let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
            enc.write_all(raw).unwrap();
            enc.finish().unwrap()
        };
        // Literal-only LZ4 block: token with literal length in the high nibble.
        let lz4 = {
            let mut block = vec![u8::try_from(raw.len()).unwrap() << 4];
            block.extend_from_slice(raw);
            block
        };
        for (compression, payload) in [
            (COMPRESSION_GZIP, gzip),
            (COMPRESSION_ZLIB, zlib.clone()),
            (COMPRESSION_NONE, raw.to_vec()),
            (COMPRESSION_LZ4, lz4),
        ] {
            craft_region(&world, compression, &payload);
            let read = AnvilRegion::read_chunk_payload_checked(&world, 0, 0)
                .unwrap()
                .unwrap();
            assert_eq!(zlib_decode(&read), raw, "compression id {compression}");
        }
        // External bit plus zlib in the external file.
        let path = AnvilRegion::region_path(&world, 0, 0);
        let mut bytes = vec![0u8; HEADER_BYTES + SECTOR_BYTES];
        set_entry(&mut bytes, 0, 0, 2, 1);
        bytes[HEADER_BYTES..HEADER_BYTES + 4].copy_from_slice(&1u32.to_be_bytes());
        bytes[HEADER_BYTES + 4] = EXTERNAL_CHUNK_FLAG | COMPRESSION_ZLIB;
        std::fs::write(&path, &bytes).unwrap();
        invalidate_header_cache(&path);
        std::fs::write(path.parent().unwrap().join("c.0.0.mcc"), &zlib).unwrap();
        let read = AnvilRegion::read_chunk_payload_checked(&world, 0, 0)
            .unwrap()
            .unwrap();
        assert_eq!(zlib_decode(&read), raw);
        // Unknown id: corrupt branch with a quarantined raw copy, never a panic.
        craft_region(&world, 9, b"whatever");
        assert!(AnvilRegion::read_chunk_payload_checked(&world, 0, 0).is_err());
        assert_eq!(read_dir_count(&world.join("unreadable")), 1);
        std::fs::remove_dir_all(world).unwrap();
    }

    #[test]
    fn short_final_sector_is_zero_filled_but_a_full_missing_sector_is_rejected() {
        let world = temporary_world();
        let path = AnvilRegion::region_path(&world, 0, 0);
        let first = vec![b'A'; 100];
        let second = vec![b'B'; 2 * SECTOR_BYTES];
        AnvilRegion::write_chunk_payload(&world, 0, 0, &first).unwrap();
        AnvilRegion::write_chunk_payload(&world, 1, 0, &second).unwrap();
        let full_len = std::fs::metadata(&path).unwrap().len();
        let sectors = (5 + second.len()).div_ceil(SECTOR_BYTES);
        let padding = sectors * SECTOR_BYTES - (5 + second.len());
        let cut = u64::try_from(padding + 100).unwrap();
        OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(full_len - cut)
            .unwrap();
        invalidate_header_cache(&path);
        assert_eq!(
            AnvilRegion::read_chunk_payload_checked(&world, 0, 0)
                .unwrap()
                .unwrap(),
            first
        );
        let short = AnvilRegion::read_chunk_payload_checked(&world, 1, 0)
            .unwrap()
            .unwrap();
        assert_eq!(&short[..short.len() - 100], &second[..second.len() - 100]);
        assert!(short[short.len() - 100..].iter().all(|&b| b == 0));
        // Short by a whole sector more: the tail no longer fits the final
        // sector, so the record is rejected.
        OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(full_len - cut - SECTOR_BYTES as u64)
            .unwrap();
        invalidate_header_cache(&path);
        assert!(AnvilRegion::read_chunk_payload_checked(&world, 1, 0).is_err());
        std::fs::remove_dir_all(world).unwrap();
    }

    #[test]
    fn overlapping_header_entries_are_quarantined_and_never_overwritten() {
        let world = temporary_world();
        let path = AnvilRegion::region_path(&world, 0, 0);
        let mut bytes = vec![0u8; HEADER_BYTES + 6 * SECTOR_BYTES];
        for byte in &mut bytes[HEADER_BYTES..HEADER_BYTES + 4 * SECTOR_BYTES] {
            *byte = 0x5A;
        }
        set_entry(&mut bytes, 0, 0, 2, 3);
        set_entry(&mut bytes, 1, 0, 3, 3);
        std::fs::write(&path, &bytes).unwrap();
        invalidate_header_cache(&path);

        assert!(AnvilRegion::read_chunk_payload_checked(&world, 0, 0).is_err());
        assert_eq!(read_dir_count(&world.join("unreadable")), 1);
        // Re-reading the same record stores no second copy.
        assert!(AnvilRegion::read_chunk_payload_checked(&world, 0, 0).is_err());
        assert_eq!(read_dir_count(&world.join("unreadable")), 1);

        // A write to another chunk appends outside both overlapping ranges.
        AnvilRegion::write_chunk_payload(&world, 2, 0, b"fresh").unwrap();
        let after = std::fs::read(&path).unwrap();
        assert_eq!(
            &after[HEADER_BYTES..HEADER_BYTES + 4 * SECTOR_BYTES],
            &bytes[HEADER_BYTES..HEADER_BYTES + 4 * SECTOR_BYTES]
        );
        std::fs::remove_dir_all(world).unwrap();
    }

    #[test]
    fn corrupt_records_are_quarantined_once_and_other_chunks_still_load() {
        let world = temporary_world();
        let path = AnvilRegion::region_path(&world, 0, 0);
        AnvilRegion::write_chunk_payload(&world, 0, 0, b"healthy").unwrap();
        AnvilRegion::write_chunk_payload(&world, 1, 0, b"corrupt-me").unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        let (offset, _) = entry_parts(&bytes, 1, 0);
        bytes[offset as usize * SECTOR_BYTES + 4] = 9; // unknown compression id
        std::fs::write(&path, &bytes).unwrap();
        invalidate_header_cache(&path);

        for _ in 0..2 {
            assert!(AnvilRegion::read_chunk_payload_checked(&world, 1, 0).is_err());
        }
        assert_eq!(
            read_dir_count(&world.join("unreadable")),
            1,
            "the same corrupt record must be stored once"
        );
        assert_eq!(
            AnvilRegion::read_chunk_payload_checked(&world, 0, 0)
                .unwrap()
                .unwrap(),
            b"healthy"
        );
        std::fs::remove_dir_all(world).unwrap();
    }

    #[test]
    fn commit_updates_only_saved_chunks_timestamp() {
        let world = temporary_world();
        let path = AnvilRegion::region_path(&world, 0, 0);
        AnvilRegion::write_chunk_payload(&world, 0, 0, b"a").unwrap();
        AnvilRegion::write_chunk_payload(&world, 1, 0, b"b").unwrap();
        let idx_a = AnvilRegion::header_index(0, 0);
        let idx_b = AnvilRegion::header_index(1, 0);
        // Pin sentinels so "unchanged" and "refreshed" are both observable
        // without wall-clock sleeps.
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[HEADER_BYTES / 2 + idx_a..][..4].copy_from_slice(&1111u32.to_be_bytes());
        bytes[HEADER_BYTES / 2 + idx_b..][..4].copy_from_slice(&2222u32.to_be_bytes());
        std::fs::write(&path, &bytes).unwrap();
        invalidate_header_cache(&path);

        AnvilRegion::write_chunk_payload(&world, 0, 0, b"a2").unwrap();
        let after = std::fs::read(&path).unwrap();
        let stamp = |idx: usize| {
            u32::from_be_bytes(after[HEADER_BYTES / 2 + idx..][..4].try_into().unwrap())
        };
        assert_ne!(stamp(idx_a), 1111, "saved chunk must get a fresh timestamp");
        assert_eq!(stamp(idx_b), 2222, "unsaved entries keep their timestamp");
        std::fs::remove_dir_all(world).unwrap();
    }

    // Checked-in fixtures generated by independent encoders (flate2 for
    // gzip/zlib, lz4_flex for the raw LZ4 block), one per compression id the
    // reader accepts, all wrapping the same small NBT compound. This proves
    // the decode path against foreign encoders instead of only against
    // blocks this test file produced itself.
    // The provenance gate forbids compile-time embedding, so fixtures are
    // read at runtime from the crate source tree (they ship with the tests).
    fn fixture(name: &str) -> Vec<u8> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/world_core/anvil/fixtures")
            .join(name);
        std::fs::read(&path).unwrap_or_else(|e| panic!("read fixture {}: {e}", path.display()))
    }

    #[test]
    fn checked_in_compression_fixtures_decode_to_the_same_payload() {
        let raw = fixture("record_payload.raw");
        for (compression, name) in [
            (COMPRESSION_GZIP, "record_gzip.bin"),
            (COMPRESSION_ZLIB, "record_zlib.bin"),
            (COMPRESSION_NONE, "record_none.bin"),
            (COMPRESSION_LZ4, "record_lz4.bin"),
        ] {
            let fixture = fixture(name);
            let world = temporary_world();
            craft_region(&world, compression, &fixture);
            let read = AnvilRegion::read_chunk_payload_checked(&world, 0, 0)
                .unwrap()
                .unwrap();
            assert_eq!(zlib_decode(&read), raw, "compression id {compression}");
            std::fs::remove_dir_all(world).unwrap();
        }
    }

    // Rewriting an external chunk must not replace the payload the on-disk
    // header still points at until the header commit is durable: a crash in
    // between keeps the old chunk readable (R1 for external records).
    #[test]
    fn external_rewrite_keeps_old_payload_until_header_commit() {
        let world = temporary_world();
        let path = AnvilRegion::region_path(&world, 0, 0);
        let mcc = path.parent().unwrap().join("c.0.0.mcc");
        let old: Vec<u8> = (0..1_100_000u32).map(|i| (i % 251) as u8).collect();
        AnvilRegion::write_chunk_payload(&world, 0, 0, &old).unwrap();
        assert!(mcc.exists(), "oversized chunk must be stored externally");

        fault_injection::arm_after_payload_sync();
        let new: Vec<u8> = (0..1_100_000u32).map(|i| (i % 241) as u8).collect();
        assert!(AnvilRegion::write_chunk_payload(&world, 0, 0, &new).is_err());

        // Header not committed and the old external payload untouched: the
        // previous chunk version is still readable byte-identically.
        assert_eq!(
            AnvilRegion::read_chunk_payload_checked(&world, 0, 0)
                .unwrap()
                .unwrap(),
            old
        );
        // A full run afterwards publishes the new payload.
        AnvilRegion::write_chunk_payload(&world, 0, 0, &new).unwrap();
        assert_eq!(
            AnvilRegion::read_chunk_payload_checked(&world, 0, 0)
                .unwrap()
                .unwrap(),
            new
        );
        std::fs::remove_dir_all(world).unwrap();
    }

    /// R10: creating a region file and its subdirectory must sync the
    /// containing directories where the OS supports directory handles.
    /// Windows cannot open directories through `std`, which is the
    /// documented platform limit, so this only runs on Unix.
    #[cfg(unix)]
    #[test]
    fn creating_a_region_file_syncs_its_directories_on_unix() {
        let world = std::env::temp_dir().join(format!(
            "radbyte-region-dirsync-{}-{}-{}",
            std::process::id(),
            NEXT_DIRECTORY.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let before = super::dir_sync_probe::count();
        AnvilRegion::write_chunk_payload(&world, 0, 0, b"dir-sync").unwrap();
        let after = super::dir_sync_probe::count();
        assert!(
            after > before,
            "creating the region file/subdirectory must sync their directories"
        );
        std::fs::remove_dir_all(world).unwrap();
    }

    #[test]
    fn full_scan_quarantines_corrupt_records() {
        let world = temporary_world();
        let path = AnvilRegion::region_path(&world, 0, 0);
        AnvilRegion::write_chunk_payload(&world, 0, 0, b"healthy").unwrap();
        AnvilRegion::write_chunk_payload(&world, 1, 0, b"corrupt-me").unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        let (offset, _) = entry_parts(&bytes, 1, 0);
        bytes[offset as usize * SECTOR_BYTES + 4] = 9; // unknown compression id
        std::fs::write(&path, &bytes).unwrap();
        invalidate_header_cache(&path);

        // The healthy record is returned, the corrupt one is set aside.
        assert_eq!(
            AnvilRegion::read_all_payloads_from_file(&path),
            vec![b"healthy".to_vec()]
        );
        assert_eq!(
            read_dir_count(&world.join("unreadable")),
            1,
            "the full-file scan must quarantine what it cannot read"
        );
        std::fs::remove_dir_all(world).unwrap();
    }

    #[test]
    fn quarantine_copies_the_external_payload_not_only_the_stub() {
        let world = temporary_world();
        let path = AnvilRegion::region_path(&world, 0, 0);
        let mcc = path.parent().unwrap().join("c.0.0.mcc");
        let big: Vec<u8> = (0..1_100_000u32).map(|i| (i % 251) as u8).collect();
        AnvilRegion::write_chunk_payload(&world, 0, 0, &big).unwrap();
        assert!(mcc.exists());
        // Keep the external bit but use an unknown compression id, so the
        // record is unreadable *and* recognised as externally backed.
        let mut bytes = std::fs::read(&path).unwrap();
        let (offset, _) = entry_parts(&bytes, 0, 0);
        bytes[offset as usize * SECTOR_BYTES + 4] = EXTERNAL_CHUNK_FLAG | 9;
        std::fs::write(&path, &bytes).unwrap();
        invalidate_header_cache(&path);
        assert!(AnvilRegion::read_chunk_payload_checked(&world, 0, 0).is_err());

        let dir = world.join("unreadable");
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        let external = names
            .iter()
            .find(|name| name.contains("_external_"))
            .unwrap_or_else(|| panic!("external payload must be quarantined: {names:?}"));
        assert_eq!(
            std::fs::read(dir.join(external)).unwrap(),
            big,
            "the quarantined external copy must be the full payload"
        );
        std::fs::remove_dir_all(world).unwrap();
    }

    #[test]
    fn lz4_match_is_bounded_by_max_output() {
        // One literal 'A', then an offset-1 match of 4 bytes: 5 bytes total.
        let overlapping = [0x10, b'A', 0x01, 0x00];
        assert_eq!(decode_lz4_block(&overlapping, 5).unwrap(), vec![b'A'; 5]);
        assert!(decode_lz4_block(&overlapping, 4).is_none());
        // A match extended far past the cap is rejected, not copied.
        let mut huge = vec![0x1F, b'A', 0x01, 0x00];
        huge.extend(std::iter::repeat_n(255u8, 64));
        huge.push(0);
        assert!(decode_lz4_block(&huge, 1024).is_none());
    }

    #[test]
    fn header_validation_is_cached_with_the_header() {
        let world = temporary_world();
        let path = AnvilRegion::region_path(&world, 0, 0);
        AnvilRegion::write_chunk_payload(&world, 0, 0, b"cached").unwrap();
        let mut file = File::open(&path).unwrap();
        let first = AnvilRegion::read_header_cached(&mut file, &path).unwrap();
        let second = AnvilRegion::read_header_cached(&mut file, &path).unwrap();
        assert!(
            std::sync::Arc::ptr_eq(&first.issues, &second.issues),
            "header issues must be served from the header cache, not recomputed"
        );
        std::fs::remove_dir_all(world).unwrap();
    }
}
