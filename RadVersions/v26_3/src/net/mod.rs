//! Multiplayer game loop, 20 TPS ticker, and connection handler for `RadServer`.

mod access;
mod commands;
mod fallback_tags;
mod login;
mod outbound;
mod persistence;
mod play;
mod play_helpers;
#[cfg(test)]
mod tests;
pub(crate) mod tick;
#[allow(missing_docs, dead_code)]
pub mod vanilla_text;

pub use access::AccessControl;
pub(crate) use commands::handle_console_command;
use commands::*;
use login::*;
pub use outbound::{
    DEFAULT_GLOBAL_OUTBOUND_BYTES, GlobalOutboundBudget, GlobalOutboundPermit,
    MAX_PLAYER_OUTBOUND_BYTES, OutboundReceiver, OutboundSender,
    configure_default_global_outbound_budget, default_global_outbound_budget, outbound_channel,
    outbound_channel_with_global, set_default_global_outbound_budget,
};
pub(crate) use persistence::unique_tmp_suffix;
pub use persistence::{BedSpawn, PlayerStats, SavedPlayerData, SavedSlot};
use persistence::{
    decode_client_view_distance, format_vanilla_player_stats, parse_vanilla_player_stats,
};
use play::*;
use play_helpers::handle_player_move;
use tick::apply_player_damage;
pub use tick::{
    handle_boss_death, spawn_and_broadcast_dropped_item, spawn_mob_death_loot, spawn_tick_loop,
    spawn_tick_loop_with_shutdown, step_boss_and_sleep_tick, step_boss_tick,
    step_player_survival_tick, step_sleep_tick, step_world_tick, step_world_tick_in_area,
};

use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::radon::{ServerCommandAction, ServerEventResult, ServerPlayerContext};
use bytes::{BufMut, Bytes, BytesMut};
use rad_core::MINECRAFT_VERSION;
use rad_core::codec::{
    CompressionConfig, decode_frame_with_compression, encode_frame_with_compression, encode_packet,
    encode_packet_with_compression,
};
use rad_core::forwarding::{VELOCITY_FORWARDING_CHANNEL, decode_velocity_forwarding};
use rad_core::nbt::NbtTag;
use rad_core::packet::Packet;
use rad_core::packet::configuration::{
    AcknowledgeFinishConfiguration, ClientboundKnownPacks, ConfigClientboundPluginMessage,
    FinishConfiguration, KnownPack, RegistryData,
};
use rad_core::packet::handshake::{Handshake, HandshakeIntent};
use rad_core::packet::limits::FrameLimits;
use rad_core::packet::login::{
    GameProfileProperty, LoginDisconnect, LoginPluginRequest, LoginPluginResponse, LoginStart,
    LoginSuccess, SetCompression,
};
use rad_core::packet::play::{
    AcknowledgeBlockChange, Attack, BlockUpdate, ChatCommand, ClientCommand, CommandNode,
    CommandSuggestionMatch, CommandSuggestions, CommandSuggestionsRequest, ConfirmTeleportation,
    ContainerClick, ContainerClose, DeclareCommands, GameEvent, HurtAnimation,
    KeepAliveClientbound, KeepAliveServerbound, MoveEntityPosRot, MovePlayerPos, MovePlayerPosRot,
    MovePlayerRot, MovePlayerStatusOnly, OpenScreen, PlayClientboundPluginMessage, PlayDisconnect,
    PlayLogin, PlayerAction, PlayerInfoAddEntry, PlayerInfoRemove, PlayerInfoUpdate,
    RemoveEntities, Respawn, RotateHead, ServerboundChat, SetCarriedItem, SetChunkCacheCenter,
    SetChunkCacheRadius, SetCreativeModeSlot, SetDefaultSpawnPosition, SetEntityMotion, SetHealth,
    SetHeldSlot, SpawnEntity, SynchronizePlayerPosition, SystemChatMessage, UnloadChunk, UseItem,
    UseItemOn,
};
use rad_core::packet::status::{PingRequest, PongResponse, StatusRequest, StatusResponse};
use rad_core::state::ConnectionState;
use rad_core::text::TextComponent;
use rad_core::types::{BlockPos, Decode, LpVec3, VarInt, write_string};
use rustc_hash::FxHashMap;
use rustc_hash::FxHashSet;
use serde_json::json;

/// Entity event 24..28 updates the local client's operator permission level.
struct PermissionEvent {
    entity_id: i32,
    level: u8,
}

impl Packet for PermissionEvent {
    const ID: i32 = 0x22;
    const STATE: ConnectionState = ConnectionState::Play;
    const DIRECTION: rad_core::packet::PacketDirection =
        rad_core::packet::PacketDirection::Clientbound;
    fn decode_body(buf: &mut impl bytes::Buf) -> rad_core::error::Result<Self> {
        use rad_core::types::Decode;
        let entity_id = i32::decode(buf)?;
        let event = u8::decode(buf)?;
        if !(24..=28).contains(&event) {
            return Err(rad_core::error::Error::InvalidPacket(
                "invalid permission event".into(),
            ));
        }
        Ok(Self {
            entity_id,
            level: event - 24,
        })
    }
    fn encode_body(&self, buf: &mut impl bytes::BufMut) -> rad_core::error::Result<()> {
        use rad_core::types::Encode;
        self.entity_id.encode(buf)?;
        (24 + self.level.min(4)).encode(buf)
    }
}

struct ChangeGameMode(VarInt);
impl Packet for ChangeGameMode {
    const ID: i32 = 0x05;
    const STATE: ConnectionState = ConnectionState::Play;
    const DIRECTION: rad_core::packet::PacketDirection =
        rad_core::packet::PacketDirection::Serverbound;
    fn decode_body(buf: &mut impl bytes::Buf) -> rad_core::error::Result<Self> {
        use rad_core::types::Decode;
        Ok(Self(VarInt::decode(buf)?))
    }
    fn encode_body(&self, buf: &mut impl bytes::BufMut) -> rad_core::error::Result<()> {
        use rad_core::types::Encode;
        self.0.encode(buf)
    }
}
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::{MissedTickBehavior, interval, timeout};
use tracing::{debug, info, warn};
use uuid::Uuid;

use parking_lot::RwLock;

/// Current wall-clock time in whole seconds since the Unix epoch.
///
/// Used for [`PlayerSession::last_activity`] (plan 8.4): storing an
/// `AtomicU64` epoch-seconds stamp lets the play loop refresh activity
/// with a relaxed atomic store instead of taking the `players` write
/// lock on every packet. One-second resolution is ample for the
/// minute-scale idle timeouts that consume it.
pub(crate) fn epoch_secs_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Locks `mutex`, recovering the inner value if a previous holder panicked
/// while holding it (plan 5.5) instead of propagating the poison as a
/// panic on every subsequent lock. The recovery is logged loudly because
/// the guarded value may be mid-update.
pub(crate) fn lock_or_recover<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            warn!("mutex poisoned by a panicked holder; recovering guarded value");
            poisoned.into_inner()
        }
    }
}

/// Maximum on-disk size accepted for a single playerdata file (plan 5.2):
/// the gzipped `.dat`, the legacy JSON fallback, and the stats JSON are all
/// bounded by this cap, checked against file metadata before any bytes are
/// read and again via a `take(cap + 1)` reader so a file growing between
/// the two checks cannot slip past. Legitimate files are orders of
/// magnitude smaller (player NBT is capped at 4 MiB decompressed below).
const MAX_PLAYERDATA_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Reads `path` only when its on-disk size is at most `max_bytes`.
///
/// Returns `None` for missing/unreadable files and for oversized files
/// (callers treat both as "no usable data", matching the previous
/// `fs::read`/`read_to_string` failure handling).
fn read_capped_file(path: &std::path::Path, max_bytes: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    if let Ok(metadata) = std::fs::metadata(path)
        && metadata.len() > max_bytes
    {
        warn!(
            path = %path.display(),
            len = metadata.len(),
            cap = max_bytes,
            "skipping oversized playerdata file"
        );
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > max_bytes {
        warn!(
            path = %path.display(),
            cap = max_bytes,
            "skipping oversized playerdata file"
        );
        return None;
    }
    Some(buf)
}

/// [`read_capped_file`] decoded as UTF-8 (legacy/stats JSON loads).
fn read_capped_string(path: &std::path::Path, max_bytes: u64) -> Option<String> {
    String::from_utf8(read_capped_file(path, max_bytes)?).ok()
}

use crate::config::{ServerConfig, ServerForwardingMode};
use crate::gameplay::entity::{EntityManager, MobKind, MobTickEvent};
use crate::gameplay::inventory::PlayerInventory;
use crate::radon::ServerRadonManager;
use crate::registries::{ArcPackageRegistryProvider, Version26_3Registries};
use crate::world::physics::{Aabb, MoveValidation};
use crate::world::{WorldState, chunks_in_radius};

/// Connected player session tracked by [`ServerState`].
pub struct PlayerSession {
    /// Server-assigned entity ID.
    pub entity_id: i32,
    /// Player UUID.
    pub uuid: Uuid,
    /// Player username.
    pub username: String,
    /// Profile properties (e.g. skin textures from forwarding).
    pub properties: Vec<GameProfileProperty>,
    /// Current X coordinate.
    pub x: f64,
    /// Current Y coordinate.
    pub y: f64,
    /// Current Z coordinate.
    pub z: f64,
    /// Current yaw in degrees.
    pub yaw: f32,
    /// Current pitch in degrees.
    pub pitch: f32,
    /// Current health (`0.0..=20.0`).
    pub hp: f32,
    /// Food level (`0..=20`).
    pub food: i32,
    /// Food saturation (`0.0..=5.0`).
    pub saturation: f32,
    /// Player experience level, progress, and total points.
    pub xp: crate::gameplay::xp::PlayerXpState,
    /// Whether the player is currently on ground.
    pub on_ground: bool,
    /// Highest Y reached during the current airborne fall.
    pub fall_start_y: Option<f64>,
    /// Whether the player is waiting for respawn.
    pub dead: bool,
    /// Active game mode (`0` = survival, `1` = creative, etc.).
    pub game_mode: u8,
    /// Active dimension for this player session.
    pub dimension: crate::world::worldgen::DimensionId,
    /// Snapshot of inventory slots for live `save_all`.
    pub inventory: Vec<SavedSlot>,
    /// Selected hotbar index (`0..=8`).
    pub selected_hotbar: u8,
    /// Open chest container position (if any) for multi-viewer sync.
    pub open_chest: Option<(crate::world::worldgen::DimensionId, i32, i32, i32)>,
    /// Channel to request a per-viewer chest resync using that viewer's own `state_id` and inventory.
    pub chest_sync_tx:
        Option<mpsc::UnboundedSender<(crate::world::worldgen::DimensionId, i32, i32, i32)>>,
    /// Pending server-initiated teleport awaiting `ConfirmTeleportation`.
    pub pending_teleport_id: Option<i32>,
    /// Last keep-alive ID awaiting acknowledgement and when it was sent.
    pub pending_keep_alive: Option<(i64, Instant)>,
    /// Epoch seconds of the last non-keep-alive player activity (for
    /// `player-idle-timeout`, plan 8.4). Atomic so activity refreshes do
    /// not need the `players` write lock.
    pub last_activity: AtomicU64,
    /// Byte-budgeted outbound queue + unified session cancellation handle.
    pub tx: OutboundSender,
    /// ChunkBatch per-player flow-control state.
    pub chunk_batch_state: ChunkBatchState,
    /// Pending chunks to be streamed to the client.
    pub pending_chunks: std::collections::VecDeque<(i32, i32)>,
}

// Manual `Clone`: `AtomicU64` is not `Clone`, so the derived impl no
// longer applies after plan 8.4. The clone snapshots the activity stamp.
impl Clone for PlayerSession {
    fn clone(&self) -> Self {
        Self {
            entity_id: self.entity_id,
            uuid: self.uuid,
            username: self.username.clone(),
            properties: self.properties.clone(),
            x: self.x,
            y: self.y,
            z: self.z,
            yaw: self.yaw,
            pitch: self.pitch,
            hp: self.hp,
            food: self.food,
            saturation: self.saturation,
            xp: self.xp,
            on_ground: self.on_ground,
            fall_start_y: self.fall_start_y,
            dead: self.dead,
            game_mode: self.game_mode,
            dimension: self.dimension,
            inventory: self.inventory.clone(),
            selected_hotbar: self.selected_hotbar,
            open_chest: self.open_chest,
            chest_sync_tx: self.chest_sync_tx.clone(),
            pending_teleport_id: self.pending_teleport_id,
            pending_keep_alive: self.pending_keep_alive,
            last_activity: AtomicU64::new(self.last_activity.load(Ordering::Relaxed)),
            tx: self.tx.clone(),
            chunk_batch_state: self.chunk_batch_state,
            pending_chunks: self.pending_chunks.clone(),
        }
    }
}

/// Per-player ChunkBatch sliding-window flow-control state.
#[derive(Clone, Copy, Debug, Default)]
pub struct ChunkBatchState {
    /// Target chunks to stream per server tick (clamped to 4..=64).
    pub desired_chunks_per_tick: f32,
    /// In-flight unacknowledged batch window (max 3 before pausing new sends).
    pub unacknowledged_batches: u8,
    /// Server-tick credit accumulated for chunk streaming.
    pub chunk_credit: f32,
}

impl ChunkBatchState {
    /// Applies a batch acknowledgment, updating flow control state.
    pub fn on_batch_received(&mut self, chunks_received: i32) {
        if self.unacknowledged_batches > 0 {
            self.unacknowledged_batches -= 1;
        }
        // Increase credit for acknowledged chunks
        self.chunk_credit += chunks_received as f32;
        // Clamp credit to a reasonable max to prevent runaway
        self.chunk_credit = self.chunk_credit.min(128.0);
    }

    /// Attempts to consume credit for a batch of the given size.
    pub fn try_consume_credit(&mut self, batch_size: usize) -> bool {
        // Can only send if credit is available AND we are within the unacknowledged batch limit
        if self.chunk_credit >= batch_size as f32 && self.unacknowledged_batches < 3 {
            self.chunk_credit -= batch_size as f32;
            self.unacknowledged_batches += 1;
            true
        } else {
            false
        }
    }
}

/// Serializable Play state, independent of the host's transport and channels.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct DllPlayerState {
    entity_id: i32,
    uuid: Uuid,
    pub(crate) username: String,
    pub(crate) transform: (f64, f64, f64, f32, f32),
    pub(crate) dimension: crate::world::worldgen::DimensionId,
    pub(crate) game_mode: u8,
    pub(crate) inventory: Vec<SavedSlot>,
    pub(crate) selected_hotbar: u8,
    pub(crate) open_chest: Option<(crate::world::worldgen::DimensionId, i32, i32, i32)>,
    #[serde(default)]
    pub(crate) pending_keep_alive: Option<(i64, u64)>,
    #[serde(default)]
    pub(crate) loaded_chunks: HashSet<(i32, i32)>,
}

impl PlayerSession {
    /// Refreshes the last-activity stamp (plan 8.4).
    pub(crate) fn touch_activity(&self) {
        self.last_activity
            .store(epoch_secs_now(), Ordering::Relaxed);
    }

