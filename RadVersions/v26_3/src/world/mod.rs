//! Flat world chunk generation, Anvil persistence, and voxel physics.

#[allow(missing_docs, dead_code)]
pub mod ai;
/// Anvil `.mca` region/chunk codec (moved to `crate::world_core::anvil`; re-exported here).
pub use crate::world_core::anvil;
pub mod async_chunks;
pub mod containers;
#[allow(missing_docs, dead_code)]
pub mod gamerules;
pub mod migrate;
pub mod physics;
pub mod portals;
pub mod sim;
/// Vanilla world generation (moved to `crate::world_core::worldgen::vanilla`; re-exported here).
pub use crate::world_core::worldgen::vanilla;
#[allow(missing_docs, dead_code)]
pub mod villagers;
/// World generation (moved to `crate::world_core::worldgen`; re-exported here).
pub use crate::world_core::worldgen;

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_chunks::generate_chunk_batch_parallel;
use bytes::BytesMut;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use rad_core::nbt::{NbtTag, decode_named_nbt, encode_named_nbt};
use rad_core::packet::play::{LevelChunkWithLight, UpdateLight};
use rustc_hash::FxHashMap;
use rustc_hash::FxHashSet;
use tracing::warn;

use self::anvil::{AnvilRegion, ChunkColumn};
use self::sim::lighting_and_growth::{
    ChunkLightStorage, compute_chunk_light, relight_chunk_around,
};
use crate::registries::Version26_3Registries;

/// Number of 16x16x16 sections in standard Overworld (`Y = -64..320`).
/// (Moved to `crate::world_core::worldgen`; re-exported here.)
pub use crate::world_core::worldgen::OVERWORLD_SECTIONS;
/// Default maximum number of chunk columns held in memory before LRU eviction (~180 MiB cap).
///
/// A view-distance-10 player alone needs a 21x21 = 441 chunk column
/// neighborhood, so the historical 256 cap forced synchronous
/// `evict_if_full` work (with 2-3 fsyncs) during join. 1024 leaves room for
/// several players without forcing eviction on the join path.
pub const DEFAULT_MAX_CACHED_CHUNKS: usize = 1024;

/// Default Overworld chunk radius searched for a spawn point when the world
/// has no explicit saved spawn (see [`WorldState::resolve_spawn_point`]).
/// 8 chunks keeps generation bounded to a 17x17 column area worst case.
pub const DEFAULT_SPAWN_SEARCH_RADIUS: i32 = 8;

/// Snapshot of a dirty chunk `(chunk_x, chunk_z, revision, zlib_payload)` ready for async disk write.
/// `(dimension, chunk_x, chunk_z, revision, encoded_storage_bytes)` snapshot for async disk saving.
pub type DirtyChunkSnapshot = (worldgen::DimensionId, i32, i32, u64, Vec<u8>);

/// Point-in-time snapshot of a dirty chunk `(dimension, chunk_x, chunk_z, revision, column)`
/// used to move NBT encoding off the world lock (see
/// [`WorldState::snapshot_dirty_chunk_columns`]). The column is an
/// `Arc<ChunkColumn>` clone (plan 8.5): the snapshot shares the allocation
/// until the world mutates its copy through `Arc::make_mut`, so taking a
/// snapshot is a pointer clone, not a deep column clone.
pub type DirtyChunkColumnSnapshot = (worldgen::DimensionId, i32, i32, u64, Arc<ChunkColumn>);

/// Cached chunk coordinate `(dimension, chunk_x, chunk_z)`.
type ChunkCoord = (worldgen::DimensionId, i32, i32);

/// LRU index key `(access_counter, dim as u8, chunk_x, chunk_z)`.
type ChunkAccessKey = (u64, u8, i32, i32);

/// Neighbour stored-light border references `[west, east, north, south]`.
fn light_border_refs(
    map: &FxHashMap<ChunkCoord, Box<ChunkLightStorage>>,
    dim: worldgen::DimensionId,
    cx: i32,
    cz: i32,
) -> [Option<&ChunkLightStorage>; 4] {
    [
        (dim, cx - 1, cz),
        (dim, cx + 1, cz),
        (dim, cx, cz - 1),
        (dim, cx, cz + 1),
    ]
    .map(|coord| map.get(&coord).map(|boxed| &**boxed))
}

/// Encodes a cloned chunk column as a vanilla Anvil storage payload.
///
/// Free function (rather than a [`WorldState`] method) so async callers can
/// run it on a blocking thread pool without borrowing the world: the column
/// is an owned snapshot and `provider` is an `Arc`-shared registry provider.
pub fn encode_chunk_column_for_storage(
    col: &ChunkColumn,
    cx: i32,
    cz: i32,
    provider: &dyn rad_core::registry_provider::RegistryProvider,
) -> std::io::Result<Vec<u8>> {
    col.export_to_vanilla_storage_bytes_with(None, cx, cz, provider)
        .map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "vanilla Anvil chunk export failed",
            )
        })
}

/// Returns the Anvil directory for a given dimension under `base`.
#[must_use]
pub fn dimension_dir_for(base: &Path, dim: worldgen::DimensionId) -> PathBuf {
    let modern = match dim {
        worldgen::DimensionId::Overworld => {
            base.join("dimensions").join("minecraft").join("overworld")
        }
        worldgen::DimensionId::Nether => {
            base.join("dimensions").join("minecraft").join("the_nether")
        }
        worldgen::DimensionId::End => base.join("dimensions").join("minecraft").join("the_end"),
    };
    if base.join("dimensions").join("minecraft").exists() || modern.exists() {
        return modern;
    }
    match dim.anvil_subdir() {
        Some(sub) => base.join(sub),
        None => base.to_path_buf(),
    }
}

/// Vanilla-compatible `level.dat` world metadata stored as gzipped Named NBT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LevelMetadata {
    /// World name (`LevelName`).
    pub level_name: String,
    /// World generation seed (`RandomSeed`).
    pub random_seed: i64,
    /// Total world ticks elapsed (`Time`).
    pub time: i64,
    /// Current time of day in ticks (`DayTime`).
    pub day_time: i64,
    /// World spawn X coordinate (`SpawnX`).
    pub spawn_x: i32,
    /// World spawn Y coordinate (`SpawnY`).
    pub spawn_y: i32,
    /// World spawn Z coordinate (`SpawnZ`).
    pub spawn_z: i32,
    /// Default game mode (`GameType`).
    pub game_type: i32,
    /// Minecraft data version (`DataVersion`).
    pub data_version: i32,
}

impl Default for LevelMetadata {
    fn default() -> Self {
        Self {
            level_name: "world".to_owned(),
            random_seed: 0,
            time: 0,
            day_time: 1000,
            spawn_x: 0,
            spawn_y: 64,
            spawn_z: 0,
            game_type: 0,
            data_version: 5023,
        }
    }
}

impl LevelMetadata {
    /// Returns `true` when the spawn fields still hold the zero/default
    /// placeholder rather than an explicit saved spawn.
    ///
    /// The default is `(0, 64, 0)` ([`Self::default`]). A world saved with an
    /// explicit spawn at exactly that position is indistinguishable from an
    /// unset spawn after `level.dat` is parsed, so it is re-resolved; callers
    /// that must preserve it can set the fields and skip the resolve.
    #[must_use]
    pub fn spawn_is_unset(&self) -> bool {
        self.spawn_x == 0 && self.spawn_y == 64 && self.spawn_z == 0
    }

    /// Loads `<world_dir>/level.dat` (gzipped Named NBT), returning defaults if missing.
    ///
    /// A present-but-corrupt file is quarantined to `level.dat.corrupt`
    /// with a loud warning instead of being silently replaced by
    /// defaults (which would regenerate the world under a new seed and
    /// overwrite the only copy of the original on the next save).
    #[must_use]
    pub fn load_from_dir(world_dir: &Path) -> Self {
        match Self::try_load_from_dir(world_dir) {
            Ok(meta) => meta,
            Err(err) => {
                let path = world_dir.join("level.dat");
                // First free quarantine name so earlier corrupt samples
                // are never clobbered.
                let mut corrupt_path = world_dir.join("level.dat.corrupt");
                let mut suffix = 1u32;
                while corrupt_path.exists() {
                    corrupt_path = world_dir.join(format!("level.dat.corrupt.{suffix}"));
                    suffix += 1;
                }
                match std::fs::rename(&path, &corrupt_path) {
                    Ok(()) => warn!(
                        path = %path.display(),
                        quarantine = %corrupt_path.display(),
                        %err,
                        "level.dat is corrupt; quarantined it and falling back to defaults"
                    ),
                    Err(rename_err) => warn!(
                        path = %path.display(),
                        %err,
                        %rename_err,
                        "level.dat is corrupt and quarantine rename failed; falling back to defaults"
                    ),
                }
                Self::default()
            }
        }
    }

    /// Like [`Self::load_from_dir`] but surfaces parse/read failures of an
    /// existing `level.dat` as errors (missing file yields defaults).
    pub fn try_load_from_dir(world_dir: &Path) -> std::io::Result<Self> {
        /// Hard cap on the on-disk (compressed) `level.dat` size, matching
        /// the decompressed NBT cap below; larger files are rejected
        /// before they are read into memory.
        const LEVEL_DAT_MAX_BYTES: u64 = 4 * 1024 * 1024;

        let invalid =
            |msg: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, msg.to_owned());
        let path = world_dir.join("level.dat");
        let file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(err) => return Err(err),
        };
        // Read at most cap + 1 bytes: one extra byte is enough to detect an
        // oversized file without trusting (possibly stale) metadata.
        let mut compressed = Vec::new();
        let mut reader = file.take(LEVEL_DAT_MAX_BYTES + 1);
        reader.read_to_end(&mut compressed)?;
        if compressed.len() as u64 > LEVEL_DAT_MAX_BYTES {
            return Err(invalid("level.dat exceeds the 4 MiB size cap"));
        }
        let mut dec = GzDecoder::new(compressed.as_slice()).take(4 * 1024 * 1024);
        let mut raw = Vec::new();
        dec.read_to_end(&mut raw)
            .map_err(|_| invalid("level.dat gzip decode failed"))?;
        let mut cursor = raw.as_slice();
        let Ok((_, NbtTag::Compound(root))) = decode_named_nbt(&mut cursor) else {
            return Err(invalid("level.dat NBT decode failed"));
        };
        let Some(NbtTag::Compound(data)) = root.get("Data") else {
            return Err(invalid("level.dat has no Data compound"));
        };
        let def = Self::default();
        let spawn_arr = match data.get("spawn") {
            Some(NbtTag::Compound(sp)) => match sp.get("pos") {
                Some(NbtTag::IntArray(arr)) if arr.len() >= 3 => Some((arr[0], arr[1], arr[2])),
                _ => None,
            },
            _ => None,
        };
        let worldgen_seed = match data.get("WorldGenSettings") {
            Some(NbtTag::Compound(wg)) => match wg.get("seed") {
                Some(NbtTag::Long(v)) => Some(*v),
                _ => None,
            },
            _ => None,
        };
        Ok(Self {
            level_name: match data.get("LevelName") {
                Some(NbtTag::String(s)) => s.clone(),
                _ => def.level_name,
            },
            random_seed: match data.get("RandomSeed") {
                Some(NbtTag::Long(v)) => *v,
                _ => worldgen_seed.unwrap_or(def.random_seed),
            },
            time: match data.get("Time") {
                Some(NbtTag::Long(v)) => *v,
                _ => def.time,
            },
            day_time: match data.get("DayTime") {
                Some(NbtTag::Long(v)) => *v,
                _ => def.day_time,
            },
            spawn_x: match data.get("SpawnX") {
                Some(NbtTag::Int(v)) => *v,
                _ => spawn_arr.map_or(def.spawn_x, |s| s.0),
            },
            spawn_y: match data.get("SpawnY") {
                Some(NbtTag::Int(v)) => *v,
                _ => spawn_arr.map_or(def.spawn_y, |s| s.1),
            },
            spawn_z: match data.get("SpawnZ") {
                Some(NbtTag::Int(v)) => *v,
                _ => spawn_arr.map_or(def.spawn_z, |s| s.2),
            },
            game_type: match data.get("GameType") {
                Some(NbtTag::Int(v)) => *v,
                _ => def.game_type,
            },
            data_version: match data.get("DataVersion") {
                Some(NbtTag::Int(v)) => *v,
                _ => def.data_version,
            },
        })
    }

    /// Atomically writes `level.dat` as gzipped Named NBT to `<world_dir>/level.dat`.
    pub fn write_atomic(&self, world_dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(world_dir)?;
        let lock_path = world_dir.join("session.lock");
        if !lock_path.exists() {
            let _ = std::fs::write(&lock_path, "☃".as_bytes());
        }
        // Start from the existing file's tags so unknown keys (including
        // GameRules, which LevelMetadata does not carry) survive the
        // rewrite; known fields below overwrite their entries.
        let mut data = crate::world::migrate::read_level_dat_data(world_dir)?.unwrap_or_default();
        data.insert(
            "LevelName".to_owned(),
            NbtTag::String(self.level_name.clone()),
        );
        data.insert("RandomSeed".to_owned(), NbtTag::Long(self.random_seed));
        data.insert("Time".to_owned(), NbtTag::Long(self.time));
        data.insert("DayTime".to_owned(), NbtTag::Long(self.day_time));
        data.insert("SpawnX".to_owned(), NbtTag::Int(self.spawn_x));
        data.insert("SpawnY".to_owned(), NbtTag::Int(self.spawn_y));
        data.insert("SpawnZ".to_owned(), NbtTag::Int(self.spawn_z));
        data.insert("GameType".to_owned(), NbtTag::Int(self.game_type));
        data.insert("DataVersion".to_owned(), NbtTag::Int(self.data_version));
        data.insert("version".to_owned(), NbtTag::Int(19133));
        data.insert("Difficulty".to_owned(), NbtTag::Byte(2));
        data.insert("DifficultyLocked".to_owned(), NbtTag::Byte(0));
        data.insert("initialized".to_owned(), NbtTag::Byte(1));
        data.insert("allowCommands".to_owned(), NbtTag::Byte(1));
        data.insert("raining".to_owned(), NbtTag::Byte(0));
        data.insert("rainTime".to_owned(), NbtTag::Int(0));
        data.insert("thundering".to_owned(), NbtTag::Byte(0));
        data.insert("thunderTime".to_owned(), NbtTag::Int(0));
        data.insert("clearWeatherTime".to_owned(), NbtTag::Int(0));
        let last_played = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64);
        data.insert("LastPlayed".to_owned(), NbtTag::Long(last_played));

        let mut version_tag = BTreeMap::new();
        version_tag.insert("Id".to_owned(), NbtTag::Int(self.data_version));
        version_tag.insert("Name".to_owned(), NbtTag::String("26.3".to_owned()));
        version_tag.insert("Snapshot".to_owned(), NbtTag::Byte(0));
        data.insert("Version".to_owned(), NbtTag::Compound(version_tag));

        let mut datapacks = BTreeMap::new();
        datapacks.insert(
            "Enabled".to_owned(),
            NbtTag::List(vec![NbtTag::String("vanilla".to_owned())]),
        );
        datapacks.insert("Disabled".to_owned(), NbtTag::List(Vec::new()));
        data.insert("DataPacks".to_owned(), NbtTag::Compound(datapacks));

        let mut game_rules = BTreeMap::new();
        for (k, v) in [
            ("doDaylightCycle", "true"),
            ("doMobSpawning", "true"),
            ("doWeatherCycle", "true"),
            ("keepInventory", "false"),
            ("mobGriefing", "true"),
            ("randomTickSpeed", "3"),
            ("spawnRadius", "10"),
        ] {
            game_rules.insert(k.to_owned(), NbtTag::String(v.to_owned()));
        }
        data.insert("GameRules".to_owned(), NbtTag::Compound(game_rules));

        let mut dimensions = BTreeMap::new();
        for dim_key in [
            "minecraft:overworld",
            "minecraft:the_nether",
            "minecraft:the_end",
        ] {
            let mut dim_entry = BTreeMap::new();
            dim_entry.insert("type".to_owned(), NbtTag::String(dim_key.to_owned()));
            dimensions.insert(dim_key.to_owned(), NbtTag::Compound(dim_entry));
        }
        let mut world_gen = BTreeMap::new();
        world_gen.insert("seed".to_owned(), NbtTag::Long(self.random_seed));
        world_gen.insert("generate_features".to_owned(), NbtTag::Byte(1));
        world_gen.insert("bonus_chest".to_owned(), NbtTag::Byte(0));
        world_gen.insert("dimensions".to_owned(), NbtTag::Compound(dimensions));
        data.insert("WorldGenSettings".to_owned(), NbtTag::Compound(world_gen));

        let mut root = BTreeMap::new();
        root.insert("Data".to_owned(), NbtTag::Compound(data));

        let mut nbt_bytes = BytesMut::new();
        encode_named_nbt("", &NbtTag::Compound(root), &mut nbt_bytes)
            .map_err(|e| std::io::Error::other(format!("level.dat NBT encode failed: {e}")))?;

        let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(&nbt_bytes)?;
        let gz = enc.finish()?;

        let path = world_dir.join("level.dat");
        if path.exists() {
            let old_path = world_dir.join("level.dat_old");
            let _ = std::fs::copy(&path, &old_path);
        }
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let tmp = world_dir.join(format!("level.dat.{}.{}.tmp", std::process::id(), nanos));
        {
            let mut file = std::fs::File::create(&tmp)?;
            file.write_all(&gz)?;
            file.sync_all()?;
        }
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }
}

