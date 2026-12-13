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
}

pub(super) fn vanilla_block_entry_to_state_with(
    name: &str,
    props: Option<&std::collections::BTreeMap<String, rad_core::nbt::NbtTag>>,
    provider: &dyn rad_core::registry_provider::RegistryProvider,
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
            let Some(props) = props else {
                return Some(def.default_state);
            };
            let prop_str = |k: &str| match props.get(k) {
                Some(NbtTag::String(s)) => Some(s.as_str()),
                _ => None,
            };
            let candidate = match key {
                "wheat" => prop_str("age")
                    .and_then(|s| s.parse::<u16>().ok())
                    .map(|age| def.min_state + age.min(7)),
                "water" => prop_str("level")
                    .and_then(|s| s.parse::<u16>().ok())
                    .map(|lvl| def.min_state + lvl.min(15)),
                "redstone_lamp" => match prop_str("lit") {
                    Some("true") => Some(def.min_state),
                    Some("false") => Some(def.max_state),
                    _ => None,
                },
                "redstone_wire" => prop_str("power")
                    .and_then(|s| s.parse::<u16>().ok())
                    .map(|p| {
                        if p > 0 {
                            def.max_state
                        } else {
                            def.default_state
                        }
                    }),
                "oak_log" | "spruce_log" | "birch_log" => match prop_str("axis") {
                    Some("x") => Some(def.min_state),
                    Some("y") => Some(def.default_state),
                    Some("z") => Some(def.max_state),
                    _ => None,
                },
                "lever" => match prop_str("powered") {
                    Some("true") => Some(def.default_state + 1),
                    Some("false") => Some(def.default_state),
                    _ => None,
                },
                _ => None,
            };
            Some(
                candidate
                    .filter(|&st| st >= def.min_state && st <= def.max_state)
                    .unwrap_or(def.default_state),
            )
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
/// time (every `write_subdir_chunk_payload_batch` commit does at least one
/// of these) invalidates the entry. This cache is read-path only: the
/// writer always reads the on-disk header from its own handle and never
/// consults it, so the append-before-header commit ordering is untouched.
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

/// Anvil `.mca` region file helper.
pub struct AnvilRegion;

impl AnvilRegion {
    /// Returns the 8 KiB region header for an already-open file, serving a
    /// metadata-validated cached copy when `(len, modified)` still match
    /// and reading the header (then caching it) otherwise. Returns `None`
    /// when the header cannot be read (short/corrupt file), matching the
    /// previous unconditional `read_exact` behaviour at both call sites.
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
        let mut header = [0u8; HEADER_BYTES];
        file.seek(SeekFrom::Start(0)).ok()?;
        file.read_exact(&mut header).ok()?;
        if let (Some(meta), Some(modified_time)) = (metadata.as_ref(), modified) {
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