    /// Whole seconds between the last activity stamp and `now_epoch`
    /// (both epoch seconds; saturates at 0 on clock skew).
    pub(crate) fn idle_secs(&self, now_epoch: u64) -> u64 {
        now_epoch.saturating_sub(self.last_activity.load(Ordering::Relaxed))
    }

    /// Saves the session metadata and its current inventory snapshot.
    pub fn save_checkpoint(&self) -> std::io::Result<Vec<u8>> {
        let snapshot = DllPlayerState {
            entity_id: self.entity_id,
            uuid: self.uuid,
            username: self.username.clone(),
            transform: (self.x, self.y, self.z, self.yaw, self.pitch),
            dimension: self.dimension,
            game_mode: self.game_mode,
            inventory: self.inventory.clone(),
            selected_hotbar: self.selected_hotbar,
            open_chest: self.open_chest,
            pending_keep_alive: self.pending_keep_alive.map(|(id, sent)| {
                (
                    id,
                    u64::try_from(sent.elapsed().as_millis()).unwrap_or(u64::MAX),
                )
            }),
            // The legacy reader owns chunk tracking locally.
            loaded_chunks: HashSet::new(),
        };
        let mut output = b"RB26PS01".to_vec();
        serde_json::to_writer(&mut output, &snapshot).map_err(std::io::Error::other)?;
        Ok(output)
    }

    /// Restores checkpointed fields onto the matching connected session.
    /// A malformed or mismatched checkpoint leaves the session untouched.
    pub fn restore_checkpoint(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        let snapshot = DllPlayerState::decode_checkpoint(bytes)?;
        if snapshot.entity_id != self.entity_id
            || snapshot.uuid != self.uuid
            || snapshot.username != self.username
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "26.3 Play checkpoint belongs to a different session",
            ));
        }
        (self.x, self.y, self.z, self.yaw, self.pitch) = snapshot.transform;
        self.dimension = snapshot.dimension;
        self.game_mode = snapshot.game_mode;
        self.inventory = snapshot.inventory;
        self.selected_hotbar = snapshot.selected_hotbar;
        self.open_chest = snapshot.open_chest;
        Ok(())
    }
}

impl DllPlayerState {
    /// Creates a fresh player state for a session entering Play via ABI v6.
    pub(crate) fn new_for_join(
        entity_id: i32,
        uuid: Uuid,
        username: String,
        transform: (f64, f64, f64, f32, f32),
        dimension: crate::world::worldgen::DimensionId,
        game_mode: u8,
    ) -> Self {
        Self {
            entity_id,
            uuid,
            username,
            transform,
            dimension,
            game_mode,
            inventory: Vec::new(),
            selected_hotbar: 0,
            open_chest: None,
            pending_keep_alive: None,
            loaded_chunks: HashSet::new(),
        }
    }

    /// Reconstructs validated gameplay data without an existing session or socket.
    pub fn decode_checkpoint(bytes: &[u8]) -> std::io::Result<Self> {
        let invalid = || {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid 26.3 Play checkpoint",
            )
        };
        let payload = bytes.strip_prefix(b"RB26PS01").ok_or_else(invalid)?;
        let snapshot: Self = serde_json::from_slice(payload).map_err(|_| invalid())?;
        snapshot.validate_checkpoint()?;
        Ok(snapshot)
    }

    pub(crate) fn checkpoint_entity_id(&self) -> i32 {
        self.entity_id
    }

    pub(crate) fn checkpoint_uuid(&self) -> Uuid {
        self.uuid
    }

    pub(crate) fn validate_checkpoint(&self) -> std::io::Result<()> {
        let (x, y, z, yaw, pitch) = self.transform;
        if ![x, y, z, f64::from(yaw), f64::from(pitch)]
            .iter()
            .all(|v| v.is_finite())
            || self.game_mode > 3
            || self.selected_hotbar > 8
            || self.inventory.len() > 46
            || self.inventory.iter().any(|slot| {
                slot.count < 0 || slot.item_id < 0 || (slot.count > 0 && slot.item_id == 0)
            })
            || self
                .open_chest
                .is_some_and(|chest| chest.0 != self.dimension)
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid 26.3 Play checkpoint",
            ));
        }
        Ok(())
    }
}

/// Default per-player outbound byte budget (64 MiB, accommodates high view-distance chunk bursts).
pub struct ServerState {
    play_dispatch: tokio::sync::mpsc::Sender<tick::PlayTickInput>,
    play_inputs: std::sync::Mutex<Option<tokio::sync::mpsc::Receiver<tick::PlayTickInput>>>,
    /// Active configuration.
    pub config: ServerConfig,
    /// Per-boot server session UUID sent in `login_finished`.
    pub server_session_id: Uuid,
    /// Next unique entity ID.
    pub next_entity_id: AtomicI32,
    /// Total executed server ticks.
    pub tick_count: AtomicU64,
    /// Last `tick_count` persisted to `level_meta`.
    last_saved_tick: AtomicU64,
    /// Serializes concurrent `save_all` calls.
    save_mutex: tokio::sync::Mutex<()>,
    /// Last tick duration in microseconds.
    pub last_tick_us: AtomicU64,
    /// Maximum observed tick duration in microseconds.
    pub max_tick_us: AtomicU64,
    /// Total completed world autosave/manual saves.
    pub saves_total: AtomicU64,
    /// Total failed world save attempts.
    pub save_errors_total: AtomicU64,
    /// Duration of the last world save in milliseconds.
    pub last_save_ms: AtomicU64,
    /// Server boot timestamp for uptime/TPS calculation.
    pub boot_instant: std::time::Instant,
    /// Active players keyed by `entity_id`.
    pub players: RwLock<FxHashMap<i32, PlayerSession>>,
    /// Per-player `(portal_ticks, portal_cooldown_ticks)` for Nether/End portal transitions.
    pub portal_state: RwLock<FxHashMap<i32, (u16, u16)>>,
    /// Chunks whose `block_entities`, `block_ticks`, and `entities` have already been lazily loaded from `.mca`.
    pub loaded_extra_chunks: RwLock<FxHashSet<(crate::world::worldgen::DimensionId, i32, i32)>>,
    /// Per-player live inventory handles for hot-reload / save-all.
    pub live_inventories:
        RwLock<FxHashMap<i32, Arc<std::sync::Mutex<crate::gameplay::inventory::PlayerInventory>>>>,
    /// Mutable world chunk store.
    pub world: RwLock<WorldState>,
    /// Persisted 27-slot chest container block entities.
    pub containers: RwLock<crate::world::containers::ContainerStore>,
    /// Server whitelist and ban lists (`world/access_control.json`).
    pub access: RwLock<AccessControl>,
    /// Vanilla-compatible `level.dat` metadata.
    pub level_meta: RwLock<crate::world::LevelMetadata>,
    /// Active world rules used by simulation systems such as mob explosions.
    pub game_rules: RwLock<crate::world::gamerules::GameRules>,
    /// Scheduled-tick world simulation engine (gravity, fluids, crops, fire).
    pub world_sim: RwLock<crate::world::sim::WorldSim>,
    /// Persistent furnace block entities (`world/furnaces.json`).
    pub furnaces: RwLock<crate::world::sim::FurnaceStore>,
    /// Active world entities and mobs.
    pub entities: RwLock<EntityManager>,
    /// Active player dimension overrides keyed by player UUID.
    pub player_dimensions: RwLock<FxHashMap<Uuid, crate::world::worldgen::DimensionId>>,
    /// Per-player bed respawn coordinates `(x, y, z)` in Overworld.
    pub bed_spawns: RwLock<FxHashMap<Uuid, (f64, f64, f64)>>,
    /// Per-player gameplay statistics keyed by player UUID.
    pub player_stats: RwLock<FxHashMap<Uuid, PlayerStats>>,
    /// Server-wide scoreboard objectives and scores.
    pub scoreboard: RwLock<crate::gameplay::scoreboard::ScoreboardState>,
    /// Persistent profiles from trusted proxy forwarding, used to recover skin properties.
    pub profile_cache: rad_core::profile_cache::ProfileCache,
    /// Per-player advancement progress keyed by player UUID.
    pub advancements: RwLock<FxHashMap<Uuid, crate::gameplay::advancements::AdvancementTracker>>,
    /// Advancement definitions (datapack-loaded, built-in fallback).
    pub advancement_registry: Arc<crate::gameplay::advancements::AdvancementRegistry>,
    /// Per-player sleep state (beds / night skip).
    pub sleeping: RwLock<crate::gameplay::player_lifecycle::SleepManager>,
    /// Dimension-keyed Brewing Stand states.
    pub brewing_stands: RwLock<crate::gameplay::inventory::brewing::BrewingStandStore>,
    /// Live villager merchant states keyed by entity ID.
    pub villagers: RwLock<FxHashMap<i32, crate::gameplay::villager::VillagerMerchant>>,
    /// Live vehicle states keyed by entity ID.
    pub vehicles: RwLock<FxHashMap<i32, crate::gameplay::vehicles_bosses::VehicleState>>,
    /// Live boss states keyed by entity ID.
    pub bosses: RwLock<FxHashMap<i32, crate::gameplay::vehicles_bosses::BossState>>,
    /// Registered native and WASM server radons.
    pub radons: RwLock<ServerRadonManager>,
    /// Loaded runtime crafting recipes (`<world_dir>/datapacks/recipes/*.json`).
    ///
    /// Shared as an `Arc` (plan 8.16): joins and crafting-table opens clone
    /// the `Arc` instead of deep-cloning every recipe; `/reload` swaps in a
    /// freshly loaded `Arc` in one assignment.
    pub recipes: RwLock<Arc<Vec<crate::gameplay::inventory::DataPackRecipe>>>,
    /// Total TCP connections accepted since boot.
    pub total_connections: std::sync::atomic::AtomicU64,
    /// Active runtime difficulty (`0` = peaceful, `1` = easy, `2` = normal, `3` = hard).
    pub difficulty: std::sync::atomic::AtomicU8,
    /// Validated runtime Minecraft version package (`versions/26.3/`).
    pub version_package: Arc<rad_core::version_package::LoadedVersionPackage>,
    /// Pre-resolved 26.3 registries backed by `version_package`.
    pub registries: Arc<Version26_3Registries>,
}

impl ServerState {
    /// Creates a new [`ServerState`] with optional Anvil `.mca` persistence directory
    /// and a validated runtime [`LoadedVersionPackage`](rad_core::version_package::LoadedVersionPackage).
    #[must_use]
    pub fn new_with_world_dir_and_package(
        config: ServerConfig,
        world_dir: Option<PathBuf>,
        version_package: Arc<rad_core::version_package::LoadedVersionPackage>,
    ) -> Self {
        let registries = Arc::new(
            Version26_3Registries::from_provider(
                Arc::new(ArcPackageRegistryProvider(Arc::clone(&version_package))),
                false,
            )
            .expect("validated version package must contain all required 26.3 registries"),
        );
        Self::new_with_world_dir_and_registries(config, world_dir, version_package, registries)
    }