/// Mutable world chunk store backed by flat generation and optional Anvil `.mca` persistence.
pub struct WorldState {
    world_dir: Option<PathBuf>,
    registries: Arc<Version26_3Registries>,
    light_tables: Arc<anvil::LightTables>,
    worldgen_palette: Option<worldgen::WorldgenPalette>,
    /// Chunk columns behind `Arc` (plan 8.5): streamers and dirty-save
    /// snapshots hold cheap `Arc` clones, and every world-side mutation
    /// goes through `Arc::make_mut` so those snapshots stay isolated.
    chunks: FxHashMap<(worldgen::DimensionId, i32, i32), Arc<ChunkColumn>>,
    protected_chunks: FxHashSet<(worldgen::DimensionId, i32, i32)>,
    access_order: FxHashMap<(worldgen::DimensionId, i32, i32), u64>,
    /// Secondary LRU index keyed by `(access_counter, dim as u8, cx, cz)`
    /// (the dim discriminant breaks counter ties; `DimensionId` itself is
    /// not `Ord`). Kept in sync with `access_order` by
    /// [`Self::record_access`]/[`Self::forget_access`] so eviction can find
    /// the least-recently-accessed victim in O(log N) instead of scanning
    /// every cached chunk.
    access_index: BTreeMap<ChunkAccessKey, ChunkCoord>,
    access_counter: u64,
    max_cached_chunks: usize,
    generator: worldgen::WorldGenerator,
    /// Vanilla datapack (server jar or extracted datapack root) used to build
    /// the seeded generators; `None` keeps the hand-written approximation.
    datapack_path: Option<PathBuf>,
    /// Vanilla generators keyed by `(dimension, seed)` so parallel chunk
    /// workers share one instance instead of rebuilding noise/density state
    /// per chunk. Guarded by a short-lived mutex; never held during generation.
    generator_cache: Mutex<GeneratorCache>,
    /// Registered WASM worldgen guests (Stage 2b-2), shared with
    /// generation handles. `None` (the default, and whenever the
    /// registry is empty) keeps generation byte-identical to vanilla.
    worldgen_guests: Option<Arc<crate::radon::WorldgenGuestRegistry>>,
    /// Framed chunk packets shared across players (plan 8.10), handed to
    /// streamers via [`Self::packet_cache_arc`]. Interior-locked so packet
    /// encoding never holds the world lock; cleared wholesale when columns
    /// are replaced without revision bumps (checkpoint restore, generator
    /// or datapack change). Per-coordinate entries are dropped via
    /// `remove_chunk` on eviction and on fresh insert (plan item A2):
    /// reload resets a column's `revision`, so a pre-edit key can collide
    /// with the reloaded column's key and replay the pre-edit packet
    /// unless the previous lifetime's entries are invalidated. External
    /// `.mca` modification while a chunk is loaded is not covered (the
    /// in-memory column itself is already stale then, exactly as with the
    /// region header cache); it becomes visible only after eviction,
    /// which is covered by the eviction invalidation.
    packet_cache: Arc<anvil::ChunkPacketCache>,
    /// Persistent per-chunk sky/block light (Wave 13/A1, spec §1), side-map
    /// companion to `chunks` until the Anvil agent lands storage inside
    /// `ChunkColumn` (coordinator integration). Lazily populated on first
    /// packet encode or first light-relevant edit — never during generation,
    /// so the `generate_chunk` hot path is untouched. ~106 KiB per entry
    /// (26 sections x 2 channels x 2048 B); entries are dropped with their
    /// column on eviction and cleared wholesale on checkpoint restore /
    /// generator swaps. An entry is trusted only when its
    /// `column_revision` matches the column's current revision.
    chunk_light: FxHashMap<ChunkCoord, Box<ChunkLightStorage>>,
    /// Chunk coordinates whose stored light changed since the last drain,
    /// pending `UpdateLight` packets for viewers (drained per edit flush by
    /// the net layer; see [`Self::drain_pending_light_updates`]).
    pending_light_updates: FxHashSet<ChunkCoord>,
    /// Columns loaded from disk whose vanilla `DataVersion` predates
    /// [`rad_version::WORLD_DATA_VERSION_26_3`] (plus legacy NBT chunks with
    /// no `DataVersion` at all). The generator consults
    /// [`Self::needs_blending`] when it generates a neighbour so old terrain
    /// can be blended into new terrain. Cleared per coordinate on eviction
    /// (a reload re-detects it) and wholesale on checkpoint restore.
    needs_blending: FxHashSet<ChunkCoord>,
}

impl WorldState {
    /// Encodes the in-memory chunk cache for a same-version gameplay checkpoint.
    /// Includes unsaved columns and their dirty revisions.
    pub fn save_chunk_checkpoint(&self) -> std::io::Result<Vec<u8>> {
        let mut bytes = b"RB26CH01".to_vec();
        bytes.extend_from_slice(&self.access_counter.to_le_bytes());
        let count = u32::try_from(self.chunks.len()).map_err(std::io::Error::other)?;
        bytes.extend_from_slice(&count.to_le_bytes());
        for (&coord, column) in &self.chunks {
            let (dim, x, z) = coord;
            let mut payload = Vec::new();
            column.encode_raw_checkpoint(&mut payload);
            let size = u32::try_from(payload.len()).map_err(std::io::Error::other)?;
            if bytes.len().saturating_add(30).saturating_add(payload.len()) > 256 * 1024 * 1024 {
                return Err(std::io::Error::other(
                    "chunk checkpoint exceeds blob capacity",
                ));
            }
            bytes.push(dim as u8);
            bytes.extend_from_slice(&x.to_le_bytes());
            bytes.extend_from_slice(&z.to_le_bytes());
            bytes.push(
                u8::from(column.dirty) | (u8::from(self.protected_chunks.contains(&coord)) << 1),
            );
            bytes.extend_from_slice(&column.revision.to_le_bytes());
            bytes.extend_from_slice(
                &self
                    .access_order
                    .get(&coord)
                    .copied()
                    .unwrap_or(0)
                    .to_le_bytes(),
            );
            bytes.extend_from_slice(&size.to_le_bytes());
            bytes.extend_from_slice(&payload);
        }
        Ok(bytes)
    }

