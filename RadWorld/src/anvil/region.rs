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

/// Anvil `.mca` region file helper.
pub struct AnvilRegion;

impl AnvilRegion {
    /// Returns the 8 KiB region header for an already-open file, serving a
    /// metadata-validated cached copy when `(len, modified)` still match
    /// and reading the header (then caching it) otherwise. Returns `None`
    /// when the header cannot be read (short/corrupt file), matching the
    /// previous unconditional `read_exact` behaviour at both call sites.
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
    fn read_header_cached(file: &mut File, path: &Path) -> Option<[u8; HEADER_BYTES]> {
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
                return Some(hit.header);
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
                return Some(hit.header);
            }
        }
        let mut header = [0u8; HEADER_BYTES];
        file.seek(SeekFrom::Start(0)).ok()?;
        file.read_exact(&mut header).ok()?;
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
                },
            );
        }
        Some(header)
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
        let Some(header) = Self::read_header_cached(&mut file, &path) else {
            return Err(AnvilDecodeError::ForeignOrCorrupt);
        };

        let idx = Self::header_index(chunk_x, chunk_z);
        let offset_sectors = ((u32::from(header[idx]) << 16)
            | (u32::from(header[idx + 1]) << 8)
            | u32::from(header[idx + 2])) as u64;
        let sector_count = header[idx + 3];
        if offset_sectors == 0 && sector_count == 0 {
            return Ok(None);
        }
        if offset_sectors < 2 || sector_count == 0 {
            return Err(AnvilDecodeError::ForeignOrCorrupt);
        }

        if file
            .seek(SeekFrom::Start(offset_sectors * SECTOR_BYTES as u64))
            .is_err()
        {
            return Err(AnvilDecodeError::ForeignOrCorrupt);
        }
        let mut len_buf = [0u8; 5];
        if file.read_exact(&mut len_buf).is_err() {
            return Err(AnvilDecodeError::ForeignOrCorrupt);
        }
        let declared_len =
            u32::from_be_bytes([len_buf[0], len_buf[1], len_buf[2], len_buf[3]]) as usize;
        if declared_len == 0 {
            return Err(AnvilDecodeError::ForeignOrCorrupt);
        }
        let payload_len = declared_len - 1;
        let compression_type = len_buf[4];
        if compression_type != 2 || payload_len + 5 > usize::from(sector_count) * SECTOR_BYTES {
            return Err(AnvilDecodeError::ForeignOrCorrupt);
        }
        let mut payload = vec![0u8; payload_len];
        if file.read_exact(&mut payload).is_err() {
            return Err(AnvilDecodeError::ForeignOrCorrupt);
        }
        Ok(Some(payload))
    }

    /// Reads all valid zlib-compressed chunk payloads from a single `.mca` file in one pass.
    pub fn read_all_payloads_from_file(path: &Path) -> Vec<Vec<u8>> {
        let Ok(mut file) = File::open(path) else {
            return Vec::new();
        };
        let Some(header) = Self::read_header_cached(&mut file, path) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for idx in (0..4096).step_by(4) {
            let offset_sectors = ((u32::from(header[idx]) << 16)
                | (u32::from(header[idx + 1]) << 8)
                | u32::from(header[idx + 2])) as u64;
            let sector_count = header[idx + 3];
            if offset_sectors < 2 || sector_count == 0 {
                continue;
            }
            if file
                .seek(SeekFrom::Start(offset_sectors * SECTOR_BYTES as u64))
                .is_err()
            {
                continue;
            }
            let mut len_buf = [0u8; 5];
            if file.read_exact(&mut len_buf).is_err() {
                continue;
            }
            let declared_len =
                u32::from_be_bytes([len_buf[0], len_buf[1], len_buf[2], len_buf[3]]) as usize;
            if declared_len == 0 {
                continue;
            }
            let payload_len = declared_len - 1;
            let compression_type = len_buf[4];
            if compression_type != 2 || payload_len + 5 > usize::from(sector_count) * SECTOR_BYTES {
                continue;
            }
            let mut payload = vec![0u8; payload_len];
            if file.read_exact(&mut payload).is_ok() {
                out.push(payload);
            }
        }
        out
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
            let _ = dir.sync_all();
        }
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
    /// Crash-durability ordering per region file (no on-disk format change;
    /// the file stays a standard Anvil `.mca` that other readers can read):
    /// replacement payloads are written only to sectors the on-disk header
    /// does not reference at batch start — an unreferenced hole left by an
    /// earlier relocation, or fresh sectors appended past EOF — never to a
    /// live chunk's sectors (including the rewritten chunk's own old ones,
    /// which stay referenced until the header commits). Then `sync_all()`
    /// makes payloads and any file extension durable, then only the changed
    /// 4-byte location entries are written (the timestamp half and all other
    /// entries are left untouched), then a second `sync_all()` makes the
    /// header update durable. Finally, if the highest referenced sector now
    /// ends before EOF, the unreferenced tail is truncated and synced
    /// again; interior holes are left in place (standard readers ignore
    /// unreferenced sectors) and become reusable by later batches. That is
    /// two or three storage flushes per region file per batch call (grouped
    /// by region, not per chunk); the flush latency is the accepted cost of
    /// crash safety. New files/subdirectories additionally get the
    /// best-effort directory sync described on `sync_dir_best_effort`.
    ///
    /// This is *not* full transactionality:
    /// - Power loss during the payload write leaves the old header entry
    ///   pointing at the old, untouched payload, so readers still see the
    ///   previous chunk version (the half-written sectors are unreferenced).
    /// - The 4-byte location-entry write is not atomic at the storage
    ///   layer; a torn write (or torn underlying filesystem block) can in
    ///   the worst case corrupt that chunk's entry. Entries of chunks not
    ///   in this batch cannot be affected: they are never rewritten.
    ///   Stale timestamps for rewritten chunks are harmless — readers
    ///   locate chunks from the location table only.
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
            let mut changed_indices: Vec<usize> = Vec::new();

            for (chunk_x, chunk_z, zlib_payload) in region_chunks {
                let total_chunk_bytes = 5 + zlib_payload.len();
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
                changed_indices.push(idx);
                if sector_offset > 0x00FF_FFFF {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "Anvil region offset exceeds 24 bits",
                    ));
                }

                file.seek(SeekFrom::Start(
                    u64::from(sector_offset) * SECTOR_BYTES as u64,
                ))?;
                let declared_len = (1 + zlib_payload.len()) as u32;
                file.write_all(&declared_len.to_be_bytes())?;
                file.write_all(&[2u8])?; // zlib
                file.write_all(zlib_payload)?;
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

            // The on-disk header is about to change: drop any cached copy
            // now (under the region lock) so that even a failed commit
            // below cannot leave readers serving the stale header. The
            // entry is removed again after the sync and after any
            // truncation, covering every successful-write path.
            invalidate_header_cache(&path);

            // Write only the changed 4-byte location entries (deduplicated;
            // a chunk repeated in one batch publishes its last payload).
            // Neighbouring entries and the whole timestamp half keep their
            // on-disk bytes, so header damage from a torn write can only
            // affect entries this batch intentionally repoints.
            let mut written_indices = std::collections::BTreeSet::new();
            for &idx in &changed_indices {
                if written_indices.insert(idx) {
                    file.seek(SeekFrom::Start(idx as u64))?;
                    file.write_all(&header[idx..idx + 4])?;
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
}