    /// Creates a new [`ServerState`] with explicit `version_package` and resolved `registries`.
    #[must_use]
    pub fn new_with_world_dir_and_registries(
        config: ServerConfig,
        world_dir: Option<PathBuf>,
        version_package: Arc<rad_core::version_package::LoadedVersionPackage>,
        registries: Arc<Version26_3Registries>,
    ) -> Self {
        let boot_seed = format!(
            "radserver:{}:{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        );
        if let Some(dir) = world_dir.as_deref()
            && dir.exists()
        {
            if dir.join("legacy_block_states.json").exists()
                && let Ok(report) =
                    crate::world::migrate::migrate_legacy_world_with(dir, false, &registries.items)
            {
                for q in &report.quarantined_records {
                    tracing::warn!(quarantine = %q, "legacy world migration quarantined ambiguous entry");
                }
            }
            for legacy_file in ["radbyte_world_profile.json", "schema_version.json"] {
                let p = dir.join(legacy_file);
                if p.exists() {
                    let _ = std::fs::remove_file(p);
                }
            }
            for legacy_empty_dir in ["playerdata", "backups"] {
                let d = dir.join(legacy_empty_dir);
                if d.is_dir() {
                    let _ = std::fs::remove_dir(d);
                }
            }
        }
        let mut containers = world_dir
            .as_deref()
            .map(crate::world::containers::ContainerStore::load_from_dir)
            .unwrap_or_default();
        let mut access = world_dir
            .as_deref()
            .map(AccessControl::load_from_dir)
            .unwrap_or_default();
        if let Some(wl) = config.white_list {
            access.whitelist_enabled = wl;
        }
        let mut level_meta = world_dir
            .as_deref()
            .map(crate::world::LevelMetadata::load_from_dir)
            .unwrap_or_default();
        level_meta.level_name = config.level_name.clone();
        if config.world_seed != 0 {
            level_meta.random_seed = config.world_seed;
        }
        level_meta.game_type = i32::from(config.game_mode);
        let mut furnaces = world_dir
            .as_deref()
            .map(crate::world::sim::FurnaceStore::load_from_dir)
            .unwrap_or_default();
        let mut world_sim = world_dir
            .as_deref()
            .map(crate::world::sim::WorldSim::load_from_dir)
            .unwrap_or_default();
        world_sim.set_rules(config.simulation_rules());
        let mut entity_mgr = EntityManager::new();
        let mut loaded_extra_chunks = FxHashSet::default();
        let mut next_eid = 10_000_i32;
        if let Some(dir) = world_dir.as_deref() {
            // One-shot loot sites already consumed in earlier sessions
            // must not respawn (e.g. the End Ship elytra).
            entity_mgr.adopt_loot_taken_from_world(dir);
            let spawn_cx = level_meta.spawn_x.div_euclid(16);
            let spawn_cz = level_meta.spawn_z.div_euclid(16);
            let preload_r = config.simulation_distance.clamp(1, 6);
            for (cx, cz) in crate::world::chunks_in_radius(spawn_cx, spawn_cz, preload_r) {
                loaded_extra_chunks.insert((
                    crate::world::worldgen::DimensionId::Overworld,
                    cx,
                    cz,
                ));
                let (bes, ticks) =
                    crate::world::WorldState::load_chunk_block_entities_and_ticks_from_mca(
                        dir,
                        crate::world::worldgen::DimensionId::Overworld,
                        cx,
                        cz,
                    );
                apply_block_entities_to_stores(bes, &registries, &mut containers, &mut furnaces);
                apply_block_ticks_to_sim(ticks, &mut world_sim);
                let (items, mobs) = crate::gameplay::entity::load_entities_in_chunk_from_mca(
                    dir,
                    crate::world::worldgen::DimensionId::Overworld,
                    cx,
                    cz,
                    &mut next_eid,
                    &registries,
                );
                for item in items {
                    entity_mgr.insert_dropped_item(item);
                }
                for mob in mobs {
                    entity_mgr.insert_mob(mob);
                }
            }
        }
        let recipes = world_dir
            .as_deref()
            .map(crate::gameplay::inventory::load_custom_recipes_from_dir)
            .unwrap_or_default();
        let profile_cache = world_dir
            .as_deref()
            .map(rad_core::profile_cache::ProfileCache::load_from_dir)
            .unwrap_or_else(|| {
                rad_core::profile_cache::ProfileCache::load_from_dir(std::path::Path::new("."))
            });
        let is_vanilla_3d_world = world_dir
            .as_deref()
            .is_some_and(|dir| dir.join("dimensions").is_dir());
        let generator = if config.world_type.eq_ignore_ascii_case("seeded") || is_vanilla_3d_world {
            let seed = if level_meta.random_seed != 0 {
                level_meta.random_seed
            } else if config.world_seed != 0 {
                config.world_seed
            } else {
                0x5EED_2603_i64
            };
            crate::world::worldgen::WorldGenerator::Seeded(seed)
        } else {
            crate::world::worldgen::WorldGenerator::Flat
        };
        let initial_difficulty = config.difficulty;
        // Load radons first so any worldgen guests detected during the
        // scan can be handed to the world (generation reads them via
        // `WorldState::prepare_generation`).
        let radon_manager = ServerRadonManager::load_dir_with_policy(
            std::path::Path::new("radons"),
            &crate::radon::RadonLoadPolicy::from_config(&config),
        );
        let worldgen_guests = radon_manager.worldgen_registry();
        let advancement_registry = Arc::new(world_dir.as_deref().map_or_else(
            crate::gameplay::advancements::AdvancementRegistry::built_in,
            |dir| {
                crate::gameplay::advancements::AdvancementRegistry::load_from_dir(
                    &dir.join("datapacks"),
                )
            },
        ));
        let (play_dispatch, play_inputs) = tokio::sync::mpsc::channel(1024);
        // Spawn finder: only for persisted worlds and only when the loaded
        // metadata has no explicit spawn (zero default) -- an in-memory test
        // world must not generate chunks just by being constructed.
        let backing_world_dir = world_dir.is_some();
        let mut world = WorldState::new_with_registries(world_dir, Arc::clone(&registries))
            .with_generator(generator)
            .with_worldgen_guests(worldgen_guests);
        if backing_world_dir {
            world.resolve_spawn_point(&mut level_meta);
        }
        Self {
            play_dispatch,
            play_inputs: std::sync::Mutex::new(Some(play_inputs)),
            config,
            server_session_id: Uuid::new_v3(&Uuid::NAMESPACE_OID, boot_seed.as_bytes()),
            next_entity_id: AtomicI32::new(next_eid.max(1)),
            tick_count: AtomicU64::new(0),
            last_saved_tick: AtomicU64::new(0),
            save_mutex: tokio::sync::Mutex::new(()),
            last_tick_us: AtomicU64::new(0),
            max_tick_us: AtomicU64::new(0),
            saves_total: AtomicU64::new(0),
            save_errors_total: AtomicU64::new(0),
            last_save_ms: AtomicU64::new(0),
            boot_instant: std::time::Instant::now(),
            players: RwLock::new(FxHashMap::default()),
            portal_state: RwLock::new(FxHashMap::default()),
            loaded_extra_chunks: RwLock::new(loaded_extra_chunks),
            live_inventories: RwLock::new(FxHashMap::default()),
            world: RwLock::new(world),
            containers: RwLock::new(containers),
            access: RwLock::new(access),
            level_meta: RwLock::new(level_meta),
            game_rules: RwLock::new(crate::world::gamerules::GameRules::default()),
            world_sim: RwLock::new(world_sim),
            furnaces: RwLock::new(furnaces),
            entities: RwLock::new(entity_mgr),
            player_dimensions: RwLock::new(FxHashMap::default()),
            bed_spawns: RwLock::new(FxHashMap::default()),
            player_stats: RwLock::new(FxHashMap::default()),
            scoreboard: RwLock::new(crate::gameplay::scoreboard::ScoreboardState::default()),
            profile_cache,
            advancements: RwLock::new(FxHashMap::default()),
            advancement_registry,
            sleeping: RwLock::new(crate::gameplay::player_lifecycle::SleepManager::default()),
            brewing_stands: RwLock::new(
                crate::gameplay::inventory::brewing::BrewingStandStore::default(),
            ),
            villagers: RwLock::new(FxHashMap::default()),
            vehicles: RwLock::new(FxHashMap::default()),
            bosses: RwLock::new(FxHashMap::default()),
            radons: RwLock::new(radon_manager),
            recipes: RwLock::new(Arc::new(recipes)),
            total_connections: std::sync::atomic::AtomicU64::new(0),
            difficulty: std::sync::atomic::AtomicU8::new(initial_difficulty),
            version_package,
            registries,
        }
    }

    /// Executes imperative [`ServerCommandAction`]s emitted by radons.
    pub async fn execute_radon_actions(&self, actions: Vec<ServerCommandAction>) {
        // SetBlock guards below snapshot loaded chunks lazily (first
        // SetBlock in the batch) and report skips with a single warn.
        let mut loaded_chunks: Option<
            rustc_hash::FxHashSet<(crate::world::worldgen::DimensionId, i32, i32)>,
        > = None;
        let mut skipped_unknown_state = 0usize;
        let mut skipped_unloaded_chunk = 0usize;
        for action in actions {
            match action {
                ServerCommandAction::BroadcastChat(msg) => {
                    self.broadcast_chat(msg).await;
                }
                ServerCommandAction::SendMessage { entity_id, message } => {
                    if let Some(p) = self.players.read().get(&entity_id) {
                        send_chat_to(&p.tx, message);
                    }
                }
                ServerCommandAction::TeleportPlayer { entity_id, x, y, z } => {
                    if let Some(p) = self.players.write().get_mut(&entity_id) {
                        p.x = x;
                        p.y = y;
                        p.z = z;
                        p.pending_teleport_id = Some(77);
                        if let Ok(bytes) = encode_to_bytes(&SynchronizePlayerPosition {
                            teleport_id: VarInt(77),
                            x,
                            y,
                            z,
                            vx: 0.0,
                            vy: 0.0,
                            vz: 0.0,
                            yaw: p.yaw,
                            pitch: p.pitch,
                            flags: 0,
                        }) {
                            let _ = p.tx.try_send(bytes);
                        }
                    }
                }
                ServerCommandAction::SetBlock { x, y, z, state_id } => {
                    // Backstop for the radon host validation: states the
                    // registries do not know are dropped, never applied.
                    if self.registries.block_by_state_ref(state_id).is_none() {
                        skipped_unknown_state += 1;
                        continue;
                    }
                    // Loaded-chunk guard (plan 1.10): SetBlock must not
                    // force generation of arbitrary far chunks. The world
                    // `set_block` would load/generate on demand, so skip
                    // when the target chunk is not already cached.
                    let loaded = loaded_chunks
                        .get_or_insert_with(|| self.world.read().loaded_chunk_coords());
                    if !crate::radon::radon_set_block_chunk_loaded(loaded, x, z) {
                        skipped_unloaded_chunk += 1;
                        continue;
                    }
                    if self.world.write().set_block(x, y, z, state_id) {
                        self.broadcast_in_dimension_except(
                            crate::world::worldgen::DimensionId::Overworld,
                            &BlockUpdate {
                                pos: BlockPos::new(x, y, z),
                                block_state: VarInt(i32::from(state_id)),
                            },
                            None,
                        )
                        .await;
                    }
                }
                ServerCommandAction::KickPlayer { entity_id, reason } => {
                    if let Some(p) = self.players.read().get(&entity_id) {
                        if let Ok(bytes) = encode_to_bytes(&PlayDisconnect {
                            reason: NbtTag::String(reason),
                        }) {
                            let _ = p.tx.try_send(bytes);
                        }
                        p.tx.disconnect();
                    }
                }
            }
        }
        if skipped_unknown_state > 0 || skipped_unloaded_chunk > 0 {
            warn!(
                skipped_unknown_state,
                skipped_unloaded_chunk,
                "radon SetBlock actions skipped (unknown state or unloaded chunk)"
            );
        }
    }

    /// Advances `level_meta` world age and day time by elapsed server ticks since last sync,
    /// returning `(game_time, day_time)`.
    pub async fn sync_level_time(&self) -> (i64, i64) {
        let mut meta = self.level_meta.write();
        let cur_tick = self.tick_count.load(Ordering::Relaxed);
        let prev_tick = self.last_saved_tick.swap(cur_tick, Ordering::Relaxed);
        let delta = cur_tick.saturating_sub(prev_tick) as i64;
        meta.time = meta.time.saturating_add(delta);
        meta.day_time = meta.day_time.saturating_add(delta);
        (meta.time, meta.day_time)
    }

    /// Sets `day_time` (clamped `>= 0`) after syncing elapsed ticks, returning `(game_time, day_time)`.
    pub async fn set_day_time(&self, day_time: i64) -> (i64, i64) {
        let mut meta = self.level_meta.write();
        let cur_tick = self.tick_count.load(Ordering::Relaxed);
        let prev_tick = self.last_saved_tick.swap(cur_tick, Ordering::Relaxed);
        let delta = cur_tick.saturating_sub(prev_tick) as i64;
        meta.time = meta.time.saturating_add(delta);
        meta.day_time = day_time.max(0);
        (meta.time, meta.day_time)
    }

    /// Adds `delta_day_time` to `day_time` after syncing elapsed ticks, returning `(game_time, day_time)`.
    pub async fn add_day_time(&self, delta_day_time: i64) -> (i64, i64) {
        let mut meta = self.level_meta.write();
        let cur_tick = self.tick_count.load(Ordering::Relaxed);
        let prev_tick = self.last_saved_tick.swap(cur_tick, Ordering::Relaxed);
        let delta = cur_tick.saturating_sub(prev_tick) as i64;
        meta.time = meta.time.saturating_add(delta);
        meta.day_time = meta
            .day_time
            .saturating_add(delta)
            .saturating_add(delta_day_time)
            .max(0);
        (meta.time, meta.day_time)
    }

    /// Snapshots the outbound senders matching `include` under a short
    /// `players.read()` (plan 9.1 stage 1): broadcast callers encode and
    /// send with no players lock held, so joins/removals and other
    /// broadcasts never queue behind a long recipient loop. A player who
    /// joins after the snapshot misses this packet; one who leaves after
    /// it simply fails the (ignored) send.
    fn snapshot_broadcast_targets(
        &self,
        exclude_entity_id: Option<i32>,
        mut include: impl FnMut(&PlayerSession) -> bool,
    ) -> Vec<OutboundSender> {
        let players = self.players.read();
        players
            .iter()
            .filter(|(eid, session)| Some(**eid) != exclude_entity_id && include(session))
            .map(|(_, session)| session.tx.clone())
            .collect()
    }

    /// Broadcasts an encoded packet to all players except `exclude_entity_id`.
    pub async fn broadcast_except<P: Packet>(&self, pkt: &P, exclude_entity_id: Option<i32>) {
        let Ok(bytes) = encode_to_bytes(pkt) else {
            return;
        };
        for tx in self.snapshot_broadcast_targets(exclude_entity_id, |_| true) {
            let _ = tx.try_send(bytes.clone());
        }
    }

    /// Broadcasts a pre-encoded packet (zero-copy) to all players except `exclude_entity_id`.
    pub async fn broadcast_bytes_except(
        &self,
        bytes: bytes::Bytes,
        exclude_entity_id: Option<i32>,
    ) {
        for tx in self.snapshot_broadcast_targets(exclude_entity_id, |_| true) {
            let _ = tx.try_send(bytes.clone());
        }
    }

    /// Broadcasts an encoded packet to all players in `dim` except `exclude_entity_id`.
    pub async fn broadcast_in_dimension_except<P: Packet>(
        &self,
        dim: crate::world::worldgen::DimensionId,
        pkt: &P,
        exclude_entity_id: Option<i32>,
    ) {
        let Ok(bytes) = encode_to_bytes(pkt) else {
            return;
        };
        for tx in
            self.snapshot_broadcast_targets(exclude_entity_id, |session| session.dimension == dim)
        {
            let _ = tx.try_send(bytes.clone());
        }
    }

    /// Broadcasts a pre-encoded packet (zero-copy) to all players in `dim` except `exclude_entity_id`.
    pub async fn broadcast_bytes_in_dimension_except(
        &self,
        dim: crate::world::worldgen::DimensionId,
        bytes: bytes::Bytes,
        exclude_entity_id: Option<i32>,
    ) {
        for tx in
            self.snapshot_broadcast_targets(exclude_entity_id, |session| session.dimension == dim)
        {
            let _ = tx.try_send(bytes.clone());
        }
    }

    /// Broadcasts an encoded packet to players in `dim` within `view_distance` of `entity_pos`.
    pub async fn broadcast_in_view_distance_except<P: Packet>(
        &self,
        dim: crate::world::worldgen::DimensionId,
        entity_pos: (f64, f64),
        pkt: &P,
        exclude_entity_id: Option<i32>,
    ) {
        let Ok(bytes) = encode_to_bytes(pkt) else {
            return;
        };
        let vd = self.config.view_distance;
        for tx in self.snapshot_broadcast_targets(exclude_entity_id, |session| {
            session.dimension == dim
                && crate::world::async_chunks::is_within_view_distance(
                    (session.x, session.z),
                    entity_pos,
                    vd,
                )
        }) {
            let _ = tx.try_send(bytes.clone());
        }
    }

    /// Broadcasts a pre-encoded packet (zero-copy) to players in `dim` within `view_distance` of `entity_pos`.
    pub async fn broadcast_bytes_in_view_distance_except(
        &self,
        dim: crate::world::worldgen::DimensionId,
        entity_pos: (f64, f64),
        bytes: bytes::Bytes,
        exclude_entity_id: Option<i32>,
    ) {
        let vd = self.config.view_distance;
        for tx in self.snapshot_broadcast_targets(exclude_entity_id, |session| {
            session.dimension == dim
                && crate::world::async_chunks::is_within_view_distance(
                    (session.x, session.z),
                    entity_pos,
                    vd,
                )
        }) {
            let _ = tx.try_send(bytes.clone());
        }
    }

    /// Switches `entity_id` to `target_dim`, sending `Respawn`, new chunks, and updating visibility.
    /// Lazily loads `block_entities`, `block_ticks`, and `entities` for any unvisited chunks in `coords`.
    pub async fn ensure_chunks_extras_loaded(
        &self,
        dim: crate::world::worldgen::DimensionId,
        coords: &[(i32, i32)],
    ) {
        let Some(world_dir) = self.world.read().world_dir().map(PathBuf::from) else {
            return;
        };
        let to_load: Vec<(i32, i32)> = {
            let mut loaded = self.loaded_extra_chunks.write();
            coords
                .iter()
                .copied()
                .filter(|&(cx, cz)| loaded.insert((dim, cx, cz)))
                .collect()
        };
        if to_load.is_empty() {
            return;
        }
        // Plan 8.15: all .mca reads + decompression for the batch run in ONE
        // spawn_blocking (owned world_dir/coords/registries Arc), in the same
        // coordinate order as before (including the sequential temporary
        // entity ids, which are discarded and reassigned on insertion below).
        // The aggregation/insertion under the store locks is unchanged.
        let registries = Arc::clone(&self.registries);
        let (all_bes, all_ticks, all_items, all_mobs) = tokio::task::spawn_blocking(move || {
            let mut all_bes = Vec::new();
            let mut all_ticks = Vec::new();
            let mut all_items = Vec::new();
            let mut all_mobs = Vec::new();
            let mut tmp_eid = 1_i32;
            for (cx, cz) in to_load {
                let (bes, ticks) =
                    crate::world::WorldState::load_chunk_block_entities_and_ticks_from_mca(
                        &world_dir, dim, cx, cz,
                    );
                all_bes.extend(bes);
                all_ticks.extend(ticks);
                let (items, mobs) = crate::gameplay::entity::load_entities_in_chunk_from_mca(
                    &world_dir,
                    dim,
                    cx,
                    cz,
                    &mut tmp_eid,
                    &registries,
                );
                all_items.extend(items);
                all_mobs.extend(mobs);
            }
            (all_bes, all_ticks, all_items, all_mobs)
        })
        .await
        .unwrap_or_default();
        if !all_bes.is_empty() {
            let mut containers = self.containers.write();
            let mut furnaces = self.furnaces.write();
            apply_block_entities_to_stores(
                all_bes,
                &self.registries,
                &mut containers,
                &mut furnaces,
            );
        }
        if !all_ticks.is_empty() {
            let mut sim = self.world_sim.write();
            apply_block_ticks_to_sim(all_ticks, &mut sim);
        }
        if !all_items.is_empty() || !all_mobs.is_empty() {
            let mut entities = self.entities.write();
            for mut item in all_items {
                item.entity_id = self.next_entity_id.fetch_add(1, Ordering::Relaxed);
                entities.insert_dropped_item(item);
            }
            for mut mob in all_mobs {
                mob.entity_id = self.next_entity_id.fetch_add(1, Ordering::Relaxed);
                entities.insert_mob(mob);
            }
        }
    }

    /// Switches a player's active dimension at their current coordinates.
    pub async fn switch_player_dimension(
        &self,
        entity_id: i32,
        target_dim: crate::world::worldgen::DimensionId,
    ) {
        self.switch_player_dimension_at(entity_id, target_dim, None)
            .await;
    }

    /// Switches a player's active dimension, optionally moving them to `target_pos`.
    pub async fn switch_player_dimension_at(
        &self,
        entity_id: i32,
        target_dim: crate::world::worldgen::DimensionId,
        target_pos: Option<(f64, f64, f64)>,
    ) {
        let info = {
            let mut players = self.players.write();
            let Some(p) = players.get_mut(&entity_id) else {
                return;
            };
            let old_dim = p.dimension;
            if old_dim == target_dim {
                return;
            }
            p.dimension = target_dim;
            p.pending_teleport_id = Some(99);
            if let Some((tx, ty, tz)) = target_pos {
                p.x = tx;
                p.y = ty;
                p.z = tz;
                p.fall_start_y = None;
            }
            (
                p.uuid,
                p.username.clone(),
                p.properties.clone(),
                old_dim,
                p.x,
                p.y,
                p.z,
                p.yaw,
                p.pitch,
                p.game_mode,
                p.tx.clone(),
            )
        };
        let (uuid, username, properties, old_dim, px, py, pz, yaw, pitch, game_mode, tx) = info;
        self.player_dimensions.write().insert(uuid, target_dim);
        match target_dim {
            crate::world::worldgen::DimensionId::Nether => {
                self.advancements
                    .write()
                    .entry(uuid)
                    .or_default()
                    .grant("minecraft:story/enter_the_nether");
            }
            crate::world::worldgen::DimensionId::End => {
                self.advancements
                    .write()
                    .entry(uuid)
                    .or_default()
                    .grant("minecraft:story/enter_the_end");
            }
            crate::world::worldgen::DimensionId::Overworld => {}
        }

        let mut batch = BytesMut::with_capacity(4096);
        let _ = encode_packet(
            &Respawn {
                dimension_type: VarInt(target_dim.type_id()),
                dimension_name: target_dim.resource_name().into(),
                hashed_seed: 0,
                game_mode,
                previous_game_mode: -1,
                is_debug: false,
                is_flat: false,
                death_location: None,
                portal_cooldown: VarInt(0),
                sea_level: VarInt(64),
                data_kept: 0x03,
            },
            &mut batch,
        );

        let center_cx = (px.floor() as i32).div_euclid(16);
        let center_cz = (pz.floor() as i32).div_euclid(16);
        let _ = encode_packet(
            &SetChunkCacheCenter {
                chunk_x: VarInt(center_cx),
                chunk_z: VarInt(center_cz),
            },
            &mut batch,
        );
        let _ = encode_packet(
            &SetDefaultSpawnPosition {
                dimension_name: target_dim.resource_name().into(),
                location: BlockPos::new(px as i32, py as i32, pz as i32),
                yaw: 0.0,
                pitch: 0.0,
            },
            &mut batch,
        );
        let radius = self.config.view_distance.clamp(1, 3);
        let coords = crate::world::chunks_in_radius(center_cx, center_cz, radius);
        // Stream the target dimension through the same machinery as
        // joins/movement: generation runs off the world lock and packets are
        // encoded from the stream's own column snapshots (sharing the
        // ChunkPacketCache), instead of holding `world.write()` across the
        // whole chunk burst.
        let mut stream = play_helpers::ChunkStream::new(self, target_dim, &coords);
        for wave in crate::world::async_chunks::chunk_waves(
            &coords,
            crate::world::async_chunks::CHUNK_STREAM_WAVE_SIZE,
        ) {
            stream.generate_wave_async(self, wave).await;
        }
        // Encode after every wave landed: all planned neighbours exist, so the
        // packets come out in `coords` order exactly like the former
        // chunk_packet_in loop, while encoding still goes through the shared
        // ChunkPacketCache with no world lock held.
        let _ = stream.encode_ready(self, &mut batch);
        let _ = encode_packet(
            &SynchronizePlayerPosition {
                teleport_id: VarInt(99),
                x: px,
                y: py,
                z: pz,
                vx: 0.0,
                vy: 0.0,
                vz: 0.0,
                yaw,
                pitch,
                flags: 0,
            },
            &mut batch,
        );
        let _ = tx.try_send(batch.freeze());

        // Update player visibility across old_dim and target_dim.
        // Snapshot-then-encode (plan 9.1 stage 1): minimal clones of the
        // other players are taken under `players.read()`, then every
        // encode/send below happens with no players lock held.
        struct OtherPlayerSnapshot {
            entity_id: i32,
            dimension: crate::world::worldgen::DimensionId,
            tx: OutboundSender,
            uuid: Uuid,
            x: f64,
            y: f64,
            z: f64,
        }
        let others: Vec<OtherPlayerSnapshot> = {
            let players = self.players.read();
            players
                .iter()
                .filter(|(eid, _)| **eid != entity_id)
                .map(|(&eid, other)| OtherPlayerSnapshot {
                    entity_id: eid,
                    dimension: other.dimension,
                    tx: other.tx.clone(),
                    uuid: other.uuid,
                    x: other.x,
                    y: other.y,
                    z: other.z,
                })
                .collect()
        };
        let mut old_dim_eids = Vec::new();
        if let (Ok(remove_switcher), Ok(spawn_switcher)) = (
            encode_to_bytes(&RemoveEntities {
                entity_ids: vec![VarInt(entity_id)],
            }),
            encode_to_bytes(&rad_core::packet::play::SpawnEntity {
                entity_id: VarInt(entity_id),
                uuid,
                entity_type: VarInt(self.registries.entities.player),
                x: px,
                y: py,
                z: pz,
                velocity: rad_core::types::LpVec3::ZERO,
                pitch: 0,
                yaw: 0,
                head_yaw: 0,
                data: VarInt(0),
            }),
        ) {
            let _ = username;
            let _ = properties;
            for other in &others {
                if other.dimension == old_dim {
                    old_dim_eids.push(VarInt(other.entity_id));
                    let _ = other.tx.try_send(remove_switcher.clone());
                } else if other.dimension == target_dim {
                    let _ = other.tx.try_send(spawn_switcher.clone());
                    if let Ok(spawn_other) = encode_to_bytes(&rad_core::packet::play::SpawnEntity {
                        entity_id: VarInt(other.entity_id),
                        uuid: other.uuid,
                        entity_type: VarInt(self.registries.entities.player),
                        x: other.x,
                        y: other.y,
                        z: other.z,
                        velocity: rad_core::types::LpVec3::ZERO,
                        pitch: 0,
                        yaw: 0,
                        head_yaw: 0,
                        data: VarInt(0),
                    }) {
                        let _ = tx.try_send(spawn_other);
                    }
                }
            }
        }
        {
            // Collect old-dimension entity ids and pre-encode the target
            // dimension spawn/metadata frames under `entities.read()`, then
            // send them after the guard drops (plan 9.1 stage 1).
            let mut entity_frames: Vec<bytes::Bytes> = Vec::new();
            {
                let entities = self.entities.read();
                for mob in entities.mobs_in_dimension(old_dim) {
                    old_dim_eids.push(VarInt(mob.entity_id));
                }
                for item in entities.dropped_items_in_dimension(old_dim) {
                    old_dim_eids.push(VarInt(item.entity_id));
                }
                for mob in entities.mobs_in_dimension(target_dim) {
                    if let Ok(bytes) =
                        encode_to_bytes(&mob.to_spawn_packet_with(&self.registries.entities))
                    {
                        entity_frames.push(bytes);
                    }
                }
                for item in entities.dropped_items_in_dimension(target_dim) {
                    if let Ok(bytes) =
                        encode_to_bytes(&item.to_spawn_packet_with(&self.registries.entities))
                    {
                        entity_frames.push(bytes);
                    }
                    if let Ok(bytes) = encode_to_bytes(&item.to_metadata_packet()) {
                        entity_frames.push(bytes);
                    }
                }
            }
            for bytes in entity_frames {
                let _ = tx.try_send(bytes);
            }
        }
        if !old_dim_eids.is_empty()
            && let Ok(bytes) = encode_to_bytes(&RemoveEntities {
                entity_ids: old_dim_eids,
            })
        {
            let _ = tx.try_send(bytes);
        }
    }

    /// Broadcasts a system chat line to all connected players.
    pub async fn broadcast_chat(&self, message: String) {
        self.broadcast_except(
            &SystemChatMessage {
                content: NbtTag::String(message),
                overlay: false,
            },
            None,
        )
        .await;
    }

    /// Evaluates an advancement event for `uuid`; on new grants awards
    /// reward XP, sends the XP packet, and chats the advancement title.
    /// Returns the new grants.
    pub fn apply_advancement_event(
        &self,
        uuid: Uuid,
        event: &crate::gameplay::advancements::AdvancementEvent,
    ) -> Vec<crate::gameplay::advancements::AdvancementGrant> {
        let grants = {
            let mut map = self.advancements.write();
            map.entry(uuid)
                .or_default()
                .evaluate(event, &self.advancement_registry)
        };
        if grants.is_empty() {
            return grants;
        }
        let total_xp: i32 = grants.iter().map(|g| g.reward_xp as i32).sum();
        let mut players = self.players.write();
        if let Some(p) = players.values_mut().find(|p| p.uuid == uuid) {
            if total_xp > 0 {
                p.xp.add_points(total_xp);
                if let Ok(bytes) = encode_to_bytes(&p.xp.as_packet()) {
                    let _ = p.tx.try_send(bytes);
                }
            }
            for grant in &grants {
                send_chat_to(&p.tx, format!("Advancement made! [{}]", grant.id));
            }
        }
        grants
    }

    /// Loads persisted player data from `<world_dir>/players/<uuid>.dat` (Vanilla 26.3 gzipped NBT),
    /// falling back to legacy `playerdata/<uuid>.dat` or `playerdata/<uuid>.json` if present,
    /// and merges `players/stats/<uuid>.json` when available.
    pub async fn load_player_data(&self, uuid: Uuid) -> Option<SavedPlayerData> {
        self.load_player_data_inner(uuid, None).await
    }

    /// Like [`Self::load_player_data`], but also tries `legacy_uuid` files
    /// when no data exists under `uuid`. Used for the pre-MD5 offline
    /// UUIDs (v3/DNS) issued before the vanilla-compatible derivation, so
    /// existing offline playerdata is not orphaned by the upgrade.
    pub async fn load_player_data_with_legacy(
        &self,
        uuid: Uuid,
        legacy_uuid: Uuid,
    ) -> Option<SavedPlayerData> {
        self.load_player_data_inner(uuid, Some(legacy_uuid)).await
    }

    async fn load_player_data_inner(
        &self,
        uuid: Uuid,
        legacy_uuid: Option<Uuid>,
    ) -> Option<SavedPlayerData> {
        let dir = self.world.read().world_dir()?.to_path_buf();
        let registries = Arc::clone(&self.registries);
        let mut dat_candidates = vec![
            dir.join("players").join("data").join(format!("{uuid}.dat")),
            dir.join("players").join(format!("{uuid}.dat")),
            dir.join("playerdata").join(format!("{uuid}.dat")),
        ];
        let legacy_json = dir.join("playerdata").join(format!("{uuid}.json"));
        let mut stats_candidates = vec![
            dir.join("players")
                .join("stats")
                .join(format!("{uuid}.json")),
        ];
        if let Some(legacy) = legacy_uuid
            && legacy != uuid
        {
            dat_candidates.push(
                dir.join("players")
                    .join("data")
                    .join(format!("{legacy}.dat")),
            );
            dat_candidates.push(dir.join("players").join(format!("{legacy}.dat")));
            dat_candidates.push(dir.join("playerdata").join(format!("{legacy}.dat")));
            stats_candidates.push(
                dir.join("players")
                    .join("stats")
                    .join(format!("{legacy}.json")),
            );
        }
        tokio::task::spawn_blocking(move || {
            let mut loaded = None;
            for dat_path in &dat_candidates {
                // Plan 5.2: compressed size is metadata-capped before the
                // read (the decompressed stream below stays capped at
                // 4 MiB), so a hostile/corrupt `.dat` cannot force a huge
                // allocation just by existing on disk.
                if let Some(compressed) = read_capped_file(dat_path, MAX_PLAYERDATA_FILE_BYTES) {
                    use flate2::read::GzDecoder;
                    use std::io::Read;
                    let mut dec = GzDecoder::new(compressed.as_slice()).take(4 * 1024 * 1024);
                    let mut raw = Vec::new();
                    if dec.read_to_end(&mut raw).is_ok() {
                        let mut cursor = raw.as_slice();
                        if let Ok((_, root)) = rad_core::nbt::decode_named_nbt(&mut cursor)
                            && let Some(parsed) = SavedPlayerData::from_nbt(&root, &registries)
                        {
                            loaded = Some(parsed);
                            break;
                        }
                    }
                }
            }
            if loaded.is_none()
                && let Some(raw) = read_capped_string(&legacy_json, MAX_PLAYERDATA_FILE_BYTES)
            {
                loaded = serde_json::from_str(&raw).ok();
            }
            if let Some(ref mut data) = loaded {
                for stats_path in &stats_candidates {
                    if let Some(raw_stats) =
                        read_capped_string(stats_path, MAX_PLAYERDATA_FILE_BYTES)
                        && let Ok(parsed_stats) = parse_vanilla_player_stats(&raw_stats)
                    {
                        data.stats = parsed_stats;
                        break;
                    }
                }
            }
            loaded
        })
        .await
        .ok()
        .flatten()
    }

    /// Atomically saves a single player's state to `<world_dir>/players/<uuid>.dat`
    /// and `<world_dir>/players/stats/<uuid>.json`, serialized via `save_mutex`.
    pub async fn save_player_data(
        &self,
        uuid: Uuid,
        data: &SavedPlayerData,
    ) -> std::io::Result<()> {
        let _save_guard = self.save_mutex.lock().await;
        self.save_player_data_unlocked(uuid, data).await
    }

    /// Reads the existing player `.dat` root for read-modify-write saving,
    /// bounded exactly like [`Self::load_player_data_inner`]. Searches the
    /// same candidate paths a load would, so a legacy-located file is
    /// merged too (the save then writes the modern path).
    #[allow(dead_code)]
    fn existing_player_root(dir: &std::path::Path, uuid: Uuid) -> Option<NbtTag> {
        for path in [
            dir.join("players").join("data").join(format!("{uuid}.dat")),
            dir.join("players").join(format!("{uuid}.dat")),
            dir.join("playerdata").join(format!("{uuid}.dat")),
        ] {
            let Some(compressed) = read_capped_file(&path, MAX_PLAYERDATA_FILE_BYTES) else {
                continue;
            };
            use flate2::read::GzDecoder;
            use std::io::Read;
            let mut dec = GzDecoder::new(compressed.as_slice()).take(4 * 1024 * 1024);
            let mut raw = Vec::new();
            if dec.read_to_end(&mut raw).is_ok() {
                let mut cursor = raw.as_slice();
                if let Ok((_, root)) = rad_core::nbt::decode_named_nbt(&mut cursor) {
                    return Some(root);
                }
            }
        }
        None
    }

    async fn save_player_data_unlocked(
        &self,
        uuid: Uuid,
        data: &SavedPlayerData,
    ) -> std::io::Result<()> {
        let Some(dir) = self
            .world
            .read()
            .world_dir()
            .map(std::path::Path::to_path_buf)
        else {
            return Ok(());
        };
        let data_version = rad_version::MC_26_3.world_data_version;
        let stats_json_bytes = format_vanilla_player_stats(&data.stats)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let registries = Arc::clone(&self.registries);
        let data_owned = data.clone();
        tokio::task::spawn_blocking(move || {
            use flate2::Compression;
            use flate2::write::GzEncoder;
            use std::io::Write;
            // Read-modify-write: merge into the existing root so tags we do
            // not own (attributes, effects, ender chest, ...) survive.
            let nbt_tag = match ServerState::existing_player_root(&dir, uuid) {
                Some(existing) => data_owned.merge_into_nbt(&existing, &registries),
                None => data_owned.to_nbt(&registries),
            };
            let mut nbt_bytes = BytesMut::new();
            rad_core::nbt::encode_named_nbt("", &nbt_tag, &mut nbt_bytes)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
            enc.write_all(&nbt_bytes)?;
            let gz = enc.finish()?;

            let players_dir = dir.join("players");
            let dat_dir = if players_dir.join("data").exists()
                || dir.join("dimensions").join("minecraft").exists()
            {
                players_dir.join("data")
            } else {
                players_dir.clone()
            };
            std::fs::create_dir_all(&dat_dir)?;
            let tmp_path = dat_dir.join(format!("{uuid}.dat.{}", unique_tmp_suffix()));
            let final_path = dat_dir.join(format!("{uuid}.dat"));
            let mut file = std::fs::File::create(&tmp_path)?;
            file.write_all(&gz)?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&tmp_path, &final_path)?;

            let stats_dir = players_dir.join("stats");
            std::fs::create_dir_all(&stats_dir)?;
            let stats_tmp = stats_dir.join(format!("{uuid}.json.{}", unique_tmp_suffix()));
            let stats_final = stats_dir.join(format!("{uuid}.json"));
            std::fs::write(&stats_tmp, stats_json_bytes)?;
            std::fs::rename(&stats_tmp, &stats_final)?;

            let adv_dir = players_dir.join("advancements");
            std::fs::create_dir_all(&adv_dir)?;
            let adv_final = adv_dir.join(format!("{uuid}.json"));
            if !adv_final.exists() {
                let adv_tmp = adv_dir.join(format!("{uuid}.json.{}", unique_tmp_suffix()));
                let adv_json = format!("{{\"DataVersion\":{data_version}}}");
                std::fs::write(&adv_tmp, adv_json)?;
                std::fs::rename(&adv_tmp, &adv_final)?;
            }

            for legacy in [
                dir.join("playerdata").join(format!("{uuid}.dat")),
                dir.join("playerdata").join(format!("{uuid}.json")),
            ] {
                if legacy.exists() {
                    let _ = std::fs::remove_file(&legacy);
                }
            }
            Ok(())
        })
        .await
        .map_err(|e| std::io::Error::other(format!("playerdata save task failed: {e}")))?
    }