    /// Validates and restores a chunk checkpoint into a world using the same registries.
    /// A rejected checkpoint leaves the existing cache intact.
    pub fn restore_chunk_checkpoint(&mut self, mut bytes: &[u8]) -> std::io::Result<()> {
        fn take<const N: usize>(bytes: &mut &[u8]) -> std::io::Result<[u8; N]> {
            let mut value = [0; N];
            bytes.read_exact(&mut value)?;
            Ok(value)
        }
        let invalid = || {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid 26.3 chunk checkpoint",
            )
        };
        if bytes.len() > 256 * 1024 * 1024 || &take::<8>(&mut bytes)? != b"RB26CH01" {
            return Err(invalid());
        }
        let access_counter = u64::from_le_bytes(take(&mut bytes)?);
        let count = u32::from_le_bytes(take(&mut bytes)?) as usize;
        // Each entry has a 30-byte header, even before its chunk payload.
        if count > bytes.len() / 30 {
            return Err(invalid());
        }
        let mut chunks = FxHashMap::default();
        let mut access_order = FxHashMap::default();
        let mut protected_chunks = FxHashSet::default();
        for _ in 0..count {
            let dim = match take::<1>(&mut bytes)?[0] {
                0 => worldgen::DimensionId::Overworld,
                1 => worldgen::DimensionId::Nether,
                2 => worldgen::DimensionId::End,
                _ => return Err(invalid()),
            };
            let x = i32::from_le_bytes(take(&mut bytes)?);
            let z = i32::from_le_bytes(take(&mut bytes)?);
            let flags = take::<1>(&mut bytes)?[0];
            if flags > 3 {
                return Err(invalid());
            }
            let revision = u64::from_le_bytes(take(&mut bytes)?);
            let access = u64::from_le_bytes(take(&mut bytes)?);
            let size = u32::from_le_bytes(take(&mut bytes)?) as usize;
            let (payload, remaining) = bytes.split_at_checked(size).ok_or_else(invalid)?;
            bytes = remaining;
            let mut column = ChunkColumn::decode_raw_checkpoint(payload).map_err(|_| invalid())?;
            column.dirty = flags & 1 != 0;
            column.revision = revision;
            let coord = (dim, x, z);
            if chunks.insert(coord, Arc::new(column)).is_some() {
                return Err(invalid());
            }
            access_order.insert(coord, access);
            if flags & 2 != 0 {
                protected_chunks.insert(coord);
            }
        }
        if !bytes.is_empty() {
            return Err(invalid());
        }
        // Restored columns bypass revision-bumping setters (revisions and
        // dirty flags come from the checkpoint, light is dropped), so no
        // pre-restore packet key can be trusted to describe them (plan 8.10).
        self.packet_cache.clear();
        self.chunk_light.clear();
        self.pending_light_updates.clear();
        self.needs_blending.clear();
        self.chunks = chunks;
        self.access_index = access_order
            .iter()
            .map(|(coord, access)| ((*access, coord.0 as u8, coord.1, coord.2), *coord))
            .collect();
        self.access_order = access_order;
        self.protected_chunks = protected_chunks;
        self.access_counter = access_counter;
        Ok(())
    }

    /// Creates a new [`WorldState`] backed by `registries`. When `world_dir` is `Some`, dirty chunks are persisted to `.mca`.
    #[must_use]
    pub fn new_with_registries(
        world_dir: Option<PathBuf>,
        registries: Arc<Version26_3Registries>,
    ) -> Self {
        let light_tables = Arc::new(anvil::LightTables::from_provider(
            registries.provider().as_ref(),
        ));
        let worldgen_palette =
            worldgen::WorldgenPalette::from_provider(registries.provider().as_ref()).ok();
        Self {
            world_dir,
            registries,
            light_tables,
            worldgen_palette,
            chunks: FxHashMap::default(),
            protected_chunks: FxHashSet::default(),
            access_order: FxHashMap::default(),
            access_index: BTreeMap::new(),
            access_counter: 0,
            max_cached_chunks: DEFAULT_MAX_CACHED_CHUNKS,
            generator: worldgen::WorldGenerator::Flat,
            datapack_path: default_datapack_path(),
            generator_cache: Mutex::new(GeneratorCache::default()),
            worldgen_guests: None,
            packet_cache: Arc::new(anvil::ChunkPacketCache::new()),
            chunk_light: FxHashMap::default(),
            pending_light_updates: FxHashSet::default(),
            needs_blending: FxHashSet::default(),
        }
    }

    /// Returns the resolved 26.3 registries associated with this world.
    #[must_use]
    pub fn registries(&self) -> &Arc<Version26_3Registries> {
        &self.registries
    }

    /// Configures the world generator used for unpersisted chunks.
    ///
    /// This also clears the cached vanilla generators: the cache is keyed by
    /// `(dimension, seed)`, and a world is generated with exactly one seed for
    /// its lifetime, so changing the generator must never reuse old state.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn with_generator(mut self, generator: worldgen::WorldGenerator) -> Self {
        self.generator = generator;
        match self.generator_cache.get_mut() {
            Ok(cache) => cache.clear(),
            Err(poisoned) => poisoned.into_inner().clear(),
        }
        // Regenerated columns can share revision 0 across generators, so
        // packet keys are only valid within one generator (plan 8.10).
        self.packet_cache.clear();
        self.chunk_light.clear();
        self.pending_light_updates.clear();
        self
    }

    /// Overrides the vanilla datapack used by seeded generation.
    ///
    /// `path` may be the vanilla server jar (`server-26.3.jar`), an extracted
    /// datapack root containing `data/minecraft/worldgen`, or that `worldgen`
    /// directory itself. Paths that do not exist or contain no datapack are
    /// ignored, leaving the generator on the hand-written approximation.
    ///
    /// Like [`Self::with_generator`], this clears the generator cache because
    /// every cached entry was built from the previous datapack.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn with_datapack_path(mut self, path: Option<PathBuf>) -> Self {
        self.datapack_path = path.as_deref().and_then(datapack_root);
        match self.generator_cache.get_mut() {
            Ok(cache) => cache.clear(),
            Err(poisoned) => poisoned.into_inner().clear(),
        }
        self.packet_cache.clear();
        self.chunk_light.clear();
        self.pending_light_updates.clear();
        self
    }

    /// Registers WASM worldgen guests whose buffers may overwrite
    /// freshly generated (never disk-loaded) chunk columns after
    /// vanilla generation. An empty registry is stored as `None`, so
    /// the default no-guest path stays byte-identical. Also used by
    /// the radon reload path to swap in freshly detected guests.
    #[must_use]
    pub fn with_worldgen_guests(
        mut self,
        registry: Arc<crate::radon::WorldgenGuestRegistry>,
    ) -> Self {
        self.set_worldgen_guests(registry);
        self
    }

    /// Replaces the registered WASM worldgen guests (see
    /// [`Self::with_worldgen_guests`]).
    pub fn set_worldgen_guests(&mut self, registry: Arc<crate::radon::WorldgenGuestRegistry>) {
        // Even an empty replacement registry must retire pooled instances
        // (they pin the old modules in thread-local storage).
        rad_core::wasm_host::bump_worldgen_pool_epoch();
        self.worldgen_guests = (!registry.is_empty()).then_some(registry);
    }

    /// Generates or loads a chunk packet for the requested dimension.
    #[allow(dead_code)]
    pub fn dimension_chunk_packet(
        &mut self,
        dim: worldgen::DimensionId,
        cx: i32,
        cz: i32,
    ) -> LevelChunkWithLight {
        self.chunk_packet_in(dim, cx, cz)
    }

    /// Ensures chunk `(cx, cz)` in `dim` is loaded and returns its network packet.
    pub fn chunk_packet_in(
        &mut self,
        dim: worldgen::DimensionId,
        cx: i32,
        cz: i32,
    ) -> LevelChunkWithLight {
        let light_tables = Arc::clone(&self.light_tables);
        // Populate stored light once (lazy; never during generation) before
        // borrowing neighbours below. `ensure_chunk_light` already loads the
        // centre column, so clone its `Arc` from the store afterwards instead
        // of running `get_or_load_arc` a second time for the same coordinate.
        let _ = self.ensure_chunk_light(dim, cx, cz);
        let col = Arc::clone(&self.chunks[&(dim, cx, cz)]);
        let neighbors = [
            self.chunks.get(&(dim, cx - 1, cz)).map(|arc| &**arc),
            self.chunks.get(&(dim, cx + 1, cz)).map(|arc| &**arc),
            self.chunks.get(&(dim, cx, cz - 1)).map(|arc| &**arc),
            self.chunks.get(&(dim, cx, cz + 1)).map(|arc| &**arc),
        ];
        // Stored light replaces the packet-time light sections: subsequent
        // encodes of a clean column copy stored nibbles instead of
        // recomputing (the column encoder still runs for blocks/biomes).
        let mut pkt = col.to_packet_with_tables_and_neighbors_dim(
            cx,
            cz,
            &light_tables,
            neighbors,
            ChunkColumn::section_range_for(dim.min_y(), dim.height()),
        );
        self.apply_stored_light(&mut pkt, dim, cx, cz, col.revision);
        pkt
    }

    /// Builds a chunk packet for `(cx, cz)` in `dim` from an already-loaded ChunkColumn.
    /// This is a read-only operation that doesn't modify world state or trigger generation.
    #[must_use]
    pub fn chunk_packet_from_column(
        &self,
        col: &ChunkColumn,
        dim: worldgen::DimensionId,
        cx: i32,
        cz: i32,
        neighbors: &[Option<&ChunkColumn>; 4],
    ) -> LevelChunkWithLight {
        let light_tables = Arc::clone(&self.light_tables);
        let mut pkt = col.to_packet_with_tables_and_neighbors_dim(
            cx,
            cz,
            &light_tables,
            *neighbors,
            ChunkColumn::section_range_for(dim.min_y(), dim.height()),
        );
        // Only overlay stored light when `col` is the live world column for
        // this coordinate at the stored revision: a detached snapshot must
        // keep encoding its own (snapshot-time) light.
        let is_live_column = self
            .chunks
            .get(&(dim, cx, cz))
            .is_some_and(|arc| std::ptr::eq(&**arc, col));
        if is_live_column {
            self.apply_stored_light(&mut pkt, dim, cx, cz, col.revision);
        }
        pkt
    }

    /// Shared light tables, so packet encoders can run without holding
    /// the world read lock (the tables are immutable after startup).
    #[must_use]
    pub fn light_tables_arc(&self) -> Arc<anvil::LightTables> {
        Arc::clone(&self.light_tables)
    }

    /// Shared framed-chunk-packet cache (plan 8.10), so streamers for
    /// different players reuse one lighting computation per chunk version
    /// without holding the world lock during encode.
    #[must_use]
    pub fn packet_cache_arc(&self) -> Arc<anvil::ChunkPacketCache> {
        Arc::clone(&self.packet_cache)
    }

    /// Returns stored light for `(dim, cx, cz)` if populated and matching the
    /// column's current revision, else `None` (no compute is triggered).
    #[must_use]
    pub fn stored_light(
        &self,
        dim: worldgen::DimensionId,
        cx: i32,
        cz: i32,
    ) -> Option<&ChunkLightStorage> {
        let col = self.chunks.get(&(dim, cx, cz))?;
        let storage = self.chunk_light.get(&(dim, cx, cz)).map(|b| &**b)?;
        (storage.is_valid() && storage.column_revision() == col.revision).then_some(storage)
    }

    /// Combined stored light (`max(sky, block)`) at world `(x, y, z)`, or
    /// `None` when the owning chunk has no valid stored light. Cheap growth /
    /// spawn gating hook (spec §1.2.5 TODO): never triggers a compute.
    #[must_use]
    #[allow(dead_code)]
    pub fn combined_light_at(
        &self,
        dim: worldgen::DimensionId,
        x: i32,
        y: i32,
        z: i32,
    ) -> Option<u8> {
        let storage = self.stored_light(dim, x.div_euclid(16), z.div_euclid(16))?;
        Some(storage.combined_light(x.rem_euclid(16) as usize, y, z.rem_euclid(16) as usize))
    }

    /// Populates stored light for `(dim, cx, cz)` if absent or stale.
    ///
    /// Seeded from preserved Vanilla light when the column is clean and
    /// carries it; otherwise computed in full with neighbour border seeds.
    /// Runs outside generation (lazy first encode/edit), so the
    /// `generate_chunk` hot path is untouched. Fresh population retires the
    /// coordinate's framed packet-cache entries, which were encoded from
    /// packet-time light.
    pub fn ensure_chunk_light(
        &mut self,
        dim: worldgen::DimensionId,
        cx: i32,
        cz: i32,
    ) -> &ChunkLightStorage {
        let coord = (dim, cx, cz);
        let col = self.get_or_load_arc(dim, cx, cz);
        if matches!(
            self.chunk_light.get(&coord),
            Some(s) if s.is_valid() && s.column_revision() == col.revision
        ) {
            return self.chunk_light.get(&coord).expect("checked above");
        }
        let tables = Arc::clone(&self.light_tables);
        let seeded = if !col.dirty {
            col.vanilla_light.as_deref().and_then(|vl| {
                ChunkLightStorage::from_vanilla(vl).map(|mut s| {
                    s.set_column_revision(col.revision);
                    s
                })
            })
        } else {
            None
        };
        let storage = match seeded {
            Some(s) => s,
            None => {
                let borders = light_border_refs(&self.chunk_light, dim, cx, cz);
                let opacity = |state: u16| tables.opacity(state);
                let emission = |state: u16| tables.emission(state);
                compute_chunk_light(&col, &opacity, &emission, &borders)
            }
        };
        self.chunk_light.insert(coord, Box::new(storage));
        self.packet_cache.remove_chunk(dim, cx, cz);
        self.chunk_light
            .get(&coord)
            .expect("just inserted stored light")
    }

    /// Overlays stored light sections onto a freshly encoded chunk packet
    /// when valid stored light matches `column_revision`.
    pub(crate) fn apply_stored_light(
        &self,
        pkt: &mut LevelChunkWithLight,
        dim: worldgen::DimensionId,
        cx: i32,
        cz: i32,
        column_revision: u64,
    ) {
        if let Some(storage) = self.chunk_light.get(&(dim, cx, cz))
            && storage.is_valid()
            && storage.column_revision() == column_revision
        {
            let range = ChunkColumn::section_range_for(dim.min_y(), dim.height());
            storage.apply_to_packet(pkt, range.start, range.end);
        }
    }

    /// Incremental relight after a light-relevant `set_block_in` edit, plus
    /// queueing of centre/neighbour chunks for `UpdateLight` packets.
    /// Neighbour storages entered by border spills are recomputed in full
    /// (bounded to the touched 3x3 neighbourhood, each at most once).
    fn relight_after_block_edit(
        &mut self,
        dim: worldgen::DimensionId,
        cx: i32,
        cz: i32,
        lx: usize,
        y: i32,
        lz: usize,
    ) {
        let coord = (dim, cx, cz);
        let Some(mut storage) = self.chunk_light.remove(&coord) else {
            return;
        };
        let Some(col) = self.chunks.get(&coord).cloned() else {
            self.chunk_light.insert(coord, storage);
            return;
        };
        let tables = Arc::clone(&self.light_tables);
        let report = {
            let borders = light_border_refs(&self.chunk_light, dim, cx, cz);
            let opacity = |state: u16| tables.opacity(state);
            let emission = |state: u16| tables.emission(state);
            relight_chunk_around(
                &mut storage,
                &col,
                (lx, y, lz),
                &opacity,
                &emission,
                &borders,
            )
        };
        self.chunk_light.insert(coord, storage);
        if report.changed_cells > 0 || !report.border_spills.is_empty() {
            self.pending_light_updates.insert(coord);
        }
        let mut neighbours: Vec<ChunkCoord> = Vec::new();
        for spill in &report.border_spills {
            let (dx, dz) = spill.direction.neighbour_offset();
            let ncoord = (dim, cx + dx, cz + dz);
            if !neighbours.contains(&ncoord) {
                neighbours.push(ncoord);
            }
        }
        for ncoord in neighbours {
            self.recompute_chunk_light(ncoord);
        }
    }

    /// Full recompute of one neighbour's stored light after a border spill.
    /// No-op when the neighbour column or its storage is absent (absent
    /// storage is populated lazily later, reading fresh border light).
    fn recompute_chunk_light(&mut self, coord: ChunkCoord) {
        if !self.chunks.contains_key(&coord) || !self.chunk_light.contains_key(&coord) {
            return;
        }
        let (dim, cx, cz) = coord;
        let Some(col) = self.chunks.get(&coord).cloned() else {
            return;
        };
        let tables = Arc::clone(&self.light_tables);
        let storage = {
            let borders = light_border_refs(&self.chunk_light, dim, cx, cz);
            let opacity = |state: u16| tables.opacity(state);
            let emission = |state: u16| tables.emission(state);
            compute_chunk_light(&col, &opacity, &emission, &borders)
        };
        self.chunk_light.insert(coord, Box::new(storage));
        self.pending_light_updates.insert(coord);
        self.packet_cache.remove_chunk(dim, cx, cz);
    }

    /// Chunk coordinates with light changes not yet drained, sorted
    /// deterministically by `(dimension, chunk_x, chunk_z)`.
    #[must_use]
    pub fn pending_light_update_coords(&self) -> Vec<ChunkCoord> {
        let mut coords: Vec<ChunkCoord> = self.pending_light_updates.iter().copied().collect();
        coords.sort_by_key(|c| (c.0 as u8, c.1, c.2));
        coords
    }

    /// Drains queued light changes as one [`UpdateLight`] packet per chunk
    /// (full stored sections for the dimension window; per-section diffing
    /// is a coordinator optimisation). The net layer calls this per edit
    /// flush and fans packets out to viewers of each chunk. Packet ID 49
    /// (`minecraft:light_update`) confirmed against the 777 registry in
    /// Wave 19 (see RadCore `UpdateLight` docs); fan-out lives in
    /// `net/tick.rs`.
    #[must_use]
    pub fn drain_pending_light_updates(&mut self) -> Vec<UpdateLight> {
        let mut coords: Vec<ChunkCoord> = self.pending_light_updates.drain().collect();
        coords.sort_by_key(|c| (c.0 as u8, c.1, c.2));
        coords
            .into_iter()
            .filter_map(|(dim, cx, cz)| {
                let storage = self.chunk_light.get(&(dim, cx, cz))?;
                if !storage.is_valid() {
                    return None;
                }
                let range = ChunkColumn::section_range_for(dim.min_y(), dim.height());
                let s = storage.packet_sections(range.start, range.end);
                Some(UpdateLight {
                    chunk_x: cx,
                    chunk_z: cz,
                    sky_light_mask: s.sky_light_mask,
                    block_light_mask: s.block_light_mask,
                    empty_sky_light_mask: s.empty_sky_light_mask,
                    empty_block_light_mask: s.empty_block_light_mask,
                    sky_lights: s.sky_lights,
                    block_lights: s.block_lights,
                })
            })
            .collect()
    }

    /// Configures the maximum in-memory chunk cache capacity (clamped to >= 1).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_max_cached_chunks(&mut self, max: usize) {
        self.max_cached_chunks = max.max(1);
    }

    /// Returns the number of chunks currently cached in memory.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn cached_chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// Returns `true` when `(dim, cx, cz)` was loaded from disk with an older
    /// vanilla `DataVersion` and should be blended by the generator.
    ///
    /// This is the world-level hook for the generator's old-chunk blending
    /// (`blend_alpha`/`blend_offset`/`blend_density`): query it for the chunk
    /// being generated and its neighbours within vanilla's blending radius
    /// before mixing old terrain into the new column. The set is populated by
    /// [`Self::ensure_loaded`] (and the parallel generation wrappers) from the
    /// on-disk `DataVersion`; RAD1-format payloads and fresh generation carry
    /// no version and are never marked.
    #[must_use]
    pub fn needs_blending(&self, dim: worldgen::DimensionId, cx: i32, cz: i32) -> bool {
        self.needs_blending.contains(&(dim, cx, cz))
    }

    /// Deterministically sorted coordinates currently marked for blending.
    #[must_use]
    pub fn needs_blending_coords(&self) -> Vec<ChunkCoord> {
        let mut coords: Vec<ChunkCoord> = self.needs_blending.iter().copied().collect();
        coords.sort_by_key(|c| (c.0 as u8, c.1, c.2));
        coords
    }

    /// Explicitly marks `(dim, cx, cz)` for blending (or clears the mark with
    /// `needs_blending = false`).
    ///
    /// Callers that load columns through [`Self::insert_generated_chunks`]
    /// directly (the split generation path) have no `DataVersion` metadata on
    /// the returned column; they can use this to record what they learned from
    /// disk. The generator integration point is
    /// [`Self::needs_blending`].
    pub fn set_needs_blending(
        &mut self,
        dim: worldgen::DimensionId,
        cx: i32,
        cz: i32,
        needs_blending: bool,
    ) {
        let coord = (dim, cx, cz);
        if needs_blending {
            self.needs_blending.insert(coord);
        } else {
            self.needs_blending.remove(&coord);
        }
    }

    /// Returns the root world directory when persistence is enabled.
    #[must_use]
    pub fn world_dir(&self) -> Option<&Path> {
        self.world_dir.as_deref()
    }

    /// Ensures Overworld chunk `(cx, cz)` is loaded and returns its network packet.
    #[allow(dead_code)]
    pub fn chunk_packet(&mut self, cx: i32, cz: i32) -> LevelChunkWithLight {
        self.chunk_packet_in(worldgen::DimensionId::Overworld, cx, cz)
    }

    /// Reads the block state ID at Overworld coordinates `(x, y, z)`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn get_block(&mut self, x: i32, y: i32, z: i32) -> u16 {
        self.get_block_in(worldgen::DimensionId::Overworld, x, y, z)
    }

    /// Returns the number of currently loaded chunks in memory.
    #[cfg(test)]
    #[must_use]
    pub fn loaded_chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// Reads the block state ID at `(x, y, z)` in `dim`.
    pub fn get_block_in(&mut self, dim: worldgen::DimensionId, x: i32, y: i32, z: i32) -> u16 {
        let cx = x.div_euclid(16);
        let cz = z.div_euclid(16);
        let lx = x.rem_euclid(16) as usize;
        let lz = z.rem_euclid(16) as usize;
        // Read-only: an `Arc` clone, never a copy-on-write clone.
        self.get_or_load_arc(dim, cx, cz).get_block(lx, y, lz)
    }

    /// Searches outward from the origin for a safe Overworld spawn point.
    ///
    /// Returns `(x, y, z)` of the first column (ring by ring, deterministic
    /// order; see [`find_spawn_point_in`]) whose highest non-air block has two
    /// air blocks above it, with `y` at the feet position (ground + 1). The
    /// search is clamped to `radius` chunks (`1..=32`, default
    /// [`DEFAULT_SPAWN_SEARCH_RADIUS`]) and returns `None` when no candidate
    /// exists within that bound.
    ///
    /// The one-entry scratch below keeps the current chunk's `Arc` alive while
    /// scanning its 256 columns, so a column probe costs no repeated hash
    /// lookup or `Arc` clone. It is a pure read cache: it is dropped when the
    /// call returns and never outlives the search.
    ///
    /// Ground is approximated as any non-air block: this layer has no block
    /// tags, so fluid avoidance and the noise-settings spawn target remain
    /// generator scope (clean-room WG-16).
    pub fn find_spawn_point(&mut self, radius: i32) -> Option<(i32, i32, i32)> {
        let dim = worldgen::DimensionId::Overworld;
        let min_y = dim.min_y();
        let max_y = min_y + dim.height();
        // Cloned so the probe closure can classify air states while also
        // mutably loading chunks through `self`.
        let registries = Arc::clone(&self.registries);
        // (chunk_x, chunk_z, column) for the chunk most recently probed.
        let mut scratch: Option<(i32, i32, Arc<ChunkColumn>)> = None;
        find_spawn_point_in(radius, min_y, max_y, |x, y, z| {
            let cx = x.div_euclid(16);
            let cz = z.div_euclid(16);
            let lx = x.rem_euclid(16) as usize;
            let lz = z.rem_euclid(16) as usize;
            let state = if let Some((sx, sz, col)) = &scratch
                && (*sx, *sz) == (cx, cz)
            {
                col.get_block(lx, y, lz)
            } else {
                let col = self.get_or_load_arc(dim, cx, cz);
                let state = col.get_block(lx, y, lz);
                scratch = Some((cx, cz, col));
                state
            };
            // Normalize every air state (air/cave_air/void_air) to the
            // sentinel the pure search understands.
            if registries.is_air_state(state) {
                0
            } else {
                state
            }
        })
    }

    /// Resolves and applies the world spawn in `meta`.
    ///
    /// An explicit saved spawn (anything but the zero/default placeholder,
    /// see [`LevelMetadata::spawn_is_unset`]) is preserved untouched. When the
    /// spawn is unset, [`Self::find_spawn_point`] runs with
    /// [`DEFAULT_SPAWN_SEARCH_RADIUS`] and the first hit is written back into
    /// `meta`; if the search finds nothing the placeholder is kept.
    ///
    /// `meta` is not persisted here: the caller owns `level.dat` writing.
    pub fn resolve_spawn_point(&mut self, meta: &mut LevelMetadata) -> (i32, i32, i32) {
        if meta.spawn_is_unset()
            && let Some((x, y, z)) = self.find_spawn_point(DEFAULT_SPAWN_SEARCH_RADIUS)
        {
            meta.spawn_x = x;
            meta.spawn_y = y;
            meta.spawn_z = z;
        }
        (meta.spawn_x, meta.spawn_y, meta.spawn_z)
    }

    /// Reads a cached block without loading or generating a chunk.
    pub(crate) fn cached_block_in(
        &self,
        dim: worldgen::DimensionId,
        x: i32,
        y: i32,
        z: i32,
    ) -> Option<u16> {
        self.chunks
            .get(&(dim, x.div_euclid(16), z.div_euclid(16)))
            .map(|chunk| chunk.get_block(x.rem_euclid(16) as usize, y, z.rem_euclid(16) as usize))
    }

    /// Sets the block state ID at Overworld coordinates `(x, y, z)`.
    pub fn set_block(&mut self, x: i32, y: i32, z: i32, state_id: u16) -> bool {
        self.set_block_in(worldgen::DimensionId::Overworld, x, y, z, state_id)
    }

    /// Sets the block state ID at `(x, y, z)` in `dim`.
    pub fn set_block_in(
        &mut self,
        dim: worldgen::DimensionId,
        x: i32,
        y: i32,
        z: i32,
        state_id: u16,
    ) -> bool {
        let cx = x.div_euclid(16);
        let cz = z.div_euclid(16);
        let lx = x.rem_euclid(16) as usize;
        let lz = z.rem_euclid(16) as usize;
        // Load (and peek) through the shared Arc first: the protected
        // check must not trigger a copy-on-write clone, and `set_block`
        // below runs on the `make_mut` copy so streamer/save snapshots
        // keep pointing at the pre-mutation column.
        let _ = self.get_or_load_arc(dim, cx, cz);
        if self.protected_chunks.contains(&(dim, cx, cz)) {
            return false;
        }
        // Stored-light hook (spec §1): only edits changing opacity or
        // emission can move light. Pre-populate storage *before* the edit so
        // the decrease phase sees pre-edit levels; the column edit itself
        // (revision bump) would otherwise make the stored entry stale.
        let old_state = self
            .chunks
            .get(&(dim, cx, cz))
            .map_or(0, |col| col.get_block(lx, y, lz));
        let light_relevant = old_state != state_id
            && (self.light_tables.opacity(old_state) != self.light_tables.opacity(state_id)
                || self.light_tables.emission(old_state) != self.light_tables.emission(state_id));
        if light_relevant {
            let _ = self.ensure_chunk_light(dim, cx, cz);
        }
        let changed = self
            .get_or_load_mut(dim, cx, cz)
            .set_block(lx, y, lz, state_id);
        if changed && light_relevant {
            self.relight_after_block_edit(dim, cx, cz, lx, y, lz);
        }
        changed
    }

    fn encode_chunk_for_storage(
        &self,
        dim: worldgen::DimensionId,
        col: &ChunkColumn,
        cx: i32,
        cz: i32,
    ) -> std::io::Result<Vec<u8>> {
        // Prefer the live stored light (relit on edits) over the
        // column-preserved arrays; the dimension selects the section
        // window so Nether/End chunks persist dimension-relative.
        let light = self
            .chunk_light
            .get(&(dim, cx, cz))
            .map(|storage| storage.to_vanilla());
        col.export_to_vanilla_storage_bytes_for_dimension_with_light(
            None,
            cx,
            cz,
            self.registries.provider().as_ref(),
            dim,
            light.as_ref(),
        )
        .map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "vanilla Anvil chunk export failed",
            )
        })
    }

    /// Updates Vanilla Anvil `block_entities` on `(dim, cx, cz)` and marks the chunk dirty.
    pub fn set_chunk_block_entities(
        &mut self,
        dim: worldgen::DimensionId,
        cx: i32,
        cz: i32,
        block_entities: Vec<BTreeMap<String, NbtTag>>,
    ) {
        // Peek through the shared Arc so an unchanged value never pays
        // the copy-on-write clone; a changed value mutates only the
        // `make_mut` copy (see `get_or_load_mut`).
        if self.get_or_load_arc(dim, cx, cz).block_entities != block_entities {
            let col = self.get_or_load_mut(dim, cx, cz);
            col.block_entities = block_entities;
            col.dirty = true;
            col.revision = col.revision.wrapping_add(1);
        }
    }

    /// Updates Vanilla Anvil `block_ticks` on `(dim, cx, cz)` and marks the chunk dirty.
    pub fn set_chunk_block_ticks(
        &mut self,
        dim: worldgen::DimensionId,
        cx: i32,
        cz: i32,
        block_ticks: Vec<BTreeMap<String, NbtTag>>,
    ) {
        if self.get_or_load_arc(dim, cx, cz).block_ticks != block_ticks {
            let col = self.get_or_load_mut(dim, cx, cz);
            col.block_ticks = block_ticks;
            col.dirty = true;
            col.revision = col.revision.wrapping_add(1);
        }
    }

    fn scan_region_metadata_mca<F>(world_dir: &Path, mut on_chunk: F)
    where
        F: FnMut(worldgen::DimensionId, &BTreeMap<String, NbtTag>),
    {
        use flate2::read::ZlibDecoder;
        for dim in [
            worldgen::DimensionId::Overworld,
            worldgen::DimensionId::Nether,
            worldgen::DimensionId::End,
        ] {
            let region_dir = dimension_dir_for(world_dir, dim).join("region");
            let Ok(entries) = std::fs::read_dir(&region_dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(name_str) = path.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if !name_str.starts_with("r.") || !name_str.ends_with(".mca") {
                    continue;
                }
                for compressed in AnvilRegion::read_all_payloads_from_file(&path) {
                    let mut dec = ZlibDecoder::new(compressed.as_slice()).take(1024 * 1024);
                    let mut raw = Vec::new();
                    if dec.read_to_end(&mut raw).is_err() || raw.first() != Some(&0x0A) {
                        continue;
                    }
                    let mut cur = &raw[..];
                    if let Ok((_, NbtTag::Compound(root))) = decode_named_nbt(&mut cur) {
                        on_chunk(dim, &root);
                    }
                }
            }
        }
    }

    /// Scans `region/*.mca` across all dimensions in a single pass and returns `(block_entities, block_ticks)`.
    #[must_use]
    #[allow(clippy::type_complexity)]
    pub fn load_all_block_entities_and_ticks_from_mca(
        world_dir: &Path,
    ) -> (
        Vec<(worldgen::DimensionId, BTreeMap<String, NbtTag>)>,
        Vec<(worldgen::DimensionId, BTreeMap<String, NbtTag>)>,
    ) {
        let mut block_entities = Vec::new();
        let mut block_ticks = Vec::new();
        Self::scan_region_metadata_mca(world_dir, |dim, root| {
            Self::extract_be_and_ticks(dim, root, &mut block_entities, &mut block_ticks);
        });
        (block_entities, block_ticks)
    }

    /// Loads `block_entities` and `block_ticks` for a single chunk `(dim, cx, cz)` from `.mca`.
    #[must_use]
    #[allow(clippy::type_complexity)]
    pub fn load_chunk_block_entities_and_ticks_from_mca(
        world_dir: &Path,
        dim: worldgen::DimensionId,
        cx: i32,
        cz: i32,
    ) -> (
        Vec<(worldgen::DimensionId, BTreeMap<String, NbtTag>)>,
        Vec<(worldgen::DimensionId, BTreeMap<String, NbtTag>)>,
    ) {
        use flate2::read::ZlibDecoder;
        let mut block_entities = Vec::new();
        let mut block_ticks = Vec::new();
        let dim_dir = dimension_dir_for(world_dir, dim);
        let Ok(Some(compressed)) = AnvilRegion::read_chunk_payload_checked(&dim_dir, cx, cz) else {
            return (block_entities, block_ticks);
        };
        let mut dec = ZlibDecoder::new(compressed.as_slice()).take(1024 * 1024);
        let mut raw = Vec::new();
        if dec.read_to_end(&mut raw).is_err() || raw.first() != Some(&0x0A) {
            return (block_entities, block_ticks);
        }
        let mut cur = &raw[..];
        if let Ok((_, NbtTag::Compound(root))) = decode_named_nbt(&mut cur) {
            Self::extract_be_and_ticks(dim, &root, &mut block_entities, &mut block_ticks);
        }
        (block_entities, block_ticks)
    }

    fn extract_be_and_ticks(
        dim: worldgen::DimensionId,
        root: &BTreeMap<String, NbtTag>,
        block_entities: &mut Vec<(worldgen::DimensionId, BTreeMap<String, NbtTag>)>,
        block_ticks: &mut Vec<(worldgen::DimensionId, BTreeMap<String, NbtTag>)>,
    ) {
        if let Some(NbtTag::List(list)) = root.get("block_entities") {
            for tag in list {
                if let NbtTag::Compound(map) = tag {
                    block_entities.push((dim, map.clone()));
                }
            }
        }
        if let Some(NbtTag::List(list)) = root.get("block_ticks") {
            for tag in list {
                if let NbtTag::Compound(map) = tag {
                    block_ticks.push((dim, map.clone()));
                }
            }
        }
    }

    /// Scans `region/*.mca` across all dimensions and returns all Vanilla Anvil `block_entities`.
    #[must_use]
    pub fn load_all_block_entities_from_mca(
        world_dir: &Path,
        _provider: &dyn rad_core::registry_provider::RegistryProvider,
    ) -> Vec<(worldgen::DimensionId, BTreeMap<String, NbtTag>)> {
        Self::load_all_block_entities_and_ticks_from_mca(world_dir).0
    }

    /// Scans `region/*.mca` across all dimensions and returns all Vanilla Anvil `block_ticks`.
    #[must_use]
    pub fn load_all_block_ticks_from_mca(
        world_dir: &Path,
        _provider: &dyn rad_core::registry_provider::RegistryProvider,
    ) -> Vec<(worldgen::DimensionId, BTreeMap<String, NbtTag>)> {
        Self::load_all_block_entities_and_ticks_from_mca(world_dir).1
    }

    /// Snapshots dirty non-protected chunk columns `(dim, cx, cz, revision, column)`
    /// for async saving.
    ///
    /// Only cheap `Arc` clones happen here, i.e. under the caller's world
    /// lock; the expensive NBT + zlib encode is left to the caller via
    /// [`encode_chunk_column_for_storage`], which can run after the lock is
    /// dropped. The snapshots are point-in-time: later world mutations go
    /// through `Arc::make_mut` and never touch the snapshotted allocation,
    /// and their recorded revisions are what [`Self::mark_chunks_saved`]
    /// guards on, so a chunk mutated again in the meantime stays dirty.
    #[must_use]
    pub fn snapshot_dirty_chunk_columns(&self) -> Vec<DirtyChunkColumnSnapshot> {
        if self.world_dir.is_none() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (&(dim, cx, cz), col) in &self.chunks {
            if col.dirty && !self.protected_chunks.contains(&(dim, cx, cz)) {
                out.push((dim, cx, cz, col.revision, col.clone()));
            }
        }
        out
    }

    /// Snapshots dirty non-protected chunks `(dim, cx, cz, revision, encoded_bytes)` for async saving.
    ///
    /// Encodes every dirty chunk inline, so prefer
    /// [`Self::snapshot_dirty_chunk_columns`] + [`encode_chunk_column_for_storage`]
    /// when a world lock is held; this convenience form is kept for callers
    /// that do not hold the lock across the encode.
    pub fn snapshot_dirty_chunks(&self) -> std::io::Result<Vec<DirtyChunkSnapshot>> {
        let mut out = Vec::new();
        for (dim, cx, cz, revision, col) in self.snapshot_dirty_chunk_columns() {
            out.push((
                dim,
                cx,
                cz,
                revision,
                self.encode_chunk_for_storage(dim, &col, cx, cz)?,
            ));
        }
        Ok(out)
    }

    /// Marks chunks clean only if their in-memory revision still matches `expected_revision`.
    pub fn mark_chunks_saved(&mut self, saved: &[(worldgen::DimensionId, i32, i32, u64)]) {
        for &(dim, cx, cz, expected_rev) in saved {
            // Peek first so a revision mismatch (or an already-clean
            // chunk) never pays the copy-on-write clone; clearing `dirty`
            // on a shared column must go through `make_mut` or streamer /
            // save snapshots would observe the flag flip (it feeds the
            // packet-cache fingerprint and the vanilla-light fast path).
            let clear = self
                .chunks
                .get(&(dim, cx, cz))
                .is_some_and(|col| col.dirty && col.revision == expected_rev);
            if clear && let Some(col) = self.chunks.get_mut(&(dim, cx, cz)) {
                Arc::make_mut(col).dirty = false;
            }
        }
    }

    /// Saves all dirty chunks to `.mca` files under `world_dir`. Returns saved chunk count.
    #[allow(dead_code)]
    pub fn save_dirty_chunks(&mut self) -> std::io::Result<usize> {
        let Some(ref dir) = self.world_dir else {
            return Ok(0);
        };
        let dirty_coords: Vec<(worldgen::DimensionId, i32, i32)> = self
            .chunks
            .iter()
            .filter(|(coord, col)| col.dirty && !self.protected_chunks.contains(*coord))
            .map(|(coord, _)| *coord)
            .collect();
        if dirty_coords.is_empty() {
            return Ok(0);
        }

        let mut encoded_by_dim: FxHashMap<worldgen::DimensionId, Vec<(i32, i32, Vec<u8>)>> =
            FxHashMap::default();
        for &(dim, cx, cz) in &dirty_coords {
            let Some(col) = self.chunks.get(&(dim, cx, cz)) else {
                continue;
            };
            let bytes = self.encode_chunk_for_storage(dim, col, cx, cz)?;
            encoded_by_dim.entry(dim).or_default().push((cx, cz, bytes));
        }

        let mut saved = 0usize;
        for (dim, entries) in &encoded_by_dim {
            let dim_dir = dimension_dir_for(dir, *dim);
            let batch: Vec<(i32, i32, &[u8])> = entries
                .iter()
                .map(|(cx, cz, bytes)| (*cx, *cz, bytes.as_slice()))
                .collect();
            AnvilRegion::write_subdir_chunk_payload_batch(&dim_dir, "region", &batch)?;
            for (cx, cz, _) in entries {
                // `make_mut`, as in `mark_chunks_saved`: snapshots holding
                // this column's Arc must not observe the dirty flip.
                let clear = self
                    .chunks
                    .get(&(*dim, *cx, *cz))
                    .is_some_and(|col| col.dirty);
                if clear && let Some(col_mut) = self.chunks.get_mut(&(*dim, *cx, *cz)) {
                    Arc::make_mut(col_mut).dirty = false;
                }
                saved += 1;
            }
        }
        Ok(saved)
    }

    /// Prepares a chunk-generation batch that can run without holding the world lock.
    ///
    /// The returned [`GenerationHandles`] own cloned `Arc`s (the cached vanilla
    /// generator and the registry provider) plus copies of the small palette and
    /// seed values, so they stay valid while the world is mutated elsewhere.
    ///
    /// # Concurrency contract
    ///
    /// * This method takes `&self` and only holds the generator-cache mutex for
    ///   the short lookup/creation below.
    /// * Generation ([`GenerationHandles::generate`] and friends) never touches
    ///   [`WorldState`], so callers should release any world lock before running
    ///   it and re-acquire a write lock only for [`Self::insert_generated_chunks`].
    /// * The generator cache is keyed by `(dimension, seed)`. A world uses one
    ///   seed for its lifetime and [`Self::with_generator`] clears the cache, so
    ///   handles can never mix generators from different seeds.
    #[must_use]
    pub fn prepare_generation(&self, dim: worldgen::DimensionId) -> GenerationHandles {
        let vanilla = self
            .generator_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .resolve(
                self.generator,
                self.worldgen_palette,
                self.datapack_path.as_deref(),
                self.registries.provider().as_ref(),
                dim,
            );
        GenerationHandles {
            dim,
            world_dir: self.world_dir.clone(),
            generator: self.generator,
            palette: self.worldgen_palette,
            provider: self.registries.provider().clone(),
            registries: Arc::clone(&self.registries),
            vanilla,
            worldgen: self.worldgen_guests.clone(),
        }
    }

    /// Inserts a generated batch into the chunk store under the write lock.
    ///
    /// Applies the same bookkeeping as the original in-lock generation path:
    /// columns are visited in input order, a coordinate that is not cached yet
    /// triggers `evict_if_full` first, protected columns are recorded,
    /// and every insert advances the access counter. Coordinates that are
    /// already cached are left untouched (never overwritten by generated
    /// content); `results` returns the actual in-world column for each input.
    ///
    /// Generated columns are wrapped in one `Arc` each (plan 8.5): the map
    /// and the returned results share that allocation, so inserting a wave
    /// for a streamer no longer deep-clones every column. The world-side
    /// copy is detached by `Arc::make_mut` on the first later mutation,
    /// which is exactly what preserves the streamer's snapshot isolation.
    pub fn insert_generated_chunks(
        &mut self,
        dim: worldgen::DimensionId,
        generated: Vec<(i32, i32, ChunkColumn, bool)>,
    ) -> Vec<(i32, i32, Arc<ChunkColumn>)> {
        let tagged = generated
            .into_iter()
            .map(|(cx, cz, col, protected)| (cx, cz, col, protected, None))
            .collect();
        self.insert_generated_chunks_tagged(dim, tagged)
    }

    /// [`Self::insert_generated_chunks`] carrying an optional on-disk
    /// `DataVersion` per column. `Some(version)` updates the blending mark for
    /// the coordinate (`version` older than the current one marks it);
    /// `None` leaves any existing mark untouched.
    fn insert_generated_chunks_tagged(
        &mut self,
        dim: worldgen::DimensionId,
        generated: Vec<(i32, i32, ChunkColumn, bool, Option<i32>)>,
    ) -> Vec<(i32, i32, Arc<ChunkColumn>)> {
        let mut results = Vec::with_capacity(generated.len());
        for (cx, cz, col, protected, data_version) in generated {
            let key = (dim, cx, cz);
            if !self.chunks.contains_key(&key) {
                self.evict_if_full();
            }
            if protected {
                self.protected_chunks.insert(key);
            }
            if let Some(existing) = self.chunks.get(&key) {
                // Never overwrite an already-cached column with freshly
                // generated content; return the actual in-world column.
                // Already-cached columns keep their load-time access stamp
                // (plan 8.3): recency is updated only on insert. No packet
                // invalidation here: the column (and therefore every key
                // derived from it) is unchanged.
                results.push((cx, cz, existing.clone()));
            } else {
                // Fresh column for this coordinate (plan item A2): its
                // revision starts at the generated/loaded value, which can
                // collide with a previous lifetime's packet-cache key, so
                // drop any entries for the coordinate first. This also
                // catches a stale entry a streamer re-inserted from a
                // pre-eviction snapshot after the eviction invalidation
                // ran. (When this insert previously replaced an existing
                // column this would be the replacement hook; today
                // existing columns are never overwritten, above.)
                self.packet_cache.remove_chunk(dim, cx, cz);
                self.record_access(key);
                if let Some(version) = data_version {
                    self.needs_blending.remove(&key);
                    if version < rad_version::WORLD_DATA_VERSION_26_3 {
                        self.needs_blending.insert(key);
                    }
                }
                let shared = Arc::new(col);
                self.chunks.insert(key, Arc::clone(&shared));
                results.push((cx, cz, shared));
            }
        }
        results
    }

    /// Generates multiple chunks in parallel using rayon's thread pool.
    ///
    /// Convenience wrapper around [`Self::prepare_generation`],
    /// [`GenerationHandles::generate`] and [`Self::insert_generated_chunks`].
    /// Because it takes `&mut self`, a caller holding a write guard keeps that
    /// guard for the whole generation; to let other threads use the world while
    /// chunks generate, call the three steps separately and drop the guard in
    /// between.
    #[must_use]
    pub fn generate_chunks_parallel(
        &mut self,
        dim: worldgen::DimensionId,
        coords: Vec<(i32, i32)>,
    ) -> Vec<(i32, i32, Arc<ChunkColumn>)> {
        let handles = self.prepare_generation(dim);
        let generated = handles.generate_tagged(coords);
        self.insert_generated_chunks_tagged(dim, generated)
    }

    /// Generates chunks in parallel with configurable batch size for optimal work-stealing.
    ///
    /// Same lock contract as [`Self::generate_chunks_parallel`].
    #[must_use]
    pub fn generate_chunks_parallel_sized(
        &mut self,
        dim: worldgen::DimensionId,
        coords: Vec<(i32, i32)>,
        batch_size: usize,
    ) -> Vec<(i32, i32, Arc<ChunkColumn>)> {
        if batch_size == 0 || batch_size >= coords.len() {
            return self.generate_chunks_parallel(dim, coords);
        }
        let handles = self.prepare_generation(dim);
        let generated = handles.generate_sized_tagged(coords, batch_size);
        self.insert_generated_chunks_tagged(dim, generated)
    }

    /// Advances the access counter and records `coord` as most-recently used
    /// in both the checkpoint-facing `access_order` map and the LRU index.
    fn record_access(&mut self, coord: (worldgen::DimensionId, i32, i32)) {
        self.access_counter = self.access_counter.wrapping_add(1);
        let counter = self.access_counter;
        if let Some(old) = self.access_order.insert(coord, counter) {
            self.access_index
                .remove(&(old, coord.0 as u8, coord.1, coord.2));
        }
        self.access_index
            .insert((counter, coord.0 as u8, coord.1, coord.2), coord);
    }

    /// Removes `coord` from both access maps (eviction).
    fn forget_access(&mut self, coord: &(worldgen::DimensionId, i32, i32)) {
        if let Some(old) = self.access_order.remove(coord) {
            self.access_index
                .remove(&(old, coord.0 as u8, coord.1, coord.2));
        }
    }

    /// Loads `(cx, cz)` in `dim` if absent ([`Self::evict_if_full`] first).
    ///
    /// Plan 8.3: the LRU access stamp is recorded only when a NEW chunk is
    /// inserted, so eviction recency reflects load time. Repeated reads of
    /// an already-cached chunk (the overwhelmingly common case via
    /// `get_block_in`/`cached_block_in`) skip the `access_order`/
    /// `access_index` updates entirely. Tradeoff: a hot chunk that stays
    /// loaded a long time can become the eviction victim ahead of a colder
    /// but newer chunk.
    fn ensure_loaded(&mut self, dim: worldgen::DimensionId, cx: i32, cz: i32) {
        if !self.chunks.contains_key(&(dim, cx, cz)) {
            self.evict_if_full();
            let handles = self.prepare_generation(dim);
            let (col, protected, data_version) = handles.load_or_generate_tagged(cx, cz);
            if protected {
                self.protected_chunks.insert((dim, cx, cz));
            }
            // Old-chunk blending hook: a vanilla column loaded from disk
            // older than the current DataVersion (or with no DataVersion at
            // all) is recorded for the generator. RAD1 payloads and freshly
            // generated columns report `None` and clear any stale mark.
            self.needs_blending.remove(&(dim, cx, cz));
            if data_version.is_some_and(|v| v < rad_version::WORLD_DATA_VERSION_26_3) {
                self.needs_blending.insert((dim, cx, cz));
            }
            // Plan item A2: the freshly loaded/generated column's revision
            // can match a previous lifetime's packet-cache key (reload
            // resets it), so invalidate the coordinate's cached packets
            // before the new column becomes visible. The eviction hook in
            // `evict_if_full` handles the normal path; this also drops a
            // stale entry a streamer re-inserted from a pre-eviction
            // snapshot between eviction and this reload.
            self.packet_cache.remove_chunk(dim, cx, cz);
            self.record_access((dim, cx, cz));
            self.chunks.insert((dim, cx, cz), Arc::new(col));
        }
    }

    /// Ensures `(cx, cz)` in `dim` is loaded and returns a shared handle to
    /// its column (plan 8.5).
    ///
    /// Read/encode paths should use this: cloning the `Arc` is O(1) and,
    /// unlike `get_or_load_mut`, never triggers a copy-on-write
    /// clone. The returned snapshot is isolated from later world mutations
    /// (they detach via `Arc::make_mut`).
    #[must_use]
    pub fn get_or_load_arc(
        &mut self,
        dim: worldgen::DimensionId,
        cx: i32,
        cz: i32,
    ) -> Arc<ChunkColumn> {
        self.ensure_loaded(dim, cx, cz);
        Arc::clone(&self.chunks[&(dim, cx, cz)])
    }

    /// Ensures `(cx, cz)` in `dim` is loaded and returns its column mutably.
    ///
    /// This is the world's copy-on-write boundary (plan 8.5):
    /// `Arc::make_mut` clones the column iff a streamer or save snapshot
    /// still shares the allocation, so every mutation made through the
    /// returned reference (block/biome writes and their revision bumps,
    /// `block_entities`/`block_ticks` updates) leaves those snapshots
    /// pointing at the pre-mutation column. Callers that may not need to
    /// mutate (protected-chunk and unchanged-value checks) should peek
    /// through [`Self::get_or_load_arc`] first to avoid the clone.
    fn get_or_load_mut(
        &mut self,
        dim: worldgen::DimensionId,
        cx: i32,
        cz: i32,
    ) -> &mut ChunkColumn {
        self.ensure_loaded(dim, cx, cz);
        Arc::make_mut(
            self.chunks
                .get_mut(&(dim, cx, cz))
                .expect("chunk was just inserted"),
        )
    }

    fn evict_if_full(&mut self) {
        // Coordinates whose flush failed during this pass: skipped for
        // the remaining evictions instead of wedging the whole pass
        // (and retried on the next pass, after the chunk may change).
        //
        // The victim is picked from the BTree LRU index (smallest access
        // counter first). The old O(N) `min_by_key` scan over `chunks` is
        // kept only as a fallback for a chunk missing from the index
        // (treated as counter 0, i.e. oldest, as before).
        //
        // Flush still encodes + writes synchronously before removal: this
        // runs under `&mut self` from synchronous callers
        // (`get_or_load_mut`, `insert_generated_chunks`) that hold the
        // caller's world write guard, so the lock cannot be dropped here
        // without an async/deferred-eviction redesign. Removing first and
        // encoding after would lose the chunk if the flush failed, so
        // save-before-evict order is preserved exactly.
        let mut failed = FxHashSet::default();
        while self.chunks.len() >= self.max_cached_chunks {
            let oldest = self
                .access_index
                .values()
                .find(|coord| !failed.contains(*coord) && self.chunks.contains_key(*coord))
                .copied()
                .or_else(|| {
                    self.chunks
                        .keys()
                        .filter(|coord| !failed.contains(*coord))
                        .min_by_key(|coord| self.access_order.get(*coord).copied().unwrap_or(0))
                        .copied()
                });
            let Some(coord) = oldest else {
                break;
            };
            // Peek first: a dirty chunk whose flush fails stays cached
            // (with a loud log) instead of being silently discarded.
            let Some(col) = self.chunks.get(&coord) else {
                self.forget_access(&coord);
                self.chunk_light.remove(&coord);
                self.pending_light_updates.remove(&coord);
                self.needs_blending.remove(&coord);
                // Column already gone from the store: its cached packets
                // belong to a dead lifetime (plan item A2).
                self.packet_cache.remove_chunk(coord.0, coord.1, coord.2);
                continue;
            };
            if col.dirty
                && !self.protected_chunks.contains(&coord)
                && let Some(ref dir) = self.world_dir
            {
                match self.encode_chunk_for_storage(coord.0, col, coord.1, coord.2) {
                    Ok(bytes) => {
                        let dim_dir = dimension_dir_for(dir, coord.0);
                        if let Err(err) =
                            AnvilRegion::write_chunk_payload(&dim_dir, coord.1, coord.2, &bytes)
                        {
                            warn!(
                                dim = ?coord.0,
                                cx = coord.1,
                                cz = coord.2,
                                %err,
                                "failed to flush evicted dirty chunk; keeping it cached"
                            );
                            failed.insert(coord);
                            continue;
                        }
                    }
                    Err(err) => {
                        warn!(
                            dim = ?coord.0,
                            cx = coord.1,
                            cz = coord.2,
                            %err,
                            "failed to encode evicted dirty chunk; keeping it cached"
                        );
                        failed.insert(coord);
                        continue;
                    }
                }
            }
            self.forget_access(&coord);
            self.chunks.remove(&coord);
            self.chunk_light.remove(&coord);
            self.pending_light_updates.remove(&coord);
            self.needs_blending.remove(&coord);
            // Plan item A2: drop this coordinate's cached packets with the
            // column. Without this a later reload (revision reset to the
            // loaded value) could hit the pre-eviction entry — e.g. the
            // packet encoded before an edit that was saved and flushed by
            // this very eviction — and replay stale bytes. A streamer
            // still encoding its pre-eviction snapshot may re-insert an
            // entry afterwards, but the fresh-insert hooks in
            // `ensure_loaded`/`insert_generated_chunks` drop it again
            // before the reloaded column is served.
            self.packet_cache.remove_chunk(coord.0, coord.1, coord.2);
        }
        // Plan 7.3: every remaining candidate failed its flush in this
        // round (e.g. disk full), so the cache stays over its limit with
        // the chunks kept cached rather than discarded. Log once per
        // eviction round instead of looping forever on the same victims.
        if self.chunks.len() >= self.max_cached_chunks {
            warn!(
                cached = self.chunks.len(),
                limit = self.max_cached_chunks,
                failed_flushes = failed.len(),
                "chunk cache exceeds limit due to failed flushes; keeping chunks cached"
            );
        }
    }

    /// Snapshot of the coordinates currently held in the chunk cache
    /// (plan 7.1 insert-only-set pruning).
    #[must_use]
    pub(crate) fn loaded_chunk_coords(&self) -> FxHashSet<ChunkCoord> {
        self.chunks.keys().copied().collect()
    }
}