    /// Disconnects all active player sessions cleanly (used on coordinated shutdown).
    pub async fn disconnect_all(&self, reason: &str) {
        let disconnect_bytes = encode_to_bytes(&PlayDisconnect {
            reason: NbtTag::String(reason.to_owned()),
        })
        .ok();
        let players = self.players.read();
        for p in players.values() {
            if let Some(ref bytes) = disconnect_bytes {
                let _ = p.tx.try_send(bytes.clone());
            }
            p.tx.disconnect();
        }
    }

    /// Persists all dirty chunks (async I/O with revision guard) and all online players' state.
    pub async fn save_all(&self) -> std::io::Result<usize> {
        let _save_guard = self.save_mutex.lock().await;
        let snapshots: Vec<(Uuid, SavedPlayerData)> = {
            let dims = self.player_dimensions.read();
            let stats_map = self.player_stats.read();
            let bed_map = self.bed_spawns.read();
            let adv_map = self.advancements.read();
            let players = self.players.read();
            players
                .values()
                .map(|p| {
                    (
                        p.uuid,
                        SavedPlayerData {
                            x: p.x,
                            y: p.y,
                            z: p.z,
                            yaw: p.yaw,
                            pitch: p.pitch,
                            hp: p.hp,
                            food: p.food,
                            saturation: p.saturation,
                            xp_level: p.xp.level,
                            xp_progress: p.xp.progress,
                            total_xp: p.xp.total_xp,
                            game_mode: p.game_mode,
                            inventory: p.inventory.clone(),
                            selected_hotbar: p.selected_hotbar,
                            dimension: dims.get(&p.uuid).copied().unwrap_or_default(),
                            stats: stats_map.get(&p.uuid).copied().unwrap_or_default(),
                            bed_spawn: bed_map.get(&p.uuid).map(|&(x, y, z)| BedSpawn {
                                x,
                                y,
                                z,
                                dimension: crate::world::worldgen::DimensionId::Overworld,
                            }),
                            advancements: adv_map
                                .get(&p.uuid)
                                .map_or_else(Vec::new, |t| t.granted_ids()),
                            advancement_progress: adv_map
                                .get(&p.uuid)
                                .map_or_else(Vec::new, |t| t.progress_pairs()),
                        },
                    )
                })
                .collect()
        };
        for (uuid, data) in snapshots {
            self.save_player_data_unlocked(uuid, &data).await?;
        }

        let c_rev = {
            let containers = self.containers.read();
            containers.snapshot_if_dirty()?.map(|(rev, _)| rev)
        };
        let f_rev = {
            let furnaces = self.furnaces.read();
            furnaces.snapshot_if_dirty().map(|(rev, _)| rev)
        };
        let cur_tick = self.tick_count.load(Ordering::Relaxed);
        let s_rev = {
            let sim = self.world_sim.read();
            sim.snapshot_if_dirty(cur_tick).map(|(rev, _)| rev)
        };
        if c_rev.is_some() || f_rev.is_some() || s_rev.is_some() {
            // Global lock order (matches the tick/play paths, which hold
            // `world` while taking `world_sim`): world -> containers ->
            // furnaces -> world_sim. Taking `world` last here (after the
            // containers/furnaces/world_sim reads) was an AB-BA deadlock
            // against block edits/sim steps during autosave.
            let mut world = self.world.write();
            let containers = self.containers.read();
            let furnaces = self.furnaces.read();
            let sim = self.world_sim.read();
            if c_rev.is_some() || f_rev.is_some() {
                sync_block_entities_to_world(&mut world, &containers, &furnaces, &self.registries);
            }
            if s_rev.is_some() {
                sync_block_ticks_to_world(&mut world, &sim, &self.registries, cur_tick);
            }
        }

        // Clone dirty columns under the world read lock, then drop the
        // guard: the full NBT + zlib encode runs later, off-lock, in a
        // `spawn_blocking` below. The clones are a point-in-time snapshot;
        // `mark_chunks_saved`'s revision guard keeps any chunk mutated in
        // the meantime dirty.
        let (world_dir, dirty_columns) = {
            let world = self.world.read();
            let Some(dir) = world.world_dir().map(std::path::Path::to_path_buf) else {
                return Ok(0);
            };
            (dir, world.snapshot_dirty_chunk_columns())
        };

        if let Some(rev) = c_rev {
            self.containers.write().mark_saved(rev);
            let legacy_containers = world_dir.join("containers.json");
            if legacy_containers.exists() {
                let _ = std::fs::remove_file(legacy_containers);
            }
        }

        let access_snap = {
            let access = self.access.read();
            access.snapshot_if_dirty()
        };
        if let Some((a_rev, access_snap)) = access_snap {
            let adir = world_dir.clone();
            tokio::task::spawn_blocking(move || {
                AccessControl::write_snapshot_atomic(&adir, &access_snap)
            })
            .await
            .map_err(|e| std::io::Error::other(format!("access save task failed: {e}")))??;
            self.access.write().mark_saved(a_rev);
        }

        let _ = self.sync_level_time().await;
        let level_snap = self.level_meta.read().clone();
        let ldir = world_dir.clone();
        tokio::task::spawn_blocking(move || level_snap.write_atomic(&ldir))
            .await
            .map_err(|e| std::io::Error::other(format!("level.dat save task failed: {e}")))??;

        if let Some(rev) = f_rev {
            self.furnaces.write().mark_saved(rev);
            let legacy_furnaces = world_dir.join("furnaces.json");
            if legacy_furnaces.exists() {
                let _ = std::fs::remove_file(legacy_furnaces);
            }
        }

        if let Some(rev) = s_rev {
            self.world_sim.write().mark_saved(rev);
            let legacy_sim = world_dir.join("sim_queue.json");
            if legacy_sim.exists() {
                let _ = std::fs::remove_file(legacy_sim);
            }
        }

        // Plan 7.1: prune the insert-only chunk sets at the save boundary
        // (autosave/manual saves both funnel through here). Entries for
        // chunks no longer in the world cache and holding no live entities
        // are dropped so the sets stay bounded by the working set.
        {
            let loaded = self.world.read().loaded_chunk_coords();
            let live = {
                let mut entities = self.entities.write();
                entities.prune_session_chunks(&loaded);
                entities.live_entity_chunks()
            };
            self.loaded_extra_chunks
                .write()
                .retain(|chunk| loaded.contains(chunk) || live.contains(chunk));
        }

        let (item_snap, mob_snap, loaded_chunk_snap, loot_taken_snap) = {
            let entities = self.entities.read();
            let items: Vec<_> = entities.all_dropped_items().cloned().collect();
            let mobs: Vec<_> = entities.all_mobs().cloned().collect();
            let chunks = entities.session_chunks();
            let taken = entities.loot_taken_sites();
            (items, mobs, chunks, taken)
        };
        let idir = world_dir.clone();
        let regs = Arc::clone(&self.registries);
        tokio::task::spawn_blocking(move || {
            crate::gameplay::entity::write_entities_to_world_mca_with_loot(
                &idir,
                &item_snap,
                &mob_snap,
                &loaded_chunk_snap,
                Some(&loot_taken_snap),
                &regs,
            )
        })
        .await
        .map_err(|e| std::io::Error::other(format!("entities save task failed: {e}")))??;

        if dirty_columns.is_empty() {
            return Ok(0);
        }

        // Encode every snapshotted column off-lock in one blocking task
        // (no world/player guards are held here). An encode failure aborts
        // the whole save before anything is written or marked saved,
        // matching the previous all-under-lock snapshot behaviour.
        let provider = self.registries.provider().clone();
        let dirty: Vec<crate::world::DirtyChunkSnapshot> = tokio::task::spawn_blocking(
            move || -> std::io::Result<Vec<crate::world::DirtyChunkSnapshot>> {
                dirty_columns
                    .iter()
                    .map(|(dim, cx, cz, rev, col)| {
                        Ok((
                            *dim,
                            *cx,
                            *cz,
                            *rev,
                            crate::world::encode_chunk_column_for_storage(
                                col,
                                *cx,
                                *cz,
                                provider.as_ref(),
                            )?,
                        ))
                    })
                    .collect()
            },
        )
        .await
        .map_err(|e| std::io::Error::other(format!("chunk encode task failed: {e}")))??;

        let dir_clone = world_dir.clone();
        let saved_revs = tokio::task::spawn_blocking(
            move || -> std::io::Result<Vec<(crate::world::worldgen::DimensionId, i32, i32, u64)>> {
                // Group by dimension and use the batched region writer:
                // one open/header rewrite and two syncs per region file
                // instead of per chunk.
                type DimEntries = Vec<(i32, i32, u64, Vec<u8>)>;
                let mut by_dim: rustc_hash::FxHashMap<
                    crate::world::worldgen::DimensionId,
                    DimEntries,
                > = rustc_hash::FxHashMap::default();
                for (dim, cx, cz, rev, bytes) in dirty {
                    by_dim.entry(dim).or_default().push((cx, cz, rev, bytes));
                }
                let mut done = Vec::new();
                for (dim, entries) in &by_dim {
                    let dim_dir = crate::world::dimension_dir_for(&dir_clone, *dim);
                    let batch: Vec<(i32, i32, &[u8])> = entries
                        .iter()
                        .map(|(cx, cz, _, bytes)| (*cx, *cz, bytes.as_slice()))
                        .collect();
                    crate::world::anvil::AnvilRegion::write_subdir_chunk_payload_batch(
                        &dim_dir,
                        "region",
                        &batch,
                    )?;
                    done.extend(
                        entries
                            .iter()
                            .map(|(cx, cz, rev, _)| (*dim, *cx, *cz, *rev)),
                    );
                }
                Ok(done)
            },
        )
            .await
            .map_err(|e| std::io::Error::other(format!("chunk save task failed: {e}")))??;

        let count = saved_revs.len();
        self.world.write().mark_chunks_saved(&saved_revs);
        Ok(count)
    }

    /// Returns whether the server trusts forwarded UUIDs from an upstream proxy.
    #[must_use]
    pub const fn trusts_forwarded_identity(&self) -> bool {
        !matches!(self.config.forwarding_mode, ServerForwardingMode::None)
    }

    /// Returns the effective operator permission level (`0` = normal, `1..=4` = op) for a player.
    pub async fn permission_level(&self, username: &str, uuid: Option<Uuid>) -> u8 {
        let key = username.to_ascii_lowercase();
        if self.config.admins.contains(&key) {
            return 4;
        }
        let access = self.access.read();
        access.op_level_for_identity(username, uuid, self.trusts_forwarded_identity())
    }

    /// Returns `true` if `username` is a configured admin or runtime `/op` (`level >= 1`).
    #[cfg_attr(not(test), allow(dead_code))]
    pub async fn is_admin(&self, username: &str) -> bool {
        self.permission_level(username, None).await > 0
    }

    /// Disconnects any online non-op players not on the whitelist when `enforce_whitelist` is enabled.
    pub async fn enforce_whitelist_online(&self) -> usize {
        if !self.config.enforce_whitelist {
            return 0;
        }
        let trusted = self.trusts_forwarded_identity();
        let to_kick: Vec<(i32, OutboundSender)> = {
            let access = self.access.read();
            if !access.whitelist_enabled {
                return 0;
            }
            let players = self.players.read();
            players
                .iter()
                .filter_map(|(&eid, p)| {
                    let key = p.username.to_ascii_lowercase();
                    let is_op = self.config.admins.contains(&key)
                        || access.op_level_for_identity(&p.username, Some(p.uuid), trusted) > 0;
                    if !access.is_allowed_by_whitelist_identity(
                        &p.username,
                        Some(p.uuid),
                        is_op,
                        trusted,
                    ) {
                        Some((eid, p.tx.clone()))
                    } else {
                        None
                    }
                })
                .collect()
        };
        let count = to_kick.len();
        if count > 0 {
            let json_reason = TextComponent::text("You are not white-listed on this server!")
                .to_json()
                .unwrap_or_else(|_| {
                    r#"{"text":"You are not white-listed on this server!"}"#.to_owned()
                });
            let disconnect_bytes = encode_to_bytes(&PlayDisconnect {
                reason: NbtTag::String(json_reason),
            })
            .ok();
            let mut players = self.players.write();
            for (eid, tx) in to_kick {
                players.remove(&eid);
                if let Some(ref pkt) = disconnect_bytes {
                    let _ = tx.try_send(pkt.clone());
                }
                tx.disconnect();
            }
        }
        count
    }
}