/// One cached vanilla generator plus its resolved block palette for a dimension.
///
/// Held behind an `Arc` so chunk-generation workers share a single instance
/// instead of rebuilding the noise/density state for every chunk.
#[derive(Clone)]
enum CachedVanillaGenerator {
    // Boxed: the Overworld variant (generator Arc + full block palette)
    // is far larger than the Arc-only Nether/End variants.
    Overworld(Box<CachedOverworldGenerator>),
    Nether(
        Arc<vanilla::nether::VanillaNetherGenerator>,
        vanilla::nether::NetherBlockPalette,
    ),
    End(
        Arc<vanilla::end::VanillaEndGenerator>,
        vanilla::end::EndBlockPalette,
    ),
}

/// A cached Overworld generator together with the palette it renders with and
/// how it was constructed.
#[derive(Clone)]
struct CachedOverworldGenerator {
    generator: Arc<vanilla::VanillaOverworldGenerator>,
    palette: vanilla::VanillaBlockPalette,
    /// Provenance of `generator`, inspected by tests to distinguish the
    /// datapack-backed path from the approximation.
    #[cfg_attr(not(test), allow(dead_code))]
    source: GeneratorSource,
}

/// How a cached Overworld generator was constructed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GeneratorSource {
    /// Hand-written approximation ([`vanilla::VanillaOverworldGenerator::new`]).
    Approximation,
    /// Vanilla datapack ([`vanilla::VanillaOverworldGenerator::from_datapack_checked`]).
    Datapack,
}