/// Handles a single accepted TCP connection to `RadServer`.
pub async fn handle_connection(stream: TcpStream, peer_addr: SocketAddr, state: Arc<ServerState>) {
    handle_connection_with_login_permit(stream, peer_addr, state, None).await;
}

/// [`handle_connection`] with an optional login-limiter permit (plan 7.8).
///
/// The permit is held only until the play session registers (login
/// path drops it after registration; status path drops it when the
/// status exchange finishes) instead of for the whole connection.
pub async fn handle_connection_with_login_permit(
    mut stream: TcpStream,
    peer_addr: SocketAddr,
    state: Arc<ServerState>,
    login_permit: Option<tokio::sync::OwnedSemaphorePermit>,
) {
    let _ = stream.set_nodelay(true);
    let mut read_buf = BytesMut::with_capacity(4096);
    // The host field carries forwarding data only for the legacy-style
    // forwarding modes, where it may legally grow to 32 767 UTF-16 units.
    let forwarded_host = matches!(
        state.config.forwarding_mode,
        ServerForwardingMode::Legacy | ServerForwardingMode::BungeeGuard
    );
    let handshake_limits = if forwarded_host {
        FrameLimits::handshake_forwarded()
    } else {
        FrameLimits::handshake()
    };
    let host_limit = if forwarded_host {
        Handshake::MAX_FORWARDED_ADDRESS_LEN
    } else {
        Handshake::MAX_ADDRESS_LEN
    };

    let (hs, intent) = match timeout(
        Duration::from_secs(5),
        read_handshake_packet(&mut stream, &mut read_buf, handshake_limits, host_limit),
    )
    .await
    {
        Ok(Some(hs)) => hs,
        _ => return,
    };

    // Transfer intent (1.20.5+) is preserved instead of being collapsed to
    // a plain login. A receiver only accepts it when it is trusted: behind a
    // forwarding proxy, or a loopback peer for local server-to-server
    // transfers. A dedicated `accept_transfers` config flag is the planned
    // explicit switch.
    if intent == HandshakeIntent::Transfer && !transfer_login_allowed(&state.config, peer_addr) {
        warn!(%peer_addr, "rejected transfer login (transfers not accepted)");
        if let Ok(dc) = LoginDisconnect::from_text(&TextComponent::text(
            "Transfer is not enabled on this server.",
        )) {
            let _ = send_packet(&mut stream, &dc).await;
        }
        return;
    }

    match intent.connection_state() {
        ConnectionState::Status => handle_status(&mut stream, &mut read_buf, &state).await,
        ConnectionState::Login => {
            handle_login_and_play(stream, read_buf, peer_addr, &hs, state, login_permit).await;
        }
        ConnectionState::Handshaking | ConnectionState::Configuration | ConnectionState::Play => {}
    }
}

/// Whether a transfer-intent login is accepted from `peer_addr`.
///
/// Transfers are accepted from a forwarding proxy (it has authenticated the
/// player) or from a loopback peer (co-located server transfer). Everything
/// else is refused until an explicit acceptance flag exists in `ServerConfig`.
fn transfer_login_allowed(cfg: &ServerConfig, peer_addr: SocketAddr) -> bool {
    if !matches!(cfg.forwarding_mode, ServerForwardingMode::None) {
        return true;
    }
    let ip = match peer_addr.ip() {
        std::net::IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map_or(peer_addr.ip(), std::net::IpAddr::V4),
        v4 => v4,
    };
    cfg.allow_direct_lan && ip.is_loopback()
}

async fn handle_status(stream: &mut TcpStream, read_buf: &mut BytesMut, state: &ServerState) {
    if !state.config.enable_status {
        return;
    }
    let status_limits = FrameLimits::status_serverbound();
    if timeout(
        Duration::from_secs(5),
        read_typed_packet::<StatusRequest>(stream, read_buf, status_limits),
    )
    .await
    .ok()
    .flatten()
    .is_none()
    {
        return;
    }

    let online = if state.config.hide_online_players {
        0
    } else {
        state.players.read().len()
    };
    let mut payload_obj = json!({
        "version": {
            "name": state.version_package.game_version(),
            "protocol": state.version_package.protocol_version()
        },
        "players": { "max": state.config.max_players, "online": online },
        "description": { "text": state.config.motd },
    });
    if let Some(ref fav) = state.config.favicon {
        payload_obj["favicon"] = json!(fav);
    }
    let payload = payload_obj.to_string();

    if send_packet(stream, &StatusResponse { json: payload })
        .await
        .is_err()
    {
        return;
    }

    if let Ok(Some(ping)) = timeout(
        Duration::from_secs(5),
        read_typed_packet::<PingRequest>(stream, read_buf, status_limits),
    )
    .await
    {
        let _ = send_packet(
            stream,
            &PongResponse {
                timestamp: ping.timestamp,
            },
        )
        .await;
    }
}

pub(super) fn send_chat_to(tx: &OutboundSender, text: String) {
    if let Ok(bytes) = encode_to_bytes(&SystemChatMessage {
        content: NbtTag::String(text),
        overlay: false,
    }) {
        let _ = tx.try_send(bytes);
    }
}

fn translated_text(key: &str, argument: NbtTag, color: &str) -> NbtTag {
    NbtTag::Compound(std::collections::BTreeMap::from([
        ("translate".into(), NbtTag::String(key.into())),
        ("with".into(), NbtTag::List(vec![argument])),
        ("color".into(), NbtTag::String(color.into())),
    ]))
}

fn gamemode_notice(mode: u8) -> Option<NbtTag> {
    let key = match mode {
        0 => "gameMode.survival",
        1 => "gameMode.creative",
        2 => "gameMode.adventure",
        3 => "gameMode.spectator",
        _ => return None,
    };
    let name = NbtTag::Compound(std::collections::BTreeMap::from([(
        "translate".into(),
        NbtTag::String(key.into()),
    )]));
    Some(translated_text("gameMode.changed", name, "gray"))
}

/// Sends a single outstanding `KeepAliveClientbound` per idle player and disconnects timed-out peers.
pub(super) async fn step_keep_alive(state: &ServerState, ka_seq: i64, timeout: Duration) {
    let now = Instant::now();
    let Ok(bytes) = encode_to_bytes(&KeepAliveClientbound { id: ka_seq }) else {
        return;
    };
    let mut players = state.players.write();
    let mut timed_out = Vec::new();
    for (&eid, p) in players.iter_mut() {
        if let Some((_, sent_at)) = p.pending_keep_alive {
            if now.duration_since(sent_at) > timeout {
                timed_out.push(eid);
            }
            continue;
        }
        p.pending_keep_alive = Some((ka_seq, now));
        let _ = p.tx.try_send(bytes.clone());
    }
    for eid in timed_out {
        if let Some(p) = players.get(&eid) {
            info!(
                entity_id = eid,
                username = %p.username,
                reason = "keep_alive_timeout",
                "disconnecting timed-out player"
            );
            // Only drop the transport: the play loop owns removal and
            // playerdata saving on disconnect, so removing here would
            // lose all progress since the last autosave.
            p.tx.disconnect();
        }
    }
    // Reap zombie sessions: transport cancelled long ago but the play
    // loop never ran its cleanup (panic/abort). Without this they would
    // hold a player slot and block re-login with the same UUID forever.
    // In-memory state is already unreachable on that path, so removal
    // (without a save) only frees the slot.
    let zombie_ids: Vec<(i32, Uuid)> = players
        .iter()
        .filter(|(_, p)| {
            p.tx.is_cancelled()
                && p.idle_secs(epoch_secs_now()) > (timeout + Duration::from_secs(120)).as_secs()
        })
        .map(|(&eid, p)| (eid, p.uuid))
        .collect();
    for (eid, uuid) in zombie_ids {
        players.remove(&eid);
        drop(players);
        state.player_dimensions.write().remove(&uuid);
        state.player_stats.write().remove(&uuid);
        warn!(
            entity_id = eid,
            %uuid,
            "reaped zombie session whose play loop exited without cleanup"
        );
        players = state.players.write();
    }
}