impl CachedVanillaGenerator {
    fn generate(&self, cx: i32, cz: i32) -> ChunkColumn {
        match self {
            Self::Overworld(cached) => cached.generator.generate_chunk(cx, cz, &cached.palette),
            Self::Nether(generator, palette) => generator.generate_chunk(cx, cz, palette),
            Self::End(generator, palette) => generator.generate_chunk(cx, cz, palette),
        }
    }
}

/// Per-[`WorldState`] cache of vanilla generators keyed by `(dimension, seed)`.
///
/// A world's seed is fixed for its lifetime: it is configured once through
/// [`WorldState::with_generator`], which clears this cache. Entries for any
/// other seed are dropped on every query, so a reconfigured world can never
/// reuse stale generator state. The worldgen palette is likewise fixed when
/// the world is constructed, so `(dimension, seed)` fully identifies an entry.
#[derive(Default)]
struct GeneratorCache {
    entries: FxHashMap<(worldgen::DimensionId, i64), CachedVanillaGenerator>,
}

impl GeneratorCache {
    fn clear(&mut self) {
        self.entries.clear();
    }

    fn resolve(
        &mut self,
        generator: worldgen::WorldGenerator,
        palette: Option<worldgen::WorldgenPalette>,
        datapack_path: Option<&Path>,
        provider: &dyn rad_core::registry_provider::RegistryProvider,
        dim: worldgen::DimensionId,
    ) -> Option<CachedVanillaGenerator> {
        let worldgen::WorldGenerator::Seeded(seed) = generator else {
            return None;
        };
        let palette = palette?;
        self.entries.retain(|key, _| key.1 == seed);
        if let Some(cached) = self.entries.get(&(dim, seed)) {
            return Some(cached.clone());
        }
        let cached = match dim {
            worldgen::DimensionId::Overworld => CachedVanillaGenerator::Overworld(Box::new(
                cached_overworld_generator(seed, &palette, datapack_path, provider),
            )),
            worldgen::DimensionId::Nether => CachedVanillaGenerator::Nether(
                cached_nether_generator(seed, &palette, datapack_path, provider),
                vanilla::nether::NetherBlockPalette::from_worldgen(&palette),
            ),
            worldgen::DimensionId::End => CachedVanillaGenerator::End(
                cached_end_generator(seed, datapack_path, provider),
                vanilla::end::EndBlockPalette::from_worldgen(&palette),
            ),
        };
        self.entries.insert((dim, seed), cached.clone());
        Some(cached)
    }
}

/// Builds the Overworld generator for `seed`, preferring the vanilla datapack.
///
/// The datapack is parsed at most once per cached `(dimension, seed)` entry and
/// the resulting generator is then shared through the cache; it is never
/// rebuilt per chunk. When no datapack is available, or it cannot provide the
/// required noise router, generation falls back to the hand-written
/// approximation from [`vanilla::VanillaOverworldGenerator::new`].
fn cached_overworld_generator(
    seed: i64,
    palette: &worldgen::WorldgenPalette,
    datapack_path: Option<&Path>,
    provider: &dyn rad_core::registry_provider::RegistryProvider,
) -> CachedOverworldGenerator {
    let palette = vanilla::VanillaBlockPalette::from_worldgen(palette);
    let Some(path) = datapack_path else {
        return CachedOverworldGenerator {
            generator: Arc::new(vanilla::VanillaOverworldGenerator::new(seed)),
            palette,
            source: GeneratorSource::Approximation,
        };
    };
    let pack = vanilla::datapack::VanillaDatapack::load_from_jar_or_fallback(Some(path));
    match vanilla::VanillaOverworldGenerator::from_datapack_checked(seed, &pack, provider) {
        Ok(generator) => CachedOverworldGenerator {
            generator: Arc::new(generator),
            palette,
            source: GeneratorSource::Datapack,
        },
        Err(reason) => {
            warn!(
                datapack = %path.display(),
                %reason,
                "vanilla datapack generator unavailable; falling back to the hand-written approximation"
            );
            CachedOverworldGenerator {
                generator: Arc::new(vanilla::VanillaOverworldGenerator::new(seed)),
                palette,
                source: GeneratorSource::Approximation,
            }
        }
    }
}

fn cached_nether_generator(
    seed: i64,
    _palette: &worldgen::WorldgenPalette,
    datapack_path: Option<&Path>,
    provider: &dyn rad_core::registry_provider::RegistryProvider,
) -> Arc<vanilla::nether::VanillaNetherGenerator> {
    let Some(path) = datapack_path else {
        return Arc::new(vanilla::nether::VanillaNetherGenerator::new(seed));
    };
    let pack = vanilla::datapack::VanillaDatapack::load_from_jar_or_fallback(Some(path));
    match vanilla::nether::VanillaNetherGenerator::from_datapack_checked(seed, &pack, provider) {
        Ok(generator) => Arc::new(generator),
        Err(reason) => {
            warn!(
                datapack = %path.display(),
                %reason,
                "vanilla nether datapack generator unavailable; falling back to the hand-written approximation"
            );
            Arc::new(vanilla::nether::VanillaNetherGenerator::new(seed))
        }
    }
}

fn cached_end_generator(
    seed: i64,
    datapack_path: Option<&Path>,
    provider: &dyn rad_core::registry_provider::RegistryProvider,
) -> Arc<vanilla::end::VanillaEndGenerator> {
    let Some(path) = datapack_path else {
        return Arc::new(vanilla::end::VanillaEndGenerator::new(seed));
    };
    let pack = vanilla::datapack::VanillaDatapack::load_from_jar_or_fallback(Some(path));
    match vanilla::end::VanillaEndGenerator::from_datapack_checked(seed, &pack, provider) {
        Ok(generator) => Arc::new(generator),
        Err(reason) => {
            warn!(
                datapack = %path.display(),
                %reason,
                "vanilla end datapack generator unavailable; falling back to the hand-written approximation"
            );
            Arc::new(vanilla::end::VanillaEndGenerator::new(seed))
        }
    }
}

/// Resolves the vanilla datapack used by the in-game generator.
///
/// The versions directory is provided at startup (`--versions-dir` or the
/// config directory) and stored by the ABI layer, so it is already reachable
/// here. The datapack is looked up under `<versions>/<minecraft_version>/`:
///
/// 1. `server-<version>.jar` (the vanilla server jar), if present;
/// 2. the version directory itself when it contains an extracted
///    `data/minecraft/worldgen` tree.
///
/// Returns `None` when neither exists, in which case seeded generation keeps
/// using the hand-written approximation.
fn default_datapack_path() -> Option<PathBuf> {
    let versions_dir = crate::abi::runtime_versions_dir()?;
    let version = rad_core::MINECRAFT_VERSION;
    let version_dir = versions_dir.join(version);
    let jar = version_dir.join(format!("server-{version}.jar"));
    if jar.is_file() {
        return Some(jar);
    }
    datapack_root(&version_dir)
}

/// Normalizes `path` to a root the datapack loader understands.
///
/// Accepts a jar file, a directory containing `data/minecraft/worldgen`, or
/// the `data/minecraft/worldgen` directory itself (its ancestor root is
/// returned, as the loader expects entries prefixed with `data/minecraft/`).
fn datapack_root(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_path_buf());
    }
    if !path.is_dir() {
        return None;
    }
    if path
        .join("data")
        .join("minecraft")
        .join("worldgen")
        .is_dir()
    {
        return Some(path.to_path_buf());
    }
    if path.ends_with(Path::new("data").join("minecraft").join("worldgen")) {
        return path.ancestors().nth(3).map(Path::to_path_buf);
    }
    None
}

/// Snapshot of everything needed to generate chunk columns without the world lock.
///
/// Obtain one with [`WorldState::prepare_generation`] under a short read lock,
/// generate with [`Self::generate`] (rayon) or [`Self::load_or_generate`], then
/// hand the columns back through [`WorldState::insert_generated_chunks`] under a
/// short write lock. Handles are cheap to clone: they hold one `Arc` per cached
/// vanilla generator plus the `Arc` registry provider, and copy the palette and
/// seed values.
#[derive(Clone)]
pub struct GenerationHandles {
    dim: worldgen::DimensionId,
    world_dir: Option<PathBuf>,
    generator: worldgen::WorldGenerator,
    palette: Option<worldgen::WorldgenPalette>,
    provider: Arc<dyn rad_core::registry_provider::RegistryProvider>,
    /// Full registries for validating worldgen-guest block states via
    /// `block_by_state_ref` (the provider alone would lose the
    /// memoized-cache fast path).
    registries: Arc<Version26_3Registries>,
    vanilla: Option<CachedVanillaGenerator>,
    /// WASM worldgen guests applied to freshly generated columns
    /// (never to disk-loaded ones); `None` keeps vanilla output
    /// byte-identical.
    worldgen: Option<Arc<crate::radon::WorldgenGuestRegistry>>,
}

/// Decodes a persisted chunk payload, reporting the stored vanilla
/// `DataVersion` when the payload is vanilla NBT.
///
/// RAD1 payloads (RadByte's own storage format) carry no `DataVersion` and
/// return `None`. A vanilla NBT chunk without a `DataVersion` tag reports
/// `Some(0)` so callers treat it as pre-modern terrain (blending).
///
/// The payload is decompressed once here (bounded like the Anvil decoder) to
/// dispatch on the NBT marker; RAD1 payloads are then handed to the shared
/// decoder unchanged, so the legacy path decompresses twice but the vanilla
/// path (the one that can need blending) decompresses once.
fn decode_storage_payload_with_data_version(
    compressed: &[u8],
    provider: &dyn rad_core::registry_provider::RegistryProvider,
) -> std::result::Result<(ChunkColumn, Option<i32>), anvil::AnvilDecodeError> {
    use flate2::read::ZlibDecoder;

    // Mirrors the Anvil decoder's 1 MiB uncompressed cap.
    const MAX_RAW_BYTES: u64 = 1024 * 1024;
    let mut dec = ZlibDecoder::new(compressed).take(MAX_RAW_BYTES + 1);
    let mut raw = Vec::new();
    if dec.read_to_end(&mut raw).is_err() || raw.len() as u64 > MAX_RAW_BYTES {
        return Err(anvil::AnvilDecodeError::ForeignOrCorrupt);
    }
    if raw.first() == Some(&0x0A) {
        let imported =
            ChunkColumn::decode_vanilla_nbt_chunk_with_metadata_and_provider(&raw, provider)?;
        Ok((imported.column, Some(imported.data_version.unwrap_or(0))))
    } else {
        let column = ChunkColumn::decode_storage_bytes_checked_with(compressed, provider)?;
        Ok((column, None))
    }
}

impl GenerationHandles {
    /// Generates one chunk column for these handles' dimension, reading Anvil
    /// storage first when the world is persisted.
    ///
    /// Returns the column and whether it is protected from overwrite (the
    /// on-disk payload was corrupt or foreign).
    #[must_use]
    pub fn load_or_generate(&self, cx: i32, cz: i32) -> (ChunkColumn, bool) {
        let (column, protected, _) = self.load_or_generate_tagged(cx, cz);
        (column, protected)
    }

    /// [`Self::load_or_generate`] plus the on-disk vanilla `DataVersion` when
    /// the column was loaded from a vanilla NBT payload (`None` for RAD1
    /// payloads and fresh generation). A missing `DataVersion` tag reports
    /// `Some(0)`.
    fn load_or_generate_tagged(&self, cx: i32, cz: i32) -> (ChunkColumn, bool, Option<i32>) {
        let Some(base_dir) = self.world_dir.as_deref() else {
            return (self.generate_fresh_chunk(cx, cz), false, None);
        };
        let dir = dimension_dir_for(base_dir, self.dim);
        let provider_ref = self.provider.as_ref();
        match AnvilRegion::read_chunk_payload_checked(&dir, cx, cz) {
            Ok(Some(payload)) => {
                match decode_storage_payload_with_data_version(&payload, provider_ref) {
                    Ok((col, data_version)) => (col, false, data_version),
                    Err(_) => {
                        warn!(
                            dim = ?self.dim,
                            cx, cz, "chunk in .mca is foreign or corrupt; protecting from overwrite"
                        );
                        (self.default_chunk(cx, cz), true, None)
                    }
                }
            }
            Ok(None) => (self.generate_fresh_chunk(cx, cz), false, None),
            Err(_) => {
                warn!(
                    dim = ?self.dim,
                    cx, cz, "chunk header/sector in .mca is corrupt; protecting from overwrite"
                );
                (self.default_chunk(cx, cz), true, None)
            }
        }
    }