/// Disconnects players whose `last_activity` exceeds `timeout`.
pub(super) async fn step_idle_timeouts(state: &ServerState, timeout: Duration) {
    let now_epoch = epoch_secs_now();
    let players = state.players.read();
    let timed_out: Vec<i32> = players
        .iter()
        .filter(|(_, p)| p.idle_secs(now_epoch) >= timeout.as_secs())
        .map(|(&eid, _)| eid)
        .collect();
    if timed_out.is_empty() {
        return;
    }
    let json_reason = TextComponent::text("You have been idle for too long!")
        .to_json()
        .unwrap_or_else(|_| r#"{"text":"You have been idle for too long!"}"#.to_owned());
    let disconnect_bytes = encode_to_bytes(&PlayDisconnect {
        reason: NbtTag::String(json_reason),
    })
    .ok();
    for eid in timed_out {
        if let Some(p) = players.get(&eid) {
            info!(
                entity_id = eid,
                username = %p.username,
                reason = "idle_timeout",
                "disconnecting idle player"
            );
            if let Some(ref pkt) = disconnect_bytes {
                let _ = p.tx.try_send(pkt.clone());
            }
            // Removal + playerdata save happen in the play-loop cleanup.
            p.tx.disconnect();
        }
    }
}

/// Returns the block position adjacent to `pos` on `face` (`0..=5`), or
/// `None` for an invalid face so callers drop the interaction (plan 6.2)
/// instead of silently targeting `pos` itself.
pub(super) fn offset_block_pos(pos: BlockPos, face: i32) -> Option<BlockPos> {
    match face {
        0 => Some(BlockPos::new(pos.x, pos.y - 1, pos.z)),
        1 => Some(BlockPos::new(pos.x, pos.y + 1, pos.z)),
        2 => Some(BlockPos::new(pos.x, pos.y, pos.z - 1)),
        3 => Some(BlockPos::new(pos.x, pos.y, pos.z + 1)),
        4 => Some(BlockPos::new(pos.x - 1, pos.y, pos.z)),
        5 => Some(BlockPos::new(pos.x + 1, pos.y, pos.z)),
        _ => None,
    }
}

pub(super) fn deg_to_angle(deg: f32) -> i8 {
    ((deg.rem_euclid(360.0) / 360.0) * 256.0).round() as i32 as i8
}

pub(super) fn write_bungee_utf(buf: &mut BytesMut, s: &str) {
    let bytes = s.as_bytes();
    let len = u16::try_from(bytes.len()).unwrap_or(u16::MAX);
    buf.put_u16(len);
    buf.put_slice(&bytes[..usize::from(len)]);
}

/// Encodes one packet as an *uncompressed* framed `Bytes` for the
/// per-connection outbound queue.
///
/// Queue invariant (plan 8.9): every queued `Bytes` — single packets from
/// here, multi-packet batches built with `encode_packet`, and DLL
/// `emit_packet` payloads — is a concatenation of uncompressed frames.
/// Compression is applied per connection by the play writer task
/// ([`reframe_bytes_with_compression`]) using the server-wide threshold,
/// so one shared broadcast `Bytes` stays valid for every recipient.
pub(super) fn encode_to_bytes<P: Packet>(pkt: &P) -> rad_core::error::Result<Bytes> {
    let mut out = BytesMut::new();
    encode_packet(pkt, &mut out)?;
    Ok(out.freeze())
}

/// Reframes a queued concatenation of uncompressed frames (see
/// [`encode_to_bytes`]) for the wire under `threshold`, compressing each
/// packet whose uncompressed size reaches it. `None` (compression
/// disabled) returns the input unchanged. Returns `None` when the input
/// is not a well-formed sequence of frames — an internal producer bug,
/// since every producer emits `encode_packet` frames; the writer task
/// disconnects the session rather than sending corrupt bytes.
pub(super) fn reframe_bytes_with_compression(
    bytes: &Bytes,
    threshold: Option<usize>,
) -> Option<Bytes> {
    let Some(threshold) = threshold else {
        return Some(bytes.clone());
    };
    if bytes.is_empty() {
        return Some(bytes.clone());
    }
    let mut out = BytesMut::with_capacity(bytes.len());
    let mut rest = &bytes[..];
    while !rest.is_empty() {
        let mut peek = rest;
        let frame_len = VarInt::decode(&mut peek).ok()?.0;
        if frame_len <= 0 || frame_len as usize > peek.len() {
            return None;
        }
        let body = &peek[..frame_len as usize];
        let mut id_slice = body;
        let id = VarInt::decode(&mut id_slice).ok()?;
        encode_frame_with_compression(id.0, id_slice, &mut out, Some(threshold)).ok()?;
        rest = &peek[frame_len as usize..];
    }
    Some(out.freeze())
}

pub(super) async fn send_packet<P: Packet>(stream: &mut TcpStream, pkt: &P) -> std::io::Result<()> {
    send_packet_with_compression(stream, pkt, None).await
}

/// Sends one packet with compressed framing when `compression` is active
/// (after `SetCompression` has been sent on this connection).
pub(super) async fn send_packet_with_compression<P: Packet>(
    stream: &mut TcpStream,
    pkt: &P,
    compression: Option<CompressionConfig>,
) -> std::io::Result<()> {
    let mut out = BytesMut::new();
    encode_packet_with_compression(pkt, &mut out, compression.map(|c| c.threshold))
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
    stream.write_all(&out).await
}

pub(super) async fn read_raw_frame<R: AsyncReadExt + Unpin>(
    stream: &mut R,
    buf: &mut BytesMut,
    limits: impl Into<FrameLimits>,
) -> Option<rad_core::codec::RawPacket> {
    read_raw_frame_with_compression(stream, buf, limits, None).await
}

/// Reads one frame, decompressing when `compression` is active (after
/// `SetCompression` has been sent on this connection, the peer compresses
/// its packets with the same server-wide threshold).
///
/// `limits` are the per-state wire/decompressed caps: the length prefix is
/// validated (at most three bytes, positive, within the state cap) before the
/// body is buffered.
pub(super) async fn read_raw_frame_with_compression<R: AsyncReadExt + Unpin>(
    stream: &mut R,
    buf: &mut BytesMut,
    limits: impl Into<FrameLimits>,
    compression: Option<CompressionConfig>,
) -> Option<rad_core::codec::RawPacket> {
    let limits = limits.into();
    let max_buf = limits
        .max_frame
        .saturating_add(rad_core::packet::limits::MAX_FRAME_LENGTH_PREFIX_BYTES);
    loop {
        // Reject an over-long or over-limit prefix from the bytes already
        // buffered, before waiting for (or allocating) the frame body.
        if buf.len() >= rad_core::packet::limits::MAX_FRAME_LENGTH_PREFIX_BYTES
            && limits.check_prefix(buf).is_err()
        {
            return None;
        }
        match decode_frame_with_compression(buf, limits.max_frame, compression) {
            Ok(Some(frame)) => return Some(frame),
            Ok(None) => {}
            Err(_) => return None,
        }
        if buf.len() >= max_buf {
            return None;
        }
        match stream.read_buf(buf).await {
            Ok(0) | Err(_) => return None,
            Ok(_) => {}
        }
    }
}

pub(super) async fn read_typed_packet<P: Packet>(
    stream: &mut TcpStream,
    buf: &mut BytesMut,
    limits: impl Into<FrameLimits>,
) -> Option<P> {
    let frame = read_raw_frame(stream, buf, limits).await?;
    frame.decode_as::<P>().ok()
}

/// Reads and decodes the first `Handshake` frame, preserving the transfer
/// intent and applying the explicit host length limit.
pub(super) async fn read_handshake_packet<R: AsyncReadExt + Unpin>(
    stream: &mut R,
    buf: &mut BytesMut,
    limits: FrameLimits,
    host_limit: usize,
) -> Option<(Handshake, HandshakeIntent)> {
    let frame = read_raw_frame_with_compression(stream, buf, limits, None).await?;
    if frame.id != Handshake::ID {
        return None;
    }
    let mut payload = frame.payload;
    Handshake::decode_body_with_intent(&mut payload, host_limit).ok()
}

fn nbt_item_count(tag: &NbtTag) -> i32 {
    match tag {
        NbtTag::Int(v) => *v,
        NbtTag::Byte(v) => i32::from(*v),
        NbtTag::Short(v) => i32::from(*v),
        _ => 0,
    }
}

fn nbt_short_u16(tag: Option<&NbtTag>) -> u16 {
    match tag {
        Some(NbtTag::Short(v)) => (*v).max(0) as u16,
        Some(NbtTag::Int(v)) => (*v).clamp(0, i32::from(u16::MAX)) as u16,
        _ => 0,
    }
}

pub(crate) fn encode_item_components_nbt(
    comp: &rad_core::packet::play::ItemComponentPatch,
) -> Option<NbtTag> {
    if comp.is_empty() {
        return None;
    }
    let mut map = std::collections::BTreeMap::new();
    if let Some(ref name) = comp.custom_name {
        map.insert(
            "minecraft:custom_name".to_owned(),
            NbtTag::String(name.clone()),
        );
    }
    if let Some(dmg) = comp.damage {
        map.insert("minecraft:damage".to_owned(), NbtTag::Int(dmg));
    }
    if let Some(max_dmg) = comp.max_damage {
        map.insert("minecraft:max_damage".to_owned(), NbtTag::Int(max_dmg));
    }
    if let Some(cost) = comp.repair_cost {
        map.insert("minecraft:repair_cost".to_owned(), NbtTag::Int(cost));
    }
    if comp.unbreakable {
        map.insert(
            "minecraft:unbreakable".to_owned(),
            NbtTag::Compound(std::collections::BTreeMap::new()),
        );
    }
    if !comp.removed.is_empty() {
        map.insert(
            "rad_removed".to_owned(),
            NbtTag::List(comp.removed.iter().map(|id| NbtTag::Int(*id)).collect()),
        );
    }
    Some(NbtTag::Compound(map))
}

pub(crate) fn decode_item_components_nbt(
    item_map: &std::collections::BTreeMap<String, NbtTag>,
) -> rad_core::packet::play::ItemComponentPatch {
    if let Some(NbtTag::Compound(comp_map)) = item_map.get("components") {
        let mut patch = rad_core::packet::play::ItemComponentPatch::default();
        if let Some(NbtTag::String(name)) = comp_map.get("minecraft:custom_name") {
            patch.custom_name = Some(name.clone());
        }
        if let Some(NbtTag::Int(dmg)) = comp_map.get("minecraft:damage") {
            patch.damage = Some(*dmg);
        }
        if let Some(NbtTag::Int(max_dmg)) = comp_map.get("minecraft:max_damage") {
            patch.max_damage = Some(*max_dmg);
        }
        if let Some(NbtTag::Int(cost)) = comp_map.get("minecraft:repair_cost") {
            patch.repair_cost = Some(*cost);
        }
        if comp_map.contains_key("minecraft:unbreakable") {
            patch.unbreakable = true;
        }
        if let Some(NbtTag::List(removed)) = comp_map.get("rad_removed") {
            for tag in removed {
                if let NbtTag::Int(id) = tag {
                    patch.removed.push(*id);
                }
            }
        }
        return patch;
    }
    match item_map.get("rad_components") {
        Some(NbtTag::String(raw)) => serde_json::from_str(raw).unwrap_or_default(),
        _ => Default::default(),
    }
}

fn encode_nbt_slot_item(
    slot_idx: u8,
    item_id: i32,
    count: i32,
    components: Option<&rad_core::packet::play::ItemComponentPatch>,
    regs: &Version26_3Registries,
) -> Option<NbtTag> {
    if count <= 0 || item_id <= 0 {
        return None;
    }
    let name = regs.item_name_by_id(item_id)?;
    let mut item = std::collections::BTreeMap::new();
    item.insert("Slot".to_string(), NbtTag::Byte(slot_idx as i8));
    item.insert("id".to_string(), NbtTag::String(name.to_string()));
    item.insert("count".to_string(), NbtTag::Int(count.clamp(1, 64)));
    if let Some(comp) = components
        && let Some(comp_tag) = encode_item_components_nbt(comp)
    {
        item.insert("components".to_string(), comp_tag);
    }
    Some(NbtTag::Compound(item))
}

#[cfg(test)]
fn load_block_entities_into_stores(
    world_dir: &std::path::Path,
    regs: &Version26_3Registries,
    containers: &mut crate::world::containers::ContainerStore,
    furnaces: &mut crate::world::sim::FurnaceStore,
) {
    let loaded = crate::world::WorldState::load_all_block_entities_from_mca(
        world_dir,
        regs.provider().as_ref(),
    );
    apply_block_entities_to_stores(loaded, regs, containers, furnaces);
}

fn apply_block_entities_to_stores(
    loaded: Vec<(
        crate::world::worldgen::DimensionId,
        std::collections::BTreeMap<String, NbtTag>,
    )>,
    regs: &Version26_3Registries,
    containers: &mut crate::world::containers::ContainerStore,
    furnaces: &mut crate::world::sim::FurnaceStore,
) {
    for (dim, map) in loaded {
        let Some(NbtTag::String(id)) = map.get("id") else {
            continue;
        };
        let (Some(NbtTag::Int(x)), Some(NbtTag::Int(y)), Some(NbtTag::Int(z))) =
            (map.get("x"), map.get("y"), map.get("z"))
        else {
            continue;
        };
        if id == "minecraft:chest" {
            let mut slots = vec![
                rad_core::packet::play::SimpleSlot::default();
                crate::world::containers::CHEST_SLOTS
            ];
            let mut comps = vec![
                rad_core::packet::play::ItemComponentPatch::default();
                crate::world::containers::CHEST_SLOTS
            ];
            if let Some(NbtTag::List(items)) = map.get("Items") {
                for entry in items {
                    let NbtTag::Compound(item) = entry else {
                        continue;
                    };
                    let Some(NbtTag::Byte(slot_byte)) = item.get("Slot") else {
                        continue;
                    };
                    let Ok(slot_idx) = usize::try_from(*slot_byte) else {
                        continue;
                    };
                    if slot_idx >= crate::world::containers::CHEST_SLOTS {
                        continue;
                    }
                    let Some(NbtTag::String(item_name)) = item.get("id") else {
                        continue;
                    };
                    let Some(item_id) = regs.item_by_name(item_name) else {
                        continue;
                    };
                    let count = item.get("count").map_or(0, nbt_item_count).clamp(0, 64);
                    if count > 0 {
                        slots[slot_idx] = rad_core::packet::play::SimpleSlot { count, item_id };
                        comps[slot_idx] = decode_item_components_nbt(item);
                    }
                }
            }
            containers.set_chest_slots_in(dim, *x, *y, *z, slots, comps);
        } else if id == "minecraft:furnace" {
            let mut furnace = crate::world::sim::FurnaceEntity {
                burn_time: nbt_short_u16(map.get("BurnTime")),
                cook_progress: nbt_short_u16(map.get("CookTime")),
                ..Default::default()
            };
            if let Some(NbtTag::List(items)) = map.get("Items") {
                for entry in items {
                    let NbtTag::Compound(item) = entry else {
                        continue;
                    };
                    let Some(NbtTag::Byte(slot_byte)) = item.get("Slot") else {
                        continue;
                    };
                    let Some(NbtTag::String(item_name)) = item.get("id") else {
                        continue;
                    };
                    let Some(item_id) = regs.item_by_name(item_name) else {
                        continue;
                    };
                    let count = item.get("count").map_or(0, nbt_item_count).clamp(0, 64);
                    if count <= 0 {
                        continue;
                    }
                    match *slot_byte {
                        0 => {
                            furnace.input_item = item_id;
                            furnace.input_count = count;
                        }
                        1 => {
                            furnace.fuel_item = item_id;
                            furnace.fuel_count = count;
                        }
                        2 => {
                            furnace.output_item = item_id;
                            furnace.output_count = count;
                        }
                        _ => {}
                    }
                }
            }
            furnaces.insert_in(dim, *x, *y, *z, furnace);
        }
    }
}

fn sync_block_entities_to_world(
    world: &mut crate::world::WorldState,
    containers: &crate::world::containers::ContainerStore,
    furnaces: &crate::world::sim::FurnaceStore,
    regs: &Version26_3Registries,
) {
    let mut by_chunk: FxHashMap<
        (crate::world::worldgen::DimensionId, i32, i32),
        Vec<std::collections::BTreeMap<String, NbtTag>>,
    > = FxHashMap::default();

    for (dim, x, y, z, slots, comps) in containers.all_chests() {
        let mut be = std::collections::BTreeMap::new();
        be.insert(
            "id".to_string(),
            NbtTag::String("minecraft:chest".to_string()),
        );
        be.insert("x".to_string(), NbtTag::Int(x));
        be.insert("y".to_string(), NbtTag::Int(y));
        be.insert("z".to_string(), NbtTag::Int(z));
        let mut items = Vec::new();
        for (i, slot) in slots.iter().enumerate() {
            if let Ok(idx) = u8::try_from(i)
                && let Some(tag) =
                    encode_nbt_slot_item(idx, slot.item_id, slot.count, comps.get(i), regs)
            {
                items.push(tag);
            }
        }
        be.insert("Items".to_string(), NbtTag::List(items));
        by_chunk
            .entry((dim, x.div_euclid(16), z.div_euclid(16)))
            .or_default()
            .push(be);
    }

    for (dim, x, y, z, f) in furnaces.all_furnaces() {
        let mut be = std::collections::BTreeMap::new();
        be.insert(
            "id".to_string(),
            NbtTag::String("minecraft:furnace".to_string()),
        );
        be.insert("x".to_string(), NbtTag::Int(x));
        be.insert("y".to_string(), NbtTag::Int(y));
        be.insert("z".to_string(), NbtTag::Int(z));
        be.insert("BurnTime".to_string(), NbtTag::Short(f.burn_time as i16));
        be.insert(
            "CookTime".to_string(),
            NbtTag::Short(f.cook_progress as i16),
        );
        be.insert("CookTimeTotal".to_string(), NbtTag::Short(200));
        let mut items = Vec::new();
        if let Some(tag) = encode_nbt_slot_item(0, f.input_item, f.input_count, None, regs) {
            items.push(tag);
        }
        if let Some(tag) = encode_nbt_slot_item(1, f.fuel_item, f.fuel_count, None, regs) {
            items.push(tag);
        }
        if let Some(tag) = encode_nbt_slot_item(2, f.output_item, f.output_count, None, regs) {
            items.push(tag);
        }
        be.insert("Items".to_string(), NbtTag::List(items));
        by_chunk
            .entry((dim, x.div_euclid(16), z.div_euclid(16)))
            .or_default()
            .push(be);
    }

    for ((dim, cx, cz), block_entities) in by_chunk {
        world.set_chunk_block_entities(dim, cx, cz, block_entities);
    }
}

#[cfg(test)]
fn load_block_ticks_into_sim(
    world_dir: &std::path::Path,
    regs: &Version26_3Registries,
    sim: &mut crate::world::sim::WorldSim,
) {
    let loaded = crate::world::WorldState::load_all_block_ticks_from_mca(
        world_dir,
        regs.provider().as_ref(),
    );
    apply_block_ticks_to_sim(loaded, sim);
}

fn apply_block_ticks_to_sim(
    loaded: Vec<(
        crate::world::worldgen::DimensionId,
        std::collections::BTreeMap<String, NbtTag>,
    )>,
    sim: &mut crate::world::sim::WorldSim,
) {
    // Full Vanilla tick-type mapping lives in `WorldSim`; unmapped types are
    // quarantined (counted + named) instead of silently dropped.
    sim.clear_loaded_tick_import_stats();
    for (dim, map) in loaded {
        let _ = sim.schedule_loaded_vanilla_tick(dim, &map);
    }
    let stats = sim.loaded_tick_import_stats();
    if stats.quarantined > 0 || stats.malformed > 0 || stats.queue_full > 0 {
        tracing::warn!(
            scheduled = stats.scheduled,
            quarantined = stats.quarantined,
            malformed = stats.malformed,
            queue_full = stats.queue_full,
            names = ?stats.quarantined_names,
            "block_ticks import: some loaded ticks were not scheduled"
        );
    }
}

fn sync_block_ticks_to_world(
    world: &mut crate::world::WorldState,
    sim: &crate::world::sim::WorldSim,
    regs: &Version26_3Registries,
    cur_tick: u64,
) {
    let mut by_chunk: FxHashMap<
        (crate::world::worldgen::DimensionId, i32, i32),
        Vec<std::collections::BTreeMap<String, NbtTag>>,
    > = FxHashMap::default();
    for (dim, x, y, z, delay, action) in sim.all_pending_ticks(cur_tick) {
        let state_id = world.get_block_in(dim, x, y, z);
        let block_name = regs
            .block_by_state(state_id)
            .map_or_else(|| "minecraft:air".to_owned(), |b| b.name);
        let mut tick = std::collections::BTreeMap::new();
        tick.insert("i".to_owned(), NbtTag::String(block_name));
        tick.insert("p".to_owned(), NbtTag::Int(0));
        tick.insert(
            "t".to_owned(),
            NbtTag::Int(delay.clamp(1, i32::MAX as u64) as i32),
        );
        tick.insert("x".to_owned(), NbtTag::Int(x));
        tick.insert("y".to_owned(), NbtTag::Int(y));
        tick.insert("z".to_owned(), NbtTag::Int(z));
        tick.insert("rad_action".to_owned(), NbtTag::String(action.encode_tag()));
        by_chunk
            .entry((dim, x.div_euclid(16), z.div_euclid(16)))
            .or_default()
            .push(tick);
    }
    for ((dim, cx, cz), block_ticks) in by_chunk {
        world.set_chunk_block_ticks(dim, cx, cz, block_ticks);
    }
}

#[cfg(test)]
mod playerdata_nbt_tests {
    use super::*;

    #[test]
    fn capped_playerdata_reads_reject_oversized_and_missing_files() {
        let dir = std::env::temp_dir().join(format!(
            "rad_capped_read_test_{}_{}",
            std::process::id(),
            epoch_secs_now()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("probe.json");

        std::fs::write(&path, b"12345678").expect("write at-cap file");
        assert_eq!(
            read_capped_string(&path, 8).as_deref(),
            Some("12345678"),
            "a file exactly at the cap is accepted"
        );
        assert_eq!(
            read_capped_string(&path, 4),
            None,
            "a file over the cap is rejected before reading"
        );
        assert_eq!(
            read_capped_file(&path, 4),
            None,
            "the byte reader applies the same cap"
        );
        assert_eq!(
            read_capped_string(&dir.join("missing.json"), 8),
            None,
            "missing files fail closed like the former fs::read errors"
        );
        // The production cap is the documented 16 MiB playerdata bound.
        assert_eq!(MAX_PLAYERDATA_FILE_BYTES, 16 * 1024 * 1024);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recipe_arc_assignment_is_shared_not_deep_cloned() {
        // Plan 8.16: ServerState.recipes and PlayerInventory.custom_recipes
        // are Arc<Vec<_>>; cloning hands out the same allocation.
        let recipes: Arc<Vec<crate::gameplay::inventory::DataPackRecipe>> = Arc::new(vec![{
            crate::gameplay::inventory::DataPackRecipe {
                id: "radbyte:test".into(),
                ingredients: [1, 0, 0, 0, 0, 0, 0, 0, 0],
                result_item_id: 5,
                result_count: 1,
            }
        }]);
        let shared = Arc::clone(&recipes);
        assert!(Arc::ptr_eq(&recipes, &shared));
        assert_eq!(shared.len(), 1);
    }

    #[test]
    fn playerdata_nbt_roundtrip_preserves_state_and_inventory() {
        let provider: Arc<dyn rad_core::registry_provider::RegistryProvider> =
            Arc::new(crate::registries::synthetic_26_3_test_provider());
        let regs = crate::registries::Version26_3Registries::from_provider(provider, true)
            .expect("synthetic registries");
        let item_id = regs.item_by_name("minecraft:cobblestone").unwrap_or(1);

        let mut inv =
            vec![SavedSlot::default(); crate::gameplay::inventory::PLAYER_INVENTORY_SLOTS];
        inv[36] = SavedSlot {
            count: 16,
            item_id,
            components: Default::default(),
        };

        let original = SavedPlayerData {
            x: 12.5,
            y: 65.0,
            z: -3.25,
            yaw: 90.0,
            pitch: -15.0,
            hp: 18.5,
            food: 17,
            saturation: 4.5,
            xp_level: 7,
            xp_progress: 0.25,
            total_xp: 98,
            game_mode: 1,
            inventory: inv,
            selected_hotbar: 2,
            dimension: crate::world::worldgen::DimensionId::Nether,
            stats: PlayerStats {
                blocks_broken: 42,
                blocks_placed: 7,
                mobs_killed: 3,
            },
            ..Default::default()
        };

        let nbt = original.to_nbt(&regs);
        let decoded = SavedPlayerData::from_nbt(&nbt, &regs).expect("decode nbt");
        assert!((decoded.x - original.x).abs() < f64::EPSILON);
        assert!((decoded.y - original.y).abs() < f64::EPSILON);
        assert!((decoded.z - original.z).abs() < f64::EPSILON);
        assert_eq!(decoded.game_mode, 1);
        assert_eq!(decoded.selected_hotbar, 2);
        assert_eq!(
            decoded.dimension,
            crate::world::worldgen::DimensionId::Nether
        );
        assert_eq!(decoded.inventory[36].count, 16);
        assert_eq!(decoded.inventory[36].item_id, item_id);
        assert_eq!(decoded.stats.blocks_broken, 42);
        assert_eq!(decoded.xp_level, 7);
        assert!((decoded.xp_progress - 0.25).abs() < 1e-6);
        assert_eq!(decoded.total_xp, 98);
    }

    #[test]
    fn block_entities_mca_roundtrip_preserves_chests_and_furnaces() {
        let provider: Arc<dyn rad_core::registry_provider::RegistryProvider> =
            Arc::new(crate::registries::synthetic_26_3_test_provider());
        let regs = crate::registries::Version26_3Registries::from_provider(provider.clone(), true)
            .expect("synthetic registries");
        let item_id = regs.item_by_name("minecraft:cobblestone").unwrap_or(1);

        let dir = std::env::temp_dir().join(format!(
            "rad_block_entities_mca_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp world dir");

        let mut world = crate::world::WorldState::new_with_registries(
            Some(dir.clone()),
            Arc::new(regs.clone()),
        );
        let mut containers = crate::world::containers::ContainerStore::default();
        let mut slots = vec![
            rad_core::packet::play::SimpleSlot::default();
            crate::world::containers::CHEST_SLOTS
        ];
        slots[3] = rad_core::packet::play::SimpleSlot { count: 12, item_id };
        let comps = vec![
            rad_core::packet::play::ItemComponentPatch::default();
            crate::world::containers::CHEST_SLOTS
        ];
        containers.set_chest_slots_in(
            crate::world::worldgen::DimensionId::Overworld,
            5,
            64,
            7,
            slots,
            comps,
        );

        let mut furnaces = crate::world::sim::FurnaceStore::default();
        furnaces.insert_in(
            crate::world::worldgen::DimensionId::Overworld,
            6,
            64,
            7,
            crate::world::sim::FurnaceEntity {
                kind: crate::world::sim::FurnaceKind::Furnace,
                input_item: item_id,
                input_count: 8,
                fuel_item: item_id,
                fuel_count: 2,
                output_item: item_id,
                output_count: 1,
                burn_time: 150,
                cook_progress: 45,
            },
        );

        world.set_block(5, 64, 7, 1);
        sync_block_entities_to_world(&mut world, &containers, &furnaces, &regs);
        world.save_dirty_chunks().expect("save dirty chunks");

        let mut loaded_containers = crate::world::containers::ContainerStore::default();
        let mut loaded_furnaces = crate::world::sim::FurnaceStore::default();
        load_block_entities_into_stores(&dir, &regs, &mut loaded_containers, &mut loaded_furnaces);

        let chests = loaded_containers.all_chests();
        assert_eq!(chests.len(), 1);
        assert_eq!(chests[0].0, crate::world::worldgen::DimensionId::Overworld);
        assert_eq!((chests[0].1, chests[0].2, chests[0].3), (5, 64, 7));
        assert_eq!(chests[0].4[3].count, 12);
        assert_eq!(chests[0].4[3].item_id, item_id);

        let f_list = loaded_furnaces.all_furnaces();
        assert_eq!(f_list.len(), 1);
        assert_eq!((f_list[0].1, f_list[0].2, f_list[0].3), (6, 64, 7));
        assert_eq!(f_list[0].4.burn_time, 150);
        assert_eq!(f_list[0].4.cook_progress, 45);
        assert_eq!(f_list[0].4.input_count, 8);
        assert_eq!(f_list[0].4.fuel_count, 2);
        assert_eq!(f_list[0].4.output_count, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn block_ticks_mca_roundtrip_preserves_sim_queue() {
        let provider: Arc<dyn rad_core::registry_provider::RegistryProvider> =
            Arc::new(crate::registries::synthetic_26_3_test_provider());
        let regs = crate::registries::Version26_3Registries::from_provider(provider, true)
            .expect("synthetic registries");

        let dir =
            std::env::temp_dir().join(format!("rad_block_ticks_mca_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp world dir");

        let mut world = crate::world::WorldState::new_with_registries(
            Some(dir.clone()),
            Arc::new(regs.clone()),
        );
        world.set_block(4, 65, 8, 1);

        let mut sim = crate::world::sim::WorldSim::default();
        sim.schedule_loaded_tick(
            crate::world::worldgen::DimensionId::Overworld,
            4,
            65,
            8,
            12,
            crate::world::sim::SimAction::FluidSpread { depth: 2 },
        );

        sync_block_ticks_to_world(&mut world, &sim, &regs, 0);
        world.save_dirty_chunks().expect("save dirty chunks");

        let mut reloaded_sim = crate::world::sim::WorldSim::default();
        load_block_ticks_into_sim(&dir, &regs, &mut reloaded_sim);
        let ticks = reloaded_sim.all_pending_ticks(0);
        assert_eq!(ticks.len(), 1);
        assert_eq!(
            ticks[0],
            (
                crate::world::worldgen::DimensionId::Overworld,
                4,
                65,
                8,
                12,
                crate::world::sim::SimAction::FluidSpread { depth: 2 }
            )
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod compression_tests {
    use super::*;
    use rad_core::codec::CompressionConfig;
    use rad_core::packet::status::StatusResponse;

    /// A queued batch is a concatenation of uncompressed frames; the
    /// writer reframe must reproduce the same packets under compressed
    /// framing (small packet below threshold via Data Length == 0,
    /// large packet actually zlib-compressed), and decoding with the
    /// matching `CompressionConfig` must recover them exactly.
    #[test]
    fn writer_reframe_roundtrips_below_and_above_threshold() {
        let threshold = 64usize;
        let comp = CompressionConfig::new(threshold);
        let small = StatusResponse {
            json: "tiny".into(),
        };
        let big = StatusResponse {
            json: "A".repeat(4096),
        };
        let mut queued = BytesMut::new();
        encode_packet(&small, &mut queued).unwrap();
        encode_packet(&big, &mut queued).unwrap();
        let queued = queued.freeze();
        let uncompressed_len = queued.len();

        let wire = reframe_bytes_with_compression(&queued, Some(threshold)).expect("reframe");
        assert!(
            wire.len() < uncompressed_len,
            "compressed wire {} must be smaller than uncompressed {}",
            wire.len(),
            uncompressed_len
        );

        let mut buf = BytesMut::from(wire);
        let raw_small = decode_frame_with_compression(&mut buf, 1 << 20, Some(comp))
            .unwrap()
            .expect("small frame");
        assert_eq!(raw_small.decode_as::<StatusResponse>().unwrap(), small);
        let raw_big = decode_frame_with_compression(&mut buf, 1 << 20, Some(comp))
            .unwrap()
            .expect("big frame");
        assert_eq!(raw_big.decode_as::<StatusResponse>().unwrap(), big);
        assert!(buf.is_empty());
    }

    #[test]
    fn writer_reframe_disabled_is_identity_and_malformed_is_none() {
        let mut queued = BytesMut::new();
        encode_packet(&StatusResponse { json: "x".into() }, &mut queued).unwrap();
        let queued = queued.freeze();
        assert_eq!(
            reframe_bytes_with_compression(&queued, None).unwrap(),
            queued
        );
        // Empty batches (e.g. the empty post-init batch) stay empty.
        assert_eq!(
            reframe_bytes_with_compression(&Bytes::new(), Some(256)).unwrap(),
            Bytes::new()
        );
        // Non-frame bytes must be rejected, never passed through.
        assert!(
            reframe_bytes_with_compression(&Bytes::from_static(&[0xFF, 0xFF]), Some(256)).is_none()
        );
        assert!(
            reframe_bytes_with_compression(&Bytes::from_static(&[0x05, 0x01]), Some(256)).is_none()
        );
    }

    /// Seeded chunk column wire sizes (plan 8.9 bench evidence): the
    /// compressed reframing of a real `LevelChunkWithLight` packet must
    /// be materially smaller than the uncompressed queued bytes.
    #[test]
    fn seeded_chunk_packet_compresses_below_uncompressed_size() {
        use crate::world::anvil::LightTables;
        use crate::world::vanilla::{VanillaBlockPalette, VanillaOverworldGenerator};

        let provider = crate::registries::synthetic_26_3_test_provider();
        let tables = LightTables::from_provider(&provider);
        let seeded = VanillaOverworldGenerator::new(42).generate_chunk(
            0,
            0,
            &VanillaBlockPalette::default(),
        );
        let pkt = seeded.to_packet_with_tables_and_neighbors_dim(
            0,
            0,
            &tables,
            [None; 4],
            0..crate::world::OVERWORLD_SECTIONS,
        );
        let mut plain = BytesMut::new();
        encode_packet(&pkt, &mut plain).unwrap();
        let plain = plain.freeze();
        let wire = reframe_bytes_with_compression(&plain, Some(256)).expect("reframe");
        eprintln!(
            "seeded chunk packet: uncompressed={} compressed={}",
            plain.len(),
            wire.len()
        );
        assert!(
            wire.len() < plain.len() / 2,
            "compressed {} must be < half of uncompressed {}",
            wire.len(),
            plain.len()
        );

        // Roundtrip through the compressed decoder (what clients/proxies read).
        let mut buf = BytesMut::from(wire);
        let raw =
            decode_frame_with_compression(&mut buf, 1 << 20, Some(CompressionConfig::new(256)))
                .unwrap()
                .expect("frame");
        assert_eq!(raw.id, rad_core::packet::play::LevelChunkWithLight::ID);
    }

    /// `encode_to_bytes` output (the broadcast path) reframed twice with
    /// the same server-wide threshold yields identical wire bytes, which
    /// is what makes one shared broadcast valid for every recipient.
    #[test]
    fn writer_reframe_is_deterministic_for_shared_broadcasts() {
        let bytes =
            encode_to_bytes(&rad_core::packet::play::SetTime::overworld(100, 200, 1.0)).unwrap();
        let a = reframe_bytes_with_compression(&bytes, Some(256)).unwrap();
        let b = reframe_bytes_with_compression(&bytes, Some(256)).unwrap();
        assert_eq!(a, b);

        let comp = CompressionConfig::new(256);
        let mut buf: BytesMut = a.into();
        let raw = decode_frame_with_compression(&mut buf, 1 << 20, Some(comp))
            .unwrap()
            .expect("frame");
        assert_eq!(raw.id, rad_core::packet::play::SetTime::ID);
    }
}