    /// Generates `coords` in parallel on rayon's pool, preserving input order.
    ///
    /// Every worker shares the cached generator through an `Arc`; no world lock
    /// is needed or taken.
    #[must_use]
    pub fn generate(&self, coords: Vec<(i32, i32)>) -> Vec<(i32, i32, ChunkColumn, bool)> {
        let handles = self.clone();
        generate_chunk_batch_parallel(coords, move |cx, cz| {
            let (col, protected) = handles.load_or_generate(cx, cz);
            (cx, cz, col, protected)
        })
    }

    /// [`Self::generate`] carrying each column's on-disk `DataVersion`
    /// (`None` for fresh generation and RAD1 payloads) so the world can track
    /// old chunks for blending. Private: the public batch shape stays stable
    /// for callers that do not care about blending.
    fn generate_tagged(
        &self,
        coords: Vec<(i32, i32)>,
    ) -> Vec<(i32, i32, ChunkColumn, bool, Option<i32>)> {
        let handles = self.clone();
        generate_chunk_batch_parallel(coords, move |cx, cz| {
            let (col, protected, data_version) = handles.load_or_generate_tagged(cx, cz);
            (cx, cz, col, protected, data_version)
        })
    }

    /// Async variant of [`Self::generate`] for tokio callers (plan 8.15).
    ///
    /// The rayon batch (`.mca` reads via [`Self::load_or_generate`] plus
    /// generation) runs inside a single `tokio::task::spawn_blocking` with
    /// owned inputs (a cloned [`GenerationHandles`] and the coordinate
    /// vector), so a tokio worker is never parked on rayon/file I/O. If the
    /// blocking task panics, an empty wave is returned (the caller simply
    /// inserts nothing, matching a wave that produced no new columns);
    /// input order is otherwise preserved exactly as in [`Self::generate`].
    #[must_use]
    pub async fn generate_wave_async(
        &self,
        coords: Vec<(i32, i32)>,
    ) -> Vec<(i32, i32, ChunkColumn, bool)> {
        let handles = self.clone();
        tokio::task::spawn_blocking(move || handles.generate(coords))
            .await
            .unwrap_or_default()
    }

    /// Batched variant of [`Self::generate`] for better rayon work-stealing.
    #[must_use]
    pub fn generate_sized(
        &self,
        coords: Vec<(i32, i32)>,
        batch_size: usize,
    ) -> Vec<(i32, i32, ChunkColumn, bool)> {
        let handles = self.clone();
        async_chunks::generate_chunk_batch_parallel_sized(
            coords,
            move |cx, cz| {
                let (col, protected) = handles.load_or_generate(cx, cz);
                (cx, cz, col, protected)
            },
            batch_size,
        )
    }

    /// [`Self::generate_sized`] carrying `DataVersion` metadata (see
    /// [`Self::generate_tagged`]).
    fn generate_sized_tagged(
        &self,
        coords: Vec<(i32, i32)>,
        batch_size: usize,
    ) -> Vec<(i32, i32, ChunkColumn, bool, Option<i32>)> {
        if batch_size == 0 || batch_size >= coords.len() {
            return self.generate_tagged(coords);
        }
        let handles = self.clone();
        async_chunks::generate_chunk_batch_parallel_sized(
            coords,
            move |cx, cz| {
                let (col, protected, data_version) = handles.load_or_generate_tagged(cx, cz);
                (cx, cz, col, protected, data_version)
            },
            batch_size,
        )
    }

    fn default_chunk(&self, cx: i32, cz: i32) -> ChunkColumn {
        if let Some(cached) = &self.vanilla {
            return cached.generate(cx, cz);
        }
        default_chunk_uncached(self.generator, self.palette, self.dim, cx, cz)
    }

    /// Generates a brand-new column: vanilla first, then the optional
    /// WASM worldgen guest overwrite. Disk-loaded and protected
    /// placeholder columns never pass through here.
    fn generate_fresh_chunk(&self, cx: i32, cz: i32) -> ChunkColumn {
        self.apply_worldgen_guest(self.default_chunk(cx, cz), cx, cz)
    }

    /// Lets a registered WASM worldgen guest overwrite the block
    /// states of a freshly vanilla-generated column (Stage 2b-2 MVP
    /// semantics: biomes, structures, and other vanilla inputs stand;
    /// only block states are replaced).
    ///
    /// The guest buffer is section-major — index
    /// `((y-min_y) << 8) | ((z&15) << 4) | (x&15)` over
    /// `min_y..min_y+height` — matching `ChunkSection`'s
    /// `(y << 8) | (z << 4) | x` indexing within each 16x16x16 section
    /// (see `anvil/mod.rs`), so each guest section copies verbatim into
    /// the column's section window for this dimension. Sections
    /// outside the window are untouched. Every distinct state in the
    /// buffer is validated via `block_by_state_ref`; any invalid
    /// state declines the whole chunk. Decline, trap, timeout, and
    /// invalid buffers all keep the vanilla column unchanged — guest
    /// failures can never fail generation.
    fn apply_worldgen_guest(&self, mut col: ChunkColumn, cx: i32, cz: i32) -> ChunkColumn {
        let Some(registry) = &self.worldgen else {
            return col;
        };
        if registry.is_empty() {
            return col;
        }
        let seed = match self.generator {
            worldgen::WorldGenerator::Seeded(seed) => seed,
            worldgen::WorldGenerator::Flat => 0,
        };
        let min_y = self.dim.min_y();
        let height = self.dim.height();
        let Some(blocks) = registry.generate_chunk_blocks(
            Arc::clone(&self.provider),
            cx,
            cz,
            seed,
            self.dim.type_id(),
            min_y,
            height,
        ) else {
            return col;
        };
        let expected = (16usize * 16) * usize::try_from(height).unwrap_or(0);
        if blocks.len() != expected {
            return col;
        }
        // Validate every distinct state once (chunk buffers typically
        // hold a handful of distinct states, so this stays cheap).
        let mut seen: FxHashSet<u16> = FxHashSet::default();
        for &state in &blocks {
            if seen.insert(state) && self.registries.block_by_state_ref(state).is_none() {
                registry.note_invalid_blocks(cx, cz, state);
                return col;
            }
        }
        // Bulk-write the guest sections directly (no per-block
        // revision churn), collapsing uniform sections.
        let window = ChunkColumn::section_range_for(min_y, height);
        let section_count = (height / 16) as usize;
        for offset in 0..section_count {
            let Some(sec_idx) = window.start.checked_add(offset) else {
                break;
            };
            let guest = &blocks[offset * 4096..(offset + 1) * 4096];
            let Some(sec) = col.sections.get_mut(sec_idx) else {
                break;
            };
            *sec = if guest.iter().all(|&state| state == guest[0]) {
                anvil::ChunkSection::Uniform(guest[0])
            } else {
                match guest.try_into() {
                    Ok(arr) => anvil::ChunkSection::Blocks(Box::new(arr)),
                    Err(_) => break,
                }
            };
        }
        // Replicate `set_block`'s invalidation exactly once for the
        // whole overwrite: preserved vanilla light no longer describes
        // these blocks.
        col.vanilla_light = None;
        col.dirty = true;
        col.revision = col.revision.wrapping_add(1);
        col
    }
}

/// Builds a chunk without a cached generator, matching the pre-cache behavior.
fn default_chunk_uncached(
    generator: worldgen::WorldGenerator,
    palette: Option<worldgen::WorldgenPalette>,
    dim: worldgen::DimensionId,
    cx: i32,
    cz: i32,
) -> ChunkColumn {
    match (generator, dim, palette.as_ref()) {
        (worldgen::WorldGenerator::Flat, worldgen::DimensionId::Overworld, _) => {
            ChunkColumn::flat()
        }
        (worldgen::WorldGenerator::Flat, _, Some(pal)) => {
            worldgen::generate_seeded_chunk_with(0, dim, cx, cz, pal)
        }
        (worldgen::WorldGenerator::Seeded(seed), worldgen::DimensionId::Overworld, Some(pal)) => {
            let vpal = vanilla::VanillaBlockPalette::from_worldgen(pal);
            vanilla::VanillaOverworldGenerator::new(seed).generate_chunk(cx, cz, &vpal)
        }
        (worldgen::WorldGenerator::Seeded(seed), worldgen::DimensionId::Nether, Some(pal)) => {
            let npal = vanilla::nether::NetherBlockPalette::from_worldgen(pal);
            vanilla::nether::VanillaNetherGenerator::new(seed).generate_chunk(cx, cz, &npal)
        }
        (worldgen::WorldGenerator::Seeded(seed), worldgen::DimensionId::End, Some(pal)) => {
            let epal = vanilla::end::EndBlockPalette::from_worldgen(pal);
            vanilla::end::VanillaEndGenerator::new(seed).generate_chunk(cx, cz, &epal)
        }
        (_, _, None) => ChunkColumn::flat(),
    }
}

/// Returns `(chunk_x, chunk_z)` coordinates within `radius` sorted closest-first.
#[must_use]
pub fn chunks_in_radius(center_x: i32, center_z: i32, radius: i32) -> Vec<(i32, i32)> {
    let r = radius.clamp(1, 32);
    let side = (r * 2 + 1) as usize;
    let mut coords = Vec::with_capacity(side * side);
    for dx in -r..=r {
        for dz in -r..=r {
            coords.push((center_x + dx, center_z + dz));
        }
    }
    coords.sort_by_key(|&(cx, cz)| {
        let dx = i64::from(cx - center_x);
        let dz = i64::from(cz - center_z);
        dx * dx + dz * dz
    });
    coords
}

/// Deterministic spawn search over chunk rings around the origin.
///
/// For `r = 0..=radius` (clamped to `1..=32`), visits the chunks on ring `r`
/// (`max(|dx|, |dz|) == r`) ordered by squared distance, then `z`, then `x`.
/// Inside each chunk, columns are visited in `(x, z)` order and each column is
/// scanned from the highest valid `y` down to `min_y`. A column is accepted
/// when `get_block(x, y, z) != 0` (ground; air is state `0`) and
/// `get_block(x, y + 1, z) == 0` and `get_block(x, y + 2, z) == 0`. The
/// returned `y` is the feet position, i.e. `y + 1`.
///
/// `get_block` is called only for coordinates inside `min_y..max_y`; the
/// function is pure with respect to its input closure, so equal closures see
/// equal call sequences and return equal results.
#[must_use]
pub fn find_spawn_point_in<F>(
    radius: i32,
    min_y: i32,
    max_y: i32,
    mut get_block: F,
) -> Option<(i32, i32, i32)>
where
    F: FnMut(i32, i32, i32) -> u16,
{
    let radius = radius.clamp(1, 32);
    // Highest y that still leaves two blocks above it inside the window.
    let top = max_y - 3;
    if top < min_y {
        return None;
    }
    for r in 0..=radius {
        let mut ring: Vec<(i32, i32)> = Vec::new();
        for dx in -r..=r {
            for dz in -r..=r {
                if dx.abs().max(dz.abs()) == r {
                    ring.push((dx, dz));
                }
            }
        }
        ring.sort_by_key(|&(dx, dz)| (dx * dx + dz * dz, dz, dx));
        for (cx, cz) in ring {
            for lx in 0..16 {
                for lz in 0..16 {
                    let x = cx * 16 + lx;
                    let z = cz * 16 + lz;
                    for y in (min_y..=top).rev() {
                        if get_block(x, y, z) != 0
                            && get_block(x, y + 1, z) == 0
                            && get_block(x, y + 2, z) == 0
                        {
                            return Some((x, y + 1, z));
                        }
                    }
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_chunk_and_radius_ordering_work() {
        let provider = crate::registries::synthetic_26_3_test_provider();
        let pkt = ChunkColumn::flat().to_packet_with(0, 0, &provider);
        assert_eq!(pkt.chunk_x, 0);
        assert_eq!(pkt.chunk_z, 0);
        assert!(!pkt.data.is_empty());
        let sky_mask = u32::from_le_bytes(pkt.sky_light_mask.clone().try_into().unwrap());
        let empty_sky_mask =
            u32::from_le_bytes(pkt.empty_sky_light_mask.clone().try_into().unwrap());
        assert_eq!(sky_mask.count_ones() as usize, pkt.sky_lights.len());
        assert_eq!(
            sky_mask.count_ones() + empty_sky_mask.count_ones(),
            (OVERWORLD_SECTIONS + 2) as u32
        );

        let ring = chunks_in_radius(0, 0, 2);
        assert_eq!(ring.len(), 25);
        assert_eq!(ring[0], (0, 0));
        assert_eq!(chunks_in_radius(0, 0, 20).len(), 41 * 41);
    }

    #[test]
    fn spawn_finder_is_deterministic_and_finds_flat_ground() {
        let mut world = WorldState::new_with_registries(None, test_registries());
        let first = world.find_spawn_point(DEFAULT_SPAWN_SEARCH_RADIUS);
        let second = world.find_spawn_point(DEFAULT_SPAWN_SEARCH_RADIUS);
        assert_eq!(first, second, "same world state must search identically");
        // Flat columns are solid through y = 63, so the feet position is 64.
        assert_eq!(first, Some((0, 64, 0)));

        // An explicit saved spawn is preserved (no search, no overwrite).
        let mut meta = LevelMetadata {
            spawn_x: 12,
            spawn_y: 70,
            spawn_z: -3,
            ..LevelMetadata::default()
        };
        assert!(!meta.spawn_is_unset());
        assert_eq!(world.resolve_spawn_point(&mut meta), (12, 70, -3));
        assert_eq!((meta.spawn_x, meta.spawn_y, meta.spawn_z), (12, 70, -3));

        // The zero/default placeholder is resolved and written back.
        let mut meta = LevelMetadata::default();
        assert!(meta.spawn_is_unset());
        assert_eq!(world.resolve_spawn_point(&mut meta), (0, 64, 0));
        assert_eq!((meta.spawn_x, meta.spawn_y, meta.spawn_z), (0, 64, 0));
    }

    #[test]
    fn spawn_finder_respects_radius_bound() {
        // Ground only in chunk (2, 0), one block thick at y = 4.
        let get_block = |x: i32, y: i32, z: i32| -> u16 {
            u16::from((32..48).contains(&x) && (0..16).contains(&z) && y == 4)
        };
        assert_eq!(
            find_spawn_point_in(1, -64, 320, get_block),
            None,
            "chunk (2, 0) is outside radius 1"
        );
        assert_eq!(
            find_spawn_point_in(2, -64, 320, get_block),
            Some((32, 5, 0)),
            "radius 2 reaches the only ground column"
        );
    }

    #[test]
    fn old_data_version_chunks_are_marked_for_blending() {
        let dir = unique_temp_dir("blending");
        write_test_chunk_with_data_version(&dir, 0, 0, Some(3465));
        write_test_chunk_with_data_version(&dir, 1, 0, Some(rad_version::WORLD_DATA_VERSION_26_3));
        write_test_chunk_with_data_version(&dir, 2, 0, None);

        let mut world = WorldState::new_with_registries(Some(dir.clone()), test_registries());
        let dim = worldgen::DimensionId::Overworld;
        let _ = world.get_block(0, 64, 0);
        let _ = world.get_block(17, 64, 0);
        let _ = world.get_block(33, 64, 0);

        assert!(
            world.needs_blending(dim, 0, 0),
            "explicitly old DataVersion must be marked"
        );
        assert!(
            !world.needs_blending(dim, 1, 0),
            "current DataVersion needs no blending"
        );
        assert!(
            world.needs_blending(dim, 2, 0),
            "legacy NBT without DataVersion is treated as pre-modern"
        );
        assert_eq!(
            world.needs_blending_coords(),
            vec![(dim, 0, 0), (dim, 2, 0)]
        );

        // Explicit clearing is the generator's post-blend hook.
        world.set_needs_blending(dim, 0, 0, false);
        assert!(!world.needs_blending(dim, 0, 0));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lru_eviction_flushes_dirty_chunks_and_bounds_cache() {
        let dir = std::env::temp_dir().join(format!(
            "rad_world_lru_test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let regs = Arc::new(
            Version26_3Registries::from_provider(
                Arc::new(crate::registries::synthetic_26_3_test_provider()),
                true,
            )
            .unwrap(),
        );
        let mut world = WorldState::new_with_registries(Some(dir.clone()), regs);
        world.set_max_cached_chunks(2);

        assert!(world.set_block(1, 64, 1, 7)); // chunk (0, 0)
        assert!(world.set_block(17, 64, 1, 8)); // chunk (1, 0)
        assert!(world.set_block(33, 64, 1, 9)); // chunk (2, 0) -> evicts (0, 0) to disk
        assert!(world.cached_chunk_count() <= 2);

        // Reload (0, 0) from disk and confirm dirty mutation was flushed on eviction
        assert_eq!(world.get_block(1, 64, 1), 7);
        assert!(world.cached_chunk_count() <= 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn packet_cache_no_stale_hit_after_edit_save_evict_reload() {
        // Plan item A2 bug 2 (integration half): a chunk encoded and
        // cached before an edit must not serve its pre-edit packet after
        // edit -> save -> evict -> reload. Reload resets `revision` to
        // the loaded value (0) and the saved column is clean with no
        // preserved light, so the reloaded column's packet-cache key
        // collides exactly with the pre-edit key; only the eviction /
        // fresh-insert invalidation (`remove_chunk`) prevents the stale
        // hit. Byte-equality with a fresh direct encode is the assert.
        fn direct_framed(
            col: &ChunkColumn,
            dim: worldgen::DimensionId,
            cx: i32,
            cz: i32,
            tables: &anvil::LightTables,
        ) -> bytes::Bytes {
            let pkt = col.to_packet_with_tables_and_neighbors_dim(
                cx,
                cz,
                tables,
                [None; 4],
                ChunkColumn::section_range_for(dim.min_y(), dim.height()),
            );
            let mut out = BytesMut::new();
            rad_core::codec::encode_packet(&pkt, &mut out).expect("packet encodes");
            out.freeze()
        }

        fn cached_framed(
            cache: &anvil::ChunkPacketCache,
            tables: &anvil::LightTables,
            tables_id: usize,
            col: &ChunkColumn,
            dim: worldgen::DimensionId,
            cx: i32,
            cz: i32,
        ) -> (bytes::Bytes, bool) {
            let key = col.packet_cache_key(
                dim,
                cx,
                cz,
                tables_id,
                [None; 4],
                &ChunkColumn::section_range_for(dim.min_y(), dim.height()),
            );
            if let Some(hit) = cache.get(&key) {
                return (hit, true);
            }
            let bytes = direct_framed(col, dim, cx, cz, tables);
            cache.insert(key, bytes.clone());
            (bytes, false)
        }

        let dir = std::env::temp_dir().join(format!(
            "rad_world_packet_cache_stale_test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let dim = worldgen::DimensionId::Overworld;
        let mut world = WorldState::new_with_registries(Some(dir.clone()), test_registries());
        world.set_max_cached_chunks(1);
        let cache = world.packet_cache_arc();
        let tables = world.light_tables_arc();
        let tables_id = Arc::as_ptr(&tables) as usize;

        // Encode chunk (0, 0) through the cache (streamer path shape):
        // first encode misses and inserts, the repeat hits.
        let original = world.get_or_load_arc(dim, 0, 0);
        assert_eq!(original.revision, 0);
        assert!(!original.dirty);
        let (before, hit) = cached_framed(&cache, &tables, tables_id, &original, dim, 0, 0);
        assert!(!hit);
        let (repeat, hit) = cached_framed(&cache, &tables, tables_id, &original, dim, 0, 0);
        assert!(hit, "repeat encode of the same column must hit");
        assert_eq!(repeat, before);
        assert_eq!(before, direct_framed(&original, dim, 0, 0, &tables));

        // Edit (revision bump), save (dirty cleared, revision kept), then
        // evict by loading chunk (1, 0) into the size-1 store.
        assert!(world.set_block(1, 64, 1, 7));
        assert_eq!(world.save_dirty_chunks().unwrap(), 1);
        let _ = world.get_block(17, 64, 1); // loads (1, 0), evicts (0, 0)
        assert!(
            !world.chunks.contains_key(&(dim, 0, 0)),
            "chunk (0, 0) must be evicted"
        );
        assert!(
            cache.is_empty(),
            "eviction must invalidate the evicted coordinate's cached packets"
        );

        // Reload from disk: content carries the edit, but revision resets
        // to 0 and the column is clean — its key matches the pre-edit
        // key, so this is exactly where a stale hit would replay `before`.
        let reloaded = world.get_or_load_arc(dim, 0, 0);
        assert_eq!(reloaded.get_block(1, 64, 1), 7, "edit persisted to disk");
        assert_eq!(
            reloaded.revision, 0,
            "reload resets revision (the collision this test guards)"
        );
        assert!(!reloaded.dirty);

        let (after, hit) = cached_framed(&cache, &tables, tables_id, &reloaded, dim, 0, 0);
        assert!(!hit, "reloaded column must not hit the pre-edit entry");
        assert_ne!(after, before, "post-reload packet must reflect the edit");
        assert_eq!(
            after,
            direct_framed(&reloaded, dim, 0, 0, &tables),
            "post-reload cached bytes must equal a fresh uncached encode"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn access_order_unchanged_on_repeated_reads_of_loaded_chunk() {
        // Plan 8.3: recency is stamped only on chunk insert, so repeated
        // reads of an already-loaded chunk must not advance the access
        // counter or touch either LRU structure.
        let regs = test_registries();
        let mut world = WorldState::new_with_registries(None, regs);
        let _ = world.get_block(1, 64, 1); // loads chunk (0, 0)
        let order_after_load: Vec<_> = world
            .access_order
            .iter()
            .map(|(c, a)| (*c, *a))
            .collect::<Vec<_>>();
        let index_after_load: Vec<_> = world
            .access_index
            .iter()
            .map(|(k, c)| (*k, *c))
            .collect::<Vec<_>>();
        let counter_after_load = world.access_counter;
        for _ in 0..8 {
            let _ = world.get_block(2, 64, 2);
            let _ = world.cached_block_in(worldgen::DimensionId::Overworld, 3, 64, 3);
        }
        let order_after_reads: Vec<_> = world
            .access_order
            .iter()
            .map(|(c, a)| (*c, *a))
            .collect::<Vec<_>>();
        let index_after_reads: Vec<_> = world
            .access_index
            .iter()
            .map(|(k, c)| (*k, *c))
            .collect::<Vec<_>>();
        assert_eq!(order_after_load, order_after_reads);
        assert_eq!(index_after_load, index_after_reads);
        assert_eq!(counter_after_load, world.access_counter);
    }

    #[test]
    fn snapshot_dirty_chunk_columns_matches_encoded_snapshot_and_is_isolated() {
        let dir = std::env::temp_dir().join(format!(
            "rad_world_snapshot_columns_test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let regs = test_registries();
        let mut world = WorldState::new_with_registries(Some(dir.clone()), Arc::clone(&regs));
        assert!(world.set_block(1, 64, 1, 7)); // chunk (0, 0), dirty

        let columns = world.snapshot_dirty_chunk_columns();
        assert_eq!(columns.len(), 1);
        let (dim, cx, cz, revision, col) = &columns[0];
        assert_eq!((*dim, *cx, *cz), (worldgen::DimensionId::Overworld, 0, 0));
        assert_eq!(
            *revision,
            world.chunks[&(*dim, *cx, *cz)].revision,
            "snapshot carries the column revision at clone time"
        );

        // Encoding the cloned column with the same dimension window and
        // stored light matches the encode-under-lock snapshot
        // byte-for-byte (the production path since Wave 13 threads both
        // through; the plain free function remains for async callers
        // whose snapshots carry column-preserved light instead).
        let light = world.stored_light(*dim, *cx, *cz).map(|s| s.to_vanilla());
        let encoded = col
            .export_to_vanilla_storage_bytes_for_dimension_with_light(
                None,
                *cx,
                *cz,
                regs.provider().as_ref(),
                *dim,
                light.as_ref(),
            )
            .unwrap();
        let legacy = world.snapshot_dirty_chunks().unwrap();
        assert_eq!(legacy.len(), 1);
        assert_eq!(legacy[0].3, *revision);
        assert_eq!(legacy[0].4, encoded);

        // Mutating after the snapshot must not leak into the cloned column,
        // and the stale revision must not clear the now-newer dirty flag.
        let encoded_plain =
            encode_chunk_column_for_storage(col, *cx, *cz, regs.provider().as_ref()).unwrap();
        assert!(world.set_block(2, 64, 2, 9));
        let new_revision = world.chunks[&(*dim, *cx, *cz)].revision;
        assert_ne!(new_revision, *revision);
        assert_eq!(
            encode_chunk_column_for_storage(col, *cx, *cz, regs.provider().as_ref()).unwrap(),
            encoded_plain,
            "snapshot column is isolated from later mutations"
        );
        world.mark_chunks_saved(&[(*dim, *cx, *cz, *revision)]);
        assert_eq!(world.snapshot_dirty_chunk_columns().len(), 1);
        world.mark_chunks_saved(&[(*dim, *cx, *cz, new_revision)]);
        assert!(world.snapshot_dirty_chunk_columns().is_empty());

        // Without a world dir nothing is ever snapshotted for saving.
        let mut unbacked = WorldState::new_with_registries(None, Arc::clone(&regs));
        assert!(unbacked.set_block(1, 64, 1, 7));
        assert!(unbacked.snapshot_dirty_chunk_columns().is_empty());
        assert!(unbacked.snapshot_dirty_chunks().unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn arc_snapshot_is_isolated_from_later_world_mutations() {
        // Plan 8.5 acceptance test: `insert_generated_chunks` hands the
        // streamer an `Arc` sharing the world's allocation (no deep
        // clone); later world mutations must detach via `Arc::make_mut`
        // and never be observable through the snapshot — including the
        // `dirty` clear in `mark_chunks_saved`.
        let dim = worldgen::DimensionId::Overworld;
        let key = (dim, 0, 0);
        let mut world = WorldState::new_with_registries(None, test_registries());

        let handles = world.prepare_generation(dim);
        let generated = handles.generate(vec![(0, 0)]);
        let inserted = world.insert_generated_chunks(dim, generated);
        assert_eq!(inserted.len(), 1);
        let snapshot = Arc::clone(&inserted[0].2);
        assert!(
            Arc::ptr_eq(&snapshot, &world.chunks[&key]),
            "insert shares one allocation with the world (no deep clone)"
        );
        let snapshot_revision = snapshot.revision;
        let pkt_before = world.chunk_packet_from_column(&snapshot, dim, 0, 0, &[None; 4]);
        let mut col_before = Vec::new();
        snapshot.encode_raw_checkpoint(&mut col_before);

        // Mutate the world column: `set_block` bumps revision on the
        // `make_mut` copy only.
        assert!(world.set_block_in(dim, 1, 64, 1, 7));
        assert!(
            !Arc::ptr_eq(&snapshot, &world.chunks[&key]),
            "world mutation detached its copy via make_mut"
        );
        assert_eq!(snapshot.get_block(1, 64, 1), 0, "snapshot block unchanged");
        assert_eq!(snapshot.revision, snapshot_revision);
        assert_eq!(world.get_block_in(dim, 1, 64, 1), 7);
        let mut col_after = Vec::new();
        snapshot.encode_raw_checkpoint(&mut col_after);
        assert_eq!(col_before, col_after, "snapshot column bytes unchanged");
        let pkt_after = world.chunk_packet_from_column(&snapshot, dim, 0, 0, &[None; 4]);
        assert_eq!(pkt_before.data, pkt_after.data);
        assert_eq!(pkt_before.sky_lights, pkt_after.sky_lights);
        assert_eq!(pkt_before.block_lights, pkt_after.block_lights);

        // Clearing `dirty` is a mutation too: it must not leak into a
        // snapshot taken before the save completed.
        let shared = world.get_or_load_arc(dim, 0, 0);
        let rev = shared.revision;
        assert!(shared.dirty);
        world.mark_chunks_saved(&[(dim, 0, 0, rev)]);
        assert!(!world.chunks[&key].dirty, "world copy is clean after save");
        assert!(
            shared.dirty,
            "dirty clear went through make_mut; snapshot still dirty"
        );
    }

    #[test]
    fn set_block_populates_stored_light_and_queues_update() {
        let dim = worldgen::DimensionId::Overworld;
        let mut world = WorldState::new_with_registries(None, test_registries());
        let _ = world.get_or_load_arc(dim, 0, 0);
        assert!(
            world.stored_light(dim, 0, 0).is_none(),
            "lazy: no storage yet"
        );

        // State 7 at y=70 (air above the flat surface): opacity/emission
        // class differs from air in the test registries if at all; force a
        // light-relevant edit via ensure + packet overlay instead below.
        assert!(world.set_block_in(dim, 1, 70, 1, 7));

        // Packet encode populates stored light and overlays its sections.
        let pkt = world.chunk_packet_in(dim, 0, 0);
        let storage = world
            .stored_light(dim, 0, 0)
            .expect("stored light populated by encode")
            .clone();
        let range = ChunkColumn::section_range_for(dim.min_y(), dim.height());
        let expected = storage.packet_sections(range.start, range.end);
        assert_eq!(pkt.sky_light_mask, expected.sky_light_mask);
        assert_eq!(pkt.block_light_mask, expected.block_light_mask);
        assert_eq!(pkt.sky_lights, expected.sky_lights);
        assert_eq!(pkt.block_lights, expected.block_lights);
    }

    #[test]
    fn corrupt_or_foreign_mca_chunk_is_protected_from_overwrite() {
        let dir = std::env::temp_dir().join(format!(
            "rad_world_foreign_mca_test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = std::fs::remove_dir_all(&dir);

        // Write foreign/corrupt zlib payload into chunk (0, 0)
        let foreign = b"foreign-anvil-nbt-payload";
        AnvilRegion::write_chunk_payload(&dir, 0, 0, foreign).unwrap();

        let regs = Arc::new(
            Version26_3Registries::from_provider(
                Arc::new(crate::registries::synthetic_26_3_test_provider()),
                true,
            )
            .unwrap(),
        );
        let mut world = WorldState::new_with_registries(Some(dir.clone()), regs);
        // Touching chunk (0, 0) marks it protected and refuses overwrite
        assert!(!world.set_block(2, 64, 2, 5));
        assert_eq!(world.save_dirty_chunks().unwrap(), 0);

        let preserved = AnvilRegion::read_chunk_payload_checked(&dir, 0, 0)
            .unwrap()
            .unwrap();
        assert_eq!(preserved.as_slice(), foreign);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn level_dat_gzip_nbt_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "rad_level_dat_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let meta = LevelMetadata {
            level_name: "survival_test".into(),
            random_seed: 424242,
            time: 1200,
            day_time: 6000,
            spawn_x: -10,
            spawn_y: 72,
            spawn_z: 35,
            game_type: 0,
            data_version: 5023,
        };
        meta.write_atomic(&dir).unwrap();
        let loaded = LevelMetadata::load_from_dir(&dir);
        assert_eq!(loaded, meta);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_level_dat_is_rejected_by_capped_read() {
        let dir = std::env::temp_dir().join(format!(
            "rad_level_dat_cap_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("level.dat");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(4 * 1024 * 1024 + 1).unwrap();
        drop(file);

        let err = LevelMetadata::try_load_from_dir(&dir).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("4 MiB"), "{err}");

        let _ = std::fs::remove_dir_all(&dir);
        // A missing level.dat still falls back to defaults.
        assert_eq!(
            LevelMetadata::try_load_from_dir(std::path::Path::new("missing-world-dir")).unwrap(),
            LevelMetadata::default()
        );
    }

    #[test]
    fn basic_lighting_updates_when_light_source_placed_and_removed() {
        let regs = Arc::new(
            crate::registries::Version26_3Registries::from_provider(
                Arc::new(crate::registries::synthetic_26_3_test_provider()),
                true,
            )
            .unwrap(),
        );
        let mut world = WorldState::new_with_registries(None, Arc::clone(&regs));
        let light_state = (1..=512u16)
            .find(|&s| world.light_tables.emission(s) > 0)
            .expect("synthetic provider should have at least one light-emitting block");

        let pkt_before = world.chunk_packet(0, 0);
        assert!(
            pkt_before.block_lights.is_empty(),
            "flat unlit chunk should have no non-zero block light arrays"
        );

        assert!(world.set_block(4, 65, 4, light_state));
        let pkt_lit = world.chunk_packet(0, 0);
        assert!(
            !pkt_lit.block_lights.is_empty(),
            "placing glowstone should populate non-zero block_lights in chunk packet"
        );

        assert!(world.set_block(4, 65, 4, 0));
        let pkt_after = world.chunk_packet(0, 0);
        assert!(
            pkt_after.block_lights.is_empty(),
            "removing glowstone should clear emitted block light"
        );
    }

    fn test_registries() -> Arc<Version26_3Registries> {
        Arc::new(
            Version26_3Registries::from_provider(
                Arc::new(crate::registries::synthetic_26_3_test_provider()),
                true,
            )
            .unwrap(),
        )
    }

    /// Minimal complete worldgen palette: the synthetic provider only knows a
    /// handful of blocks, so tests that need the vanilla generator install this.
    fn test_worldgen_palette() -> worldgen::WorldgenPalette {
        let mut palette = worldgen::WorldgenPalette {
            air: 0,
            bedrock: 1,
            stone: 2,
            deepslate: 2,
            dirt: 3,
            grass_block: 4,
            sand: 5,
            sandstone: 5,
            chiseled_sandstone: 5,
            gravel: 5,
            packed_ice: 5,
            dark_oak_planks: 5,
            snow_block: 5,
            terracotta: 5,
            emerald_ore: 9,
            end_portal_frame: 2,
            water: 6,
            lava: 0,
            coal_ore: 7,
            iron_ore: 8,
            copper_ore: 8,
            gold_ore: 8,
            redstone_ore: 7,
            lapis_ore: 7,
            diamond_ore: 9,
            deepslate_diamond_ore: 9,
            deepslate_coal_ore: 7,
            deepslate_iron_ore: 8,
            deepslate_copper_ore: 8,
            deepslate_gold_ore: 8,
            deepslate_redstone_ore: 7,
            deepslate_emerald_ore: 9,
            deepslate_lapis_ore: 7,
            oak_log: 10,
            oak_leaves: 11,
            birch_log: 10,
            birch_leaves: 11,
            spruce_log: 10,
            spruce_leaves: 11,
            jungle_log: 10,
            jungle_leaves: 11,
            acacia_log: 10,
            acacia_leaves: 11,
            dark_oak_log: 10,
            dark_oak_leaves: 11,
            cherry_log: 10,
            cherry_leaves: 11,
            mangrove_log: 10,
            mangrove_leaves: 11,
            pale_oak_log: 10,
            pale_oak_leaves: 11,
            oak_planks: 10,
            cobblestone: 2,
            mossy_cobblestone: 2,
            obsidian: 2,
            crying_obsidian: 2,
            gold_block: 2,
            chest: 10,
            spawner: 2,
            short_grass: 0,
            dandelion: 0,
            poppy: 0,
            cactus: 0,
            tnt: 2,
            orange_terracotta: 2,
            blue_terracotta: 2,
            crafting_table: 10,
            furnace: 2,
            glass: 0,
            nether_bricks: 12,
            stone_bricks: 2,
            purpur_block: 13,
            chorus_plant: 13,
            nether_quartz_ore: 12,
            nether_gold_ore: 12,
            ancient_debris: 12,
            soul_sand: 12,
            basalt: 12,
            blackstone: 12,
            crimson_nylium: 12,
            warped_nylium: 12,
            glowstone: 12,
            prismarine: 12,
            prismarine_bricks: 12,
            dark_prismarine: 12,
            sea_lantern: 12,
            netherrack: 12,
            end_stone: 13,
            sugar_cane: 12,
            kelp: 12,
            moss_block: 12,
            pointed_dripstone: 12,
            sculk: 12,
            ground_cover: worldgen::GroundCoverPalette::default(),
            biomes: crate::world::vanilla::biome_ids::BiomeIds::default(),
        };
        palette.ground_cover = worldgen::GroundCoverPalette::fallback(&palette);
        palette
    }

    fn seeded_world(seed: i64) -> WorldState {
        let mut world = WorldState::new_with_registries(None, test_registries());
        world.worldgen_palette = Some(test_worldgen_palette());
        world.with_generator(worldgen::WorldGenerator::Seeded(seed))
    }

    fn cached_generator(handles: &GenerationHandles) -> &CachedVanillaGenerator {
        handles
            .vanilla
            .as_ref()
            .expect("seeded world with a palette must cache a generator")
    }

    #[test]
    fn vanilla_generator_is_reused_across_chunk_batches() {
        let world = seeded_world(0x5EED);
        assert!(
            world.worldgen_palette.is_some(),
            "synthetic provider must resolve the worldgen palette"
        );

        let first = world.prepare_generation(worldgen::DimensionId::Overworld);
        let second = world.prepare_generation(worldgen::DimensionId::Overworld);
        match (cached_generator(&first), cached_generator(&second)) {
            (CachedVanillaGenerator::Overworld(a), CachedVanillaGenerator::Overworld(b)) => {
                assert!(
                    Arc::ptr_eq(&a.generator, &b.generator),
                    "same seed and dimension must share one generator Arc"
                )
            }
            _ => panic!("expected two Overworld generators"),
        }

        // Each dimension gets its own cached generator.
        let nether = world.prepare_generation(worldgen::DimensionId::Nether);
        assert!(matches!(
            cached_generator(&nether),
            CachedVanillaGenerator::Nether(..)
        ));
        let end = world.prepare_generation(worldgen::DimensionId::End);
        assert!(matches!(
            cached_generator(&end),
            CachedVanillaGenerator::End(..)
        ));
    }

    #[test]
    fn generator_cache_is_invalidated_when_seed_changes() {
        let world = seeded_world(1);
        let first = world.prepare_generation(worldgen::DimensionId::Overworld);
        let world = world.with_generator(worldgen::WorldGenerator::Seeded(2));
        let second = world.prepare_generation(worldgen::DimensionId::Overworld);
        match (cached_generator(&first), cached_generator(&second)) {
            (CachedVanillaGenerator::Overworld(a), CachedVanillaGenerator::Overworld(b)) => {
                assert!(
                    !Arc::ptr_eq(&a.generator, &b.generator),
                    "changing the seed must not reuse the old generator"
                )
            }
            _ => panic!("expected two Overworld generators"),
        }
    }

    fn unique_temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rad_datapack_{name}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// Exports a flat column as vanilla NBT, rewrites its `DataVersion`
    /// (`None` removes the tag), and writes it as a zlib `.mca` payload.
    fn write_test_chunk_with_data_version(dir: &Path, cx: i32, cz: i32, data_version: Option<i32>) {
        let provider = crate::registries::synthetic_26_3_test_provider();
        let raw = ChunkColumn::flat()
            .export_to_vanilla_nbt_with(None, cx, cz, &provider)
            .unwrap();
        let mut cursor = raw.as_slice();
        let (name, tag) = decode_named_nbt(&mut cursor).unwrap();
        let NbtTag::Compound(mut root) = tag else {
            panic!("exported chunk root must be a compound");
        };
        match data_version {
            Some(version) => {
                root.insert("DataVersion".to_owned(), NbtTag::Int(version));
            }
            None => {
                root.remove("DataVersion");
            }
        }
        let mut nbt = BytesMut::new();
        encode_named_nbt(&name, &NbtTag::Compound(root), &mut nbt).unwrap();
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(&nbt).unwrap();
        let payload = encoder.finish().unwrap();
        AnvilRegion::write_chunk_payload(dir, cx, cz, &payload).unwrap();
    }

    /// Writes a minimal extracted datapack that `from_datapack_checked` can
    /// resolve: an overworld noise setting with a final-density router, the
    /// five required climate noises, and one constant density function.
    fn write_synthetic_datapack(root: &Path) {
        let worldgen = root.join("data").join("minecraft").join("worldgen");
        let write = |relative: &str, contents: &str| {
            let path = worldgen.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        };
        write(
            "noise_settings/overworld.json",
            r#"{
                "sea_level": 63,
                "noise": {"min_y": -64, "height": 384},
                "default_block": "minecraft:stone",
                "default_fluid": "minecraft:water",
                "noise_router": {"final_density": "minecraft:test_density"}
            }"#,
        );
        for noise in [
            "temperature",
            "vegetation",
            "continentalness",
            "erosion",
            "ridge",
        ] {
            write(&format!("noise/{noise}.json"), "{}");
        }
        write(
            "density_function/test_density.json",
            r#"{"type": "minecraft:constant", "argument": 1.0}"#,
        );
    }

    #[test]
    fn datapack_path_resolves_a_cached_datapack_backed_generator() {
        let dir = unique_temp_dir("backed");
        write_synthetic_datapack(&dir);
        let world = seeded_world(0xDA7A).with_datapack_path(Some(dir.clone()));

        let first = world.prepare_generation(worldgen::DimensionId::Overworld);
        match cached_generator(&first) {
            CachedVanillaGenerator::Overworld(cached) => {
                assert_eq!(cached.source, GeneratorSource::Datapack);
            }
            _ => panic!("expected an Overworld generator"),
        }

        // The datapack-backed generator is cached, never rebuilt per batch.
        let second = world.prepare_generation(worldgen::DimensionId::Overworld);
        match (cached_generator(&first), cached_generator(&second)) {
            (CachedVanillaGenerator::Overworld(a), CachedVanillaGenerator::Overworld(b)) => {
                assert!(
                    Arc::ptr_eq(&a.generator, &b.generator),
                    "datapack-backed generator must be reused from the cache"
                );
            }
            _ => panic!("expected two Overworld generators"),
        }

        // A path pointing straight at `data/minecraft/worldgen` is accepted too.
        let worldgen_dir = dir.join("data").join("minecraft").join("worldgen");
        let direct = seeded_world(0xDA7A).with_datapack_path(Some(worldgen_dir));
        let handles = direct.prepare_generation(worldgen::DimensionId::Overworld);
        match cached_generator(&handles) {
            CachedVanillaGenerator::Overworld(cached) => {
                assert_eq!(cached.source, GeneratorSource::Datapack);
            }
            _ => panic!("expected an Overworld generator"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_datapack_path_falls_back_to_the_approximation() {
        let dir = unique_temp_dir("missing");
        let world = seeded_world(0xDA7A).with_datapack_path(Some(dir.join("server-26.3.jar")));
        let handles = world.prepare_generation(worldgen::DimensionId::Overworld);
        match cached_generator(&handles) {
            CachedVanillaGenerator::Overworld(cached) => {
                assert_eq!(cached.source, GeneratorSource::Approximation);
            }
            _ => panic!("expected an Overworld generator"),
        }
    }

    #[test]
    fn unresolved_datapack_contents_fall_back_to_the_approximation() {
        // A datapack root that exists but lacks the noise router the
        // datapack-backed generator needs must not break generation.
        let dir = unique_temp_dir("empty");
        std::fs::create_dir_all(dir.join("data").join("minecraft").join("worldgen")).unwrap();
        let world = seeded_world(0xDA7A).with_datapack_path(Some(dir.clone()));
        let handles = world.prepare_generation(worldgen::DimensionId::Overworld);
        match cached_generator(&handles) {
            CachedVanillaGenerator::Overworld(cached) => {
                assert_eq!(cached.source, GeneratorSource::Approximation);
            }
            _ => panic!("expected an Overworld generator"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn split_generation_preserves_chunk_bookkeeping() {
        let mut wrapper_world = WorldState::new_with_registries(None, test_registries());
        wrapper_world.set_max_cached_chunks(3);
        let mut split_world = WorldState::new_with_registries(None, test_registries());
        split_world.set_max_cached_chunks(3);

        // Includes a duplicate to exercise re-insertion without eviction.
        let coords = vec![(0, 0), (1, 0), (2, 0), (3, 0), (4, 0), (2, 0)];
        let wrapper_out = wrapper_world
            .generate_chunks_parallel(worldgen::DimensionId::Overworld, coords.clone());

        let handles = split_world.prepare_generation(worldgen::DimensionId::Overworld);
        let generated = handles.generate(coords);
        let split_out =
            split_world.insert_generated_chunks(worldgen::DimensionId::Overworld, generated);

        assert_eq!(wrapper_out.len(), split_out.len());
        for ((ax, az, acol), (bx, bz, bcol)) in wrapper_out.iter().zip(&split_out) {
            assert_eq!((ax, az), (bx, bz));
            let mut encoded_a = Vec::new();
            acol.encode_raw_checkpoint(&mut encoded_a);
            let mut encoded_b = Vec::new();
            bcol.encode_raw_checkpoint(&mut encoded_b);
            assert_eq!(encoded_a, encoded_b);
        }
        assert_eq!(wrapper_world.access_counter, split_world.access_counter);
        assert_eq!(wrapper_world.access_order, split_world.access_order);
        assert_eq!(wrapper_world.protected_chunks, split_world.protected_chunks);
        assert_eq!(wrapper_world.chunks.len(), split_world.chunks.len());
        assert!(split_world.cached_chunk_count() <= 3);
    }

    #[test]
    fn generation_handles_are_independent_of_the_world_lock() {
        let world = Arc::new(std::sync::RwLock::new(WorldState::new_with_registries(
            None,
            test_registries(),
        )));
        // The read guard is dropped at the end of this statement: handles own
        // everything they need and borrow nothing from the world.
        let handles = world
            .read()
            .unwrap()
            .prepare_generation(worldgen::DimensionId::Overworld);

        // Another thread can take the write lock while `handles` are alive.
        let wrote = std::thread::scope(|scope| {
            let world = Arc::clone(&world);
            scope
                .spawn(move || world.write().unwrap().set_block(0, 64, 0, 1))
                .join()
                .unwrap()
        });
        assert!(wrote);

        // Generation runs outside every lock, then the batch is inserted
        // under one short write lock.
        let generated = handles.generate(vec![(0, 0)]);
        let inserted = world
            .write()
            .unwrap()
            .insert_generated_chunks(worldgen::DimensionId::Overworld, generated);
        assert_eq!(inserted.len(), 1);
    }

    #[test]
    #[ignore = "performance benchmark: vanilla generator cache"]
    fn benchmark_generator_cache_25_chunks() {
        let world = seeded_world(42);
        let palette = world
            .worldgen_palette
            .expect("synthetic provider must resolve the worldgen palette");
        let coords = chunks_in_radius(0, 0, 2);
        assert_eq!(coords.len(), 25);

        // Construction cost alone; `black_box` keeps the drop-only instances
        // from being optimized away.
        let construct_start = std::time::Instant::now();
        for _ in 0..coords.len() {
            std::hint::black_box(vanilla::VanillaOverworldGenerator::new(42));
        }
        let construct_elapsed = construct_start.elapsed();

        let palette_start = std::time::Instant::now();
        for _ in 0..coords.len() {
            std::hint::black_box(vanilla::VanillaBlockPalette::from_worldgen(&palette));
        }
        let palette_elapsed = palette_start.elapsed();

        let run_cached = || {
            let start = std::time::Instant::now();
            let handles = world.prepare_generation(worldgen::DimensionId::Overworld);
            for &(cx, cz) in &coords {
                let _ = handles.load_or_generate(cx, cz);
            }
            start.elapsed()
        };
        let run_uncached = || {
            let start = std::time::Instant::now();
            for &(cx, cz) in &coords {
                let _ = default_chunk_uncached(
                    worldgen::WorldGenerator::Seeded(42),
                    Some(palette),
                    worldgen::DimensionId::Overworld,
                    cx,
                    cz,
                );
            }
            start.elapsed()
        };

        // Alternate the order between rounds so frequency drift cannot
        // systematically favour one side.
        let mut cached_total = std::time::Duration::ZERO;
        let mut uncached_total = std::time::Duration::ZERO;
        for round in 0..2 {
            if round % 2 == 0 {
                cached_total += run_cached();
                uncached_total += run_uncached();
            } else {
                uncached_total += run_uncached();
                cached_total += run_cached();
            }
        }

        println!(
            "GENERATOR_CACHE_BENCH: construct_25x={construct_elapsed:?} palette_25x={palette_elapsed:?} cached_2x25_chunks={cached_total:?} uncached_2x25_chunks={uncached_total:?} speedup={:.2}x",
            uncached_total.as_secs_f64() / cached_total.as_secs_f64()
        );
    }

    /// World (flat generator, synthetic registries) with one hand-built
    /// WASM worldgen guest registered.
    fn world_with_worldgen_guest(
        kind: crate::radon::WorldgenTestGuest,
        limits: rad_core::wasm_host::WasmLimits,
    ) -> (WorldState, Arc<Version26_3Registries>) {
        let regs = test_registries();
        let registry = crate::radon::WorldgenGuestRegistry::from_wasm_bytes_with_limits(
            "wg-test",
            &crate::radon::worldgen_test_guest_wasm(kind),
            limits,
        )
        .expect("hand-built worldgen guest must register");
        let world =
            WorldState::new_with_registries(None, Arc::clone(&regs)).with_worldgen_guests(registry);
        (world, regs)
    }

    fn vanilla_checkpoint(dim: worldgen::DimensionId, cx: i32, cz: i32) -> Vec<u8> {
        let world = WorldState::new_with_registries(None, test_registries());
        let (col, _) = world.prepare_generation(dim).load_or_generate(cx, cz);
        let mut bytes = Vec::new();
        col.encode_raw_checkpoint(&mut bytes);
        bytes
    }

    #[test]
    fn empty_worldgen_registry_keeps_generation_handles_guest_free() {
        let world = WorldState::new_with_registries(None, test_registries())
            .with_worldgen_guests(Arc::new(crate::radon::WorldgenGuestRegistry::new()));
        let handles = world.prepare_generation(worldgen::DimensionId::Overworld);
        assert!(
            handles.worldgen.is_none(),
            "an empty registry must not engage the guest path at all"
        );
    }

    #[test]
    fn worldgen_guest_overwrites_fresh_chunk_blocks() {
        let (world, regs) = world_with_worldgen_guest(
            crate::radon::WorldgenTestGuest::FillFloor,
            rad_core::wasm_host::WasmLimits::worldgen(),
        );
        let bedrock = regs.blocks.bedrock.default_state;
        let handles = world.prepare_generation(worldgen::DimensionId::Overworld);
        assert!(handles.worldgen.is_some());

        // Single-chunk path (load_or_generate).
        let (col, protected) = handles.load_or_generate(0, 0);
        assert!(!protected);
        assert_eq!(col.get_block(0, -64, 0), bedrock, "guest floor at min_y");
        assert_eq!(col.get_block(15, -64, 15), bedrock);
        // Vanilla flat terrain has solid state 1 in section 1 (y=-48);
        // the guest buffer overwrites it with air.
        assert_eq!(col.get_block(0, -48, 0), 0, "guest air above the floor");
        assert!(col.dirty, "bulk overwrite marks the column dirty once");
        assert_eq!(
            col.revision, 1,
            "bulk overwrite bumps revision exactly once"
        );
        assert!(col.vanilla_light.is_none());

        // Rayon batch path goes through the same hook.
        let generated = handles.generate(vec![(1, 0)]);
        assert_eq!(generated.len(), 1);
        let (cx, cz, batch_col, protected) = &generated[0];
        assert_eq!((*cx, *cz), (1, 0));
        assert!(!*protected);
        assert_eq!(batch_col.get_block(0, -64, 0), bedrock);
        assert_eq!(batch_col.get_block(0, -48, 0), 0);
    }

    #[test]
    fn worldgen_guest_decline_keeps_vanilla_chunk() {
        let (world, _) = world_with_worldgen_guest(
            crate::radon::WorldgenTestGuest::FillFloor,
            rad_core::wasm_host::WasmLimits::worldgen(),
        );
        // The guest declines every dimension except the Overworld.
        let handles = world.prepare_generation(worldgen::DimensionId::Nether);
        let (col, protected) = handles.load_or_generate(0, 0);
        assert!(!protected);
        assert_eq!(col.revision, 0, "decline must not touch the column");
        assert!(!col.dirty);
        let mut bytes = Vec::new();
        col.encode_raw_checkpoint(&mut bytes);
        assert_eq!(
            bytes,
            vanilla_checkpoint(worldgen::DimensionId::Nether, 0, 0),
            "declined chunk must be byte-identical to vanilla"
        );
    }

    #[test]
    fn worldgen_guest_invalid_state_declines_whole_chunk() {
        let (world, _) = world_with_worldgen_guest(
            crate::radon::WorldgenTestGuest::FillInvalid,
            rad_core::wasm_host::WasmLimits::worldgen(),
        );
        let handles = world.prepare_generation(worldgen::DimensionId::Overworld);
        let (col, _) = handles.load_or_generate(0, 0);
        assert_eq!(col.revision, 0);
        let mut bytes = Vec::new();
        col.encode_raw_checkpoint(&mut bytes);
        assert_eq!(
            bytes,
            vanilla_checkpoint(worldgen::DimensionId::Overworld, 0, 0),
            "a buffer with an invalid state must keep the vanilla chunk"
        );
    }

    #[test]
    fn trapping_worldgen_guest_falls_back_and_next_chunk_still_generates() {
        // Short per-chunk budget so the infinite-loop guest traps fast.
        let limits = rad_core::wasm_host::WasmLimits::new(
            rad_core::wasm_host::WORLDGEN_FUEL_PER_CHUNK,
            rad_core::wasm_host::WasmLimits::DEFAULT_MAX_MEMORY_BYTES,
            std::time::Duration::from_millis(150),
        );
        let (world, _) = world_with_worldgen_guest(crate::radon::WorldgenTestGuest::Trap, limits);
        let handles = world.prepare_generation(worldgen::DimensionId::Overworld);

        let started = std::time::Instant::now();
        let (col, _) = handles.load_or_generate(0, 0);
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "trapping guest must be cut off promptly, took {elapsed:?}"
        );
        assert_eq!(col.revision, 0, "trapped chunk keeps vanilla untouched");
        let mut bytes = Vec::new();
        col.encode_raw_checkpoint(&mut bytes);
        assert_eq!(
            bytes,
            vanilla_checkpoint(worldgen::DimensionId::Overworld, 0, 0)
        );

        // The trapped instance was discarded from the pool; the next
        // chunk rebuilds (and traps again, promptly) instead of
        // serving a poisoned instance.
        let started = std::time::Instant::now();
        let (next, _) = handles.load_or_generate(1, 0);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        let mut bytes = Vec::new();
        next.encode_raw_checkpoint(&mut bytes);
        assert_eq!(
            bytes,
            vanilla_checkpoint(worldgen::DimensionId::Overworld, 1, 0)
        );
    }
}
