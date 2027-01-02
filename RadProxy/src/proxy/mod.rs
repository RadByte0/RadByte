//! Per-connection L7 protocol handler for `RadProxy`.

pub mod auth;
mod login;
mod play;
pub mod plugin_msg;
pub(crate) mod reconnect;
mod routing;
pub mod upgrade;

#[cfg(test)]
mod tests;

pub use login::resume_adopted_session;
use login::*;
use play::*;
use routing::*;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;

use bytes::{Buf, Bytes, BytesMut};
use rad_core::codec::{decode_raw_frame_slice, encode_packet_with_compression_level};
use rad_core::crypto::mojang_server_hash;
use rad_core::nbt::NbtTag;
use rad_core::packet::configuration::{
    AcknowledgeFinishConfiguration, ConfigClientboundPluginMessage, ConfigurationDisconnect,
    FinishConfiguration,
};
use rad_core::packet::handshake::{Handshake, HandshakeIntent};
use rad_core::packet::limits::FrameLimits;
use rad_core::packet::login::{
    ClientboundApplyOptionsPacket, ClientboundKeyPacket, EncryptionRequest, EncryptionResponse,
    GameProfileProperty, LoginAcknowledged, LoginDisconnect, LoginPluginRequest,
    LoginPluginResponse, LoginStart, LoginSuccess, LoginSuccess264, ServerboundKeyPacket,
    ServerboundOptionsAppliedPacket, SetCompression,
};
use rad_core::packet::play::{
    ChatCommand, ConfigurationAcknowledged, DeclareCommands, KeepAliveClientbound,
    KeepAliveServerbound, MovePlayerPos, MovePlayerPosRot, PlayClientboundPluginMessage,
    PlayDisconnect, PlayServerboundPluginMessage, StartConfiguration, SynchronizePlayerPosition,
    SystemChatMessage,
};
use rad_core::packet::status::{
    PingRequest, PlayerSample, PongResponse, StatusPayload, StatusPlayers, StatusRequest,
    StatusResponse, StatusVersion,
};
use rad_core::prelude::*;
use rand::RngCore;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{OnceCell, mpsc};
use tokio::time::timeout;
use tracing::{debug, info, warn};
use uuid::Uuid;

use self::auth::{
    MAX_CONCURRENT_RSA_DECRYPTS, ProxyKeypair, constant_time_eq, verify_mojang_session,
};
use self::plugin_msg::{
    BungeeRequest, build_proxy_declare_commands, encode_brand_payload, merge_declare_commands,
    merge_declare_commands_faithful, parse_bungee_request, write_bungee_utf,
};
use crate::config::{ForwardingMode, LoadBalanceStrategy, PingPassthroughMode, ProxyConfig};
use crate::metrics::ProxyMetrics;
use crate::net::filter::IpFilter;
use crate::net::haproxy::read_haproxy_peer;
use crate::net::stream::EncryptedStream;
use crate::radon::{RadonAction, RadonContext, RadonManager};

/// Bounded outbound write: a slow or non-reading peer must not park a
/// session task forever (kicks/transfers queued behind it would never
/// be delivered). On expiry the caller closes the session.
///
/// The common case is a batch that fits in the socket send buffer: one
/// non-blocking write pass completes it, so no timer-wheel entry is
/// created (and immediately cancelled) per batch. Only when that pass
/// makes no progress / leaves bytes does the remainder run under the
/// 10 s deadline; the fast pass is instantaneous, so the blocking case
/// still gets the full budget.
pub(crate) async fn write_all_deadline<W>(writer: &mut W, buf: &[u8]) -> std::io::Result<()>
where
    W: tokio::io::AsyncWrite + Unpin,
{
    let (written, pending) = {
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        match std::pin::Pin::new(&mut *writer).poll_write(&mut cx, buf) {
            std::task::Poll::Ready(Ok(n)) => (n, false),
            std::task::Poll::Ready(Err(err)) => return Err(err),
            // The poll made no progress and left `buf` untouched: retry
            // the whole buffer under the deadline with a real waker.
            std::task::Poll::Pending => (0, true),
        }
    };
    if written == buf.len() {
        return Ok(());
    }
    if !pending && written == 0 && !buf.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::WriteZero,
            "failed to write to proxy peer",
        ));
    }
    match tokio::time::timeout(
        std::time::Duration::from_secs(10),
        writer.write_all(&buf[written..]),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "proxy write timed out",
        )),
    }
}

/// Locks `mutex`, recovering from poison instead of panicking: a panicked
/// holder must not cascade into every later access to shared proxy state
/// (plan 5.5). The recovered guard carries the (possibly inconsistent)
/// state as-is; the warning makes the degradation visible in logs.
pub(crate) fn lock_recover<'a, T>(mutex: &'a Mutex<T>, ctx: &str) -> std::sync::MutexGuard<'a, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            warn!(lock = ctx, "mutex poisoned; recovering shared state");
            poisoned.into_inner()
        }
    }
}

struct CachedStatus {
    online_count: i32,
    epoch: u64,
    /// Backend-restarting flag the frame was built under: a cached
    /// normal-MOTD frame must not be served once the backend is
    /// marked restarting (and vice versa) (plan 10.1).
    restarting: bool,
    encoded_frame: Bytes,
}

struct CachedPassthrough {
    fetched_at: Instant,
    payload: StatusPayload,
}

/// How long a fetched backend status payload may be reused.
const PASSTHROUGH_TTL: Duration = Duration::from_secs(3);
/// Bound on simultaneously cached protocol versions (real deployments see
/// a handful); overflow prunes expired entries, then clears.
const PASSTHROUGH_MAX_PROTOCOLS: usize = 16;

/// Per-protocol-version backend status cache (plan 8.20/7.7).
///
/// Replaces the former single-slot cache that thrashed whenever clients of
/// different protocol versions pinged alternately. Concurrent fetches for
/// the same protocol coalesce onto one in-flight fetch via a per-protocol
/// [`OnceCell`]: every caller supplies its fetch future, but only one is
/// polled to completion and the rest await the same result. Failed fetches
/// (`None`) are evicted immediately so the next ping retries the backend.
/// An entry expires `PASSTHROUGH_TTL` after its fetch completed; expiry is
/// pruned lazily on access (the cell is replaced, racers converge on the
/// replacement). If the driving caller is cancelled mid-fetch the cell
/// simply stays uninitialized and the next caller drives a fresh fetch.
/// One coalescing slot in [`PassthroughCache`]: uninitialized while the
/// fetch is in flight, `Some(None)` after a failed fetch, `Some(Some(_))`
/// after a successful one.
type PassthroughCell = Arc<OnceCell<Option<Arc<CachedPassthrough>>>>;

#[derive(Default)]
struct PassthroughCache {
    entries: Mutex<rustc_hash::FxHashMap<i32, PassthroughCell>>,
}

impl PassthroughCache {
    fn clear(&self) {
        lock_recover(&self.entries, "passthrough_cache").clear();
    }

    /// Returns the live cell for `protocol_version`, pruning an expired or
    /// failed entry for that protocol (and bounding the map size).
    fn cell_for(&self, protocol_version: i32) -> PassthroughCell {
        let mut entries = lock_recover(&self.entries, "passthrough_cache");
        if let Some(existing) = entries.get(&protocol_version) {
            match existing.get() {
                None => return Arc::clone(existing),
                Some(Some(cached)) if cached.fetched_at.elapsed() < PASSTHROUGH_TTL => {
                    return Arc::clone(existing);
                }
                // Expired (or a failed fetch nobody evicted): replace it.
                Some(_) => {
                    entries.remove(&protocol_version);
                }
            }
        }
        if entries.len() >= PASSTHROUGH_MAX_PROTOCOLS {
            entries.retain(|_, cell| match cell.get() {
                None => true,
                Some(Some(cached)) => cached.fetched_at.elapsed() < PASSTHROUGH_TTL,
                Some(None) => false,
            });
            if entries.len() >= PASSTHROUGH_MAX_PROTOCOLS {
                entries.clear();
            }
        }
        let cell = Arc::new(OnceCell::new());
        entries.insert(protocol_version, Arc::clone(&cell));
        cell
    }

    fn remove_if_same(&self, protocol_version: i32, cell: &PassthroughCell) {
        let mut entries = lock_recover(&self.entries, "passthrough_cache");
        if entries
            .get(&protocol_version)
            .is_some_and(|current| Arc::ptr_eq(current, cell))
        {
            entries.remove(&protocol_version);
        }
    }

    /// Returns the cached payload for `protocol_version`, fetching (and
    /// coalescing concurrent callers) on a miss/expiry via `fetch`.
    async fn get_or_fetch<Fut>(
        &self,
        protocol_version: i32,
        fetch: impl FnOnce() -> Fut,
    ) -> Option<Arc<CachedPassthrough>>
    where
        Fut: std::future::Future<Output = Option<StatusPayload>>,
    {
        let cell = self.cell_for(protocol_version);
        // `cell_for` only returns a fresh-initialized or uninitialized
        // cell, so an initialized value here is a cache hit.
        if let Some(Some(cached)) = cell.get() {
            return Some(Arc::clone(cached));
        }
        let fetched = cell
            .get_or_init(move || async move {
                fetch().await.map(|payload| {
                    Arc::new(CachedPassthrough {
                        fetched_at: Instant::now(),
                        payload,
                    })
                })
            })
            .await;
        match fetched {
            Some(cached) => Some(Arc::clone(cached)),
            None => {
                self.remove_if_same(protocol_version, &cell);
                None
            }
        }
    }
}

/// Bounded capacity of each player's control channel (plan 7.5-proxy):
/// a session that stops consuming control messages (e.g. parked in a
/// hold loop or a deadlocked write) can queue at most this many
/// pending messages before [`try_send_control`] starts dropping (and
/// logging) further ones, instead of growing memory without bound.
pub(super) const PLAYER_CONTROL_CHANNEL_CAPACITY: usize = 64;

/// Sender half of a player's bounded control channel.
pub(super) type PlayerControlSender = mpsc::Sender<PlayerControl>;
/// Receiver half of a player's bounded control channel.
pub(super) type PlayerControlReceiver = mpsc::Receiver<PlayerControl>;

/// Non-blocking send on a player's control channel (plan 7.5-proxy).
///
/// All send sites are synchronous (`alert_all`, `kick_player`, reload
/// enforcement, ...), so the async `send().await` is not an option
/// there; `try_send` is the only sync primitive. Policy per message
/// kind: a full channel drops the message and warns (never silently) —
/// for `Kick` that warning is the record that the kick did not land;
/// session teardown paths (duplicate-login claim retry, reload
/// re-enforcement, socket close) still bound the session. A closed
/// channel means the session task is already gone, so that drop is
/// expected noise and stays quiet. Returns `true` iff queued.
pub(super) fn try_send_control(tx: &PlayerControlSender, msg: PlayerControl) -> bool {
    match tx.try_send(msg) {
        Ok(()) => true,
        Err(mpsc::error::TrySendError::Full(msg)) => {
            warn!(kind = ?std::mem::discriminant(&msg), "player control channel full; dropping control message");
            false
        }
        Err(mpsc::error::TrySendError::Closed(_)) => false,
    }
}

/// Bounded-retry send for control messages that must not be lost on a
/// full channel (`Kick` from duplicate-login, reload ban enforcement,
/// `kick_player`): on `Full`, retries every 10 ms for up to ~200 ms
/// while the session's play/hold loop drains the channel (it consumes
/// controls continuously unless parked in a bounded write). There is
/// no per-player stream/shutdown handle in [`ActivePlayer`] to
/// force-close with, so this retry — plus continuing duplicate-login
/// claim retries — is the delivery mechanism; a still-full channel
/// after the budget warns loudly and reports `false`. The `Full(_)`
/// arm returns the message, so no clone is needed between attempts.
///
/// Sync variant: for blocking contexts only (reload runs on
/// `spawn_blocking`; `kick_player`'s sync callers are console/main
/// threads). Async callers must use [`send_control_force`] instead of
/// sleeping a worker thread.
pub(super) fn try_send_control_force(tx: &PlayerControlSender, mut msg: PlayerControl) -> bool {
    for attempt in 0..20 {
        match tx.try_send(msg) {
            Ok(()) => return true,
            Err(mpsc::error::TrySendError::Closed(_)) => return false,
            Err(mpsc::error::TrySendError::Full(returned)) => {
                msg = returned;
                if attempt == 19 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
    warn!(kind = ?std::mem::discriminant(&msg), "player control channel still full after bounded retry; dropping control message");
    false
}

/// Async variant of [`try_send_control_force`] (same ~200 ms budget,
/// `tokio::time::sleep` instead of a blocking sleep).
pub(super) async fn send_control_force(tx: &PlayerControlSender, mut msg: PlayerControl) -> bool {
    for attempt in 0..20 {
        match tx.try_send(msg) {
            Ok(()) => return true,
            Err(mpsc::error::TrySendError::Closed(_)) => return false,
            Err(mpsc::error::TrySendError::Full(returned)) => {
                msg = returned;
                if attempt == 19 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }
    warn!(kind = ?std::mem::discriminant(&msg), "player control channel still full after bounded retry; dropping control message");
    false
}

/// Control message sent to an active player session (`/send`, `/alert`, `/kick`, shutdown).
#[derive(Debug, Clone)]
pub enum PlayerControl {
    /// Switch the player to another backend server.
    Switch {
        /// Target server name in `[servers]`.
        name: String,
        /// Target server address.
        addr: SocketAddr,
    },
    /// Deliver a system chat message to the player. `Arc<str>` so a
    /// broadcast (`alert_all`) shares one allocation across recipients
    /// instead of cloning the string per player (plan 7.5-proxy).
    SystemChat(Arc<str>),
    /// Disconnect the player with a reason.
    Kick(String),
    /// Transfer the player to `host:port` using Minecraft's native `Transfer` packet.
    Transfer {
        /// Target hostname or IP.
        host: String,
        /// Target TCP port.
        port: u16,
    },
    /// Forward a BungeeCord plugin message payload to the player's current backend.
    ForwardPluginMessage {
        /// BungeeCord subchannel name.
        channel: String,
        /// Raw forwarded payload bytes (shared when broadcast to many).
        data: std::sync::Arc<[u8]>,
    },
}

/// Outcome of an atomic [`ProxyState::try_register_player`] claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RegisterClaim {
    /// Player inserted.
    Ok,
    /// A session with this username already exists.
    Duplicate,
    /// `max_players` (when enforced) reached.
    Full,
}

#[derive(Debug, Clone)]
struct ActivePlayer {
    username: String,
    uuid: Uuid,
    server: Option<String>,
    protocol_version: i32,
    handshake_host: String,
    handshake_port: u16,
    peer_addr: SocketAddr,
    tx: PlayerControlSender,
}

/// Shared proxy state across all active client tasks.
pub struct ProxyState {
    /// Runtime configuration (hot-reloadable, lock-free reads).
    pub config: ArcSwap<ProxyConfig>,
    /// Per-IP rate limiter and concurrency guard.
    pub ip_filter: Arc<IpFilter>,
    /// Loaded proxy radons (hot-reloadable, lock-free reads).
    pub radons: ArcSwap<RadonManager>,
    /// Optional RSA keypair for `online-mode`, shared behind `Arc` so the
    /// decrypt blocking task clones a refcount, not the private key.
    pub keypair: Option<Arc<ProxyKeypair>>,
    /// Bounds concurrent RSA decryptions off the I/O threads.
    pub rsa_permits: Arc<tokio::sync::Semaphore>,
    /// HTTP client for Mojang session verification, built on first use
    /// (offline-mode servers never pay for the TLS stack or its buffers).
    http: std::sync::OnceLock<reqwest::Client>,
    /// Persistent profiles from successful online authentication.
    pub profile_cache: Arc<rad_core::profile_cache::ProfileCache>,
    /// Atomic proxy metrics.
    pub metrics: ProxyMetrics,
    /// Current number of active proxied players.
    pub online_players: AtomicI32,
    /// Reload generation, bumped on every successful config publish.
    /// Status-cache entries carry the epoch they were built under.
    config_epoch: AtomicU64,
    config_path: String,
    server_players: Mutex<HashMap<String, usize>>,
    active_players: Mutex<HashMap<String, ActivePlayer>>,
    reload_lock: Mutex<()>,
    /// Per-protocol status frames (single-entry cache thrashed when
    /// clients of different protocol versions ping alternately).
    status_cache: Mutex<rustc_hash::FxHashMap<i32, Arc<CachedStatus>>>,
    passthrough_cache: PassthroughCache,
    backend_probes: login::BackendProbes,
    /// Lowercased username -> when a `kick_existing` forced disconnect was
    /// last issued for it. Login attempts inside the cooldown window are
    /// rejected instead of kicking the live session again (see login.rs).
    duplicate_login_kicks: Mutex<HashMap<String, Instant>>,
    motd_counter: AtomicU64,
    quiesce_tx: tokio::sync::watch::Sender<bool>,
    upgrade_snapshot_tx:
        Mutex<Option<tokio::sync::mpsc::UnboundedSender<upgrade::SessionSnapshot>>>,
    upgrade_listeners: Mutex<Vec<Arc<tokio::net::TcpListener>>>,
    latest_available_update: Mutex<Option<String>>,
    /// Backend addrs currently in a restart/hold cycle (plan 10.1),
    /// keyed by addr so connecting to a *different* backend (limbo
    /// escalation) never clears another backend's restarting mark.
    restarting_backends: Mutex<std::collections::HashSet<SocketAddr>>,
}

impl ProxyState {
    /// Creates a new [`ProxyState`] from `config`, `radons`, and optional `keypair`.
    /// The profile cache is loaded once from the config file's directory
    /// (see [`Self::new_with_config_path`]); constructing then reloading
    /// it leaked the first cache's writer thread.
    #[must_use]
    #[allow(dead_code)]
    pub fn new(
        config: ProxyConfig,
        radons: RadonManager,
        keypair: Option<Arc<ProxyKeypair>>,
    ) -> Self {
        Self::new_with_config_path(config, radons, keypair, "radproxy.toml")
    }

    /// Like [`Self::new`] but loads the profile cache from `config_path`'s
    /// directory in a single load.
    #[must_use]
    pub fn new_with_config_path(
        config: ProxyConfig,
        radons: RadonManager,
        keypair: Option<Arc<ProxyKeypair>>,
        config_path: impl Into<String>,
    ) -> Self {
        let config_path = config_path.into();
        let cache_dir = std::path::Path::new(&config_path)
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."));
        let ip_filter = Arc::new(IpFilter::new(
            config.max_connections_per_ip,
            config.rate_limit_per_sec,
        ));
        Self {
            config: ArcSwap::from_pointee(config),
            ip_filter,
            radons: ArcSwap::from_pointee(radons),
            keypair,
            rsa_permits: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_RSA_DECRYPTS)),
            http: std::sync::OnceLock::new(),
            profile_cache: Arc::new(rad_core::profile_cache::ProfileCache::load_from_dir(
                cache_dir,
            )),
            metrics: ProxyMetrics::default(),
            online_players: AtomicI32::new(0),
            config_epoch: AtomicU64::new(0),
            config_path,
            server_players: Mutex::new(HashMap::new()),
            active_players: Mutex::new(HashMap::new()),
            reload_lock: Mutex::new(()),
            status_cache: Mutex::new(rustc_hash::FxHashMap::default()),
            passthrough_cache: PassthroughCache::default(),
            backend_probes: login::BackendProbes::default(),
            duplicate_login_kicks: Mutex::new(HashMap::new()),
            restarting_backends: Mutex::new(std::collections::HashSet::new()),
            motd_counter: AtomicU64::new(0),
            quiesce_tx: tokio::sync::watch::channel(false).0,
            upgrade_snapshot_tx: Mutex::new(None),
            upgrade_listeners: Mutex::new(Vec::new()),
            latest_available_update: Mutex::new(None),
        }
    }

    /// Sets the active configuration file path used by [`Self::reload_current`].
    #[must_use]
    #[allow(dead_code)]
    pub fn with_config_path(mut self, path: impl Into<String>) -> Self {
        self.config_path = path.into();
        let cache_dir = std::path::Path::new(&self.config_path)
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."));
        self.profile_cache = Arc::new(rad_core::profile_cache::ProfileCache::load_from_dir(
            cache_dir,
        ));
        self
    }

    /// Mojang session-verification HTTP client, built on first use.
    ///
    /// Mojang session verification only: never follow redirects (a
    /// compromised/MITM endpoint must not bounce the request to an
    /// internal address) and bound connect + total time.
    pub fn http_client(&self) -> &reqwest::Client {
        self.http.get_or_init(|| {
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(3))
                .timeout(Duration::from_secs(3))
                .build()
                .expect("failed to build Mojang session HTTP client")
        })
    }

    /// Returns the active configuration file path.
    #[must_use]
    pub fn config_path(&self) -> &str {
        &self.config_path
    }

    /// Hot-reloads the configured proxy file (`--config` or `radproxy.toml`).
    pub fn reload_current(&self) -> Result<usize> {
        self.reload(&self.config_path)
    }

    /// [`Self::reload_current`] on the blocking pool: reload does disk
    /// IO and WASM compilation while holding std mutexes, so it must
    /// not stall an async worker (or the forwarding loop awaiting it).
    pub async fn reload_current_async(self: &Arc<Self>) -> Result<usize> {
        let this = Arc::clone(self);
        match tokio::task::spawn_blocking(move || this.reload_current()).await {
            Ok(res) => res,
            Err(e) => Err(Error::InvalidString(format!("reload task panicked: {e}"))),
        }
    }

    fn increment_server_player(&self, name: &str) {
        let mut guard = lock_recover(&self.server_players, "server_players");
        *guard.entry(name.to_string()).or_insert(0) += 1;
    }

    fn decrement_server_player(&self, name: &str) {
        let mut guard = lock_recover(&self.server_players, "server_players");
        if let Some(count) = guard.get_mut(name) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                guard.remove(name);
            }
        }
    }

    fn server_player_counts(&self) -> HashMap<String, usize> {
        // Build the snapshot by iterating the guard (plan 9.3-micro):
        // the previous `.clone()` copied the whole map first and the
        // caller then read from the copy; iterating directly avoids
        // that intermediate whole-map clone. The lock is held only for
        // this iteration either way.
        let guard = lock_recover(&self.server_players, "server_players");
        let mut counts = HashMap::with_capacity(guard.len());
        for (name, count) in guard.iter() {
            counts.insert(name.clone(), *count);
        }
        counts
    }

    #[allow(clippy::too_many_arguments)]
    fn register_player(
        &self,
        username: String,
        uuid: Uuid,
        server: Option<String>,
        protocol_version: i32,
        handshake_host: String,
        handshake_port: u16,
        peer_addr: SocketAddr,
        tx: PlayerControlSender,
    ) {
        let mut guard = lock_recover(&self.active_players, "active_players");
        guard.insert(
            username.to_ascii_lowercase(),
            ActivePlayer {
                username,
                uuid,
                server,
                protocol_version,
                handshake_host,
                handshake_port,
                peer_addr,
                tx,
            },
        );
    }

    /// Atomic login claim: inserts the player only if the (lowercased)
    /// username is free and the active-player count is below
    /// `max_players` (when set). The login path's earlier checks are
    /// advisory (parallel logins can both pass them during auth
    /// latency); this claim is the authority.
    #[allow(clippy::too_many_arguments)]
    fn try_register_player(
        &self,
        username: String,
        uuid: Uuid,
        server: Option<String>,
        protocol_version: i32,
        handshake_host: String,
        handshake_port: u16,
        peer_addr: SocketAddr,
        tx: PlayerControlSender,
        max_players: Option<i32>,
    ) -> RegisterClaim {
        let mut guard = lock_recover(&self.active_players, "active_players");
        let key = username.to_ascii_lowercase();
        // Duplicate first: a returning player at a full server must get
        // the kick-existing replacement path, not a plain "full" reject.
        if guard.contains_key(&key) {
            return RegisterClaim::Duplicate;
        }
        if let Some(max) = max_players
            && guard.len() as i32 >= max
        {
            return RegisterClaim::Full;
        }
        guard.insert(
            key,
            ActivePlayer {
                username,
                uuid,
                server,
                protocol_version,
                handshake_host,
                handshake_port,
                peer_addr,
                tx,
            },
        );
        RegisterClaim::Ok
    }

    fn unregister_player(&self, username: &str, tx: &PlayerControlSender) {
        let mut guard = lock_recover(&self.active_players, "active_players");
        let key = username.to_ascii_lowercase();
        if let Some(existing) = guard.get(&key)
            && existing.tx.same_channel(tx)
        {
            guard.remove(&key);
        }
    }

    fn update_player_server(&self, username: &str, server: Option<String>) {
        let mut guard = lock_recover(&self.active_players, "active_players");
        if let Some(player) = guard.get_mut(&username.to_ascii_lowercase()) {
            player.server = server;
        }
    }

    /// Resolves either a direct `[servers]` key or a `[server_groups]` load-balanced group.
    #[must_use]
    pub fn resolve_named_target(
        &self,
        target: &str,
        cfg: &ProxyConfig,
    ) -> Option<(String, SocketAddr)> {
        self.resolve_named_target_filtered(target, cfg, None)
    }

    pub fn resolve_named_target_for_user(
        &self,
        username: &str,
        target: &str,
        cfg: &ProxyConfig,
    ) -> Option<(String, SocketAddr)> {
        self.resolve_named_target_filtered(target, cfg, Some(username))
    }

    fn resolve_named_target_filtered(
        &self,
        target: &str,
        cfg: &ProxyConfig,
        username: Option<&str>,
    ) -> Option<(String, SocketAddr)> {
        if let Some(&addr) = cfg.servers.get(target) {
            if let Some(user) = username
                && !can_access_server(user, target, cfg)
            {
                return None;
            }
            return Some((target.to_owned(), addr));
        }
        if let Some(user) = username
            && !can_access_server(user, target, cfg)
        {
            return None;
        }
        let group = cfg.server_groups.get(target)?;
        let valid: Vec<(&str, SocketAddr)> = group
            .iter()
            .filter(|m| username.is_none_or(|user| can_access_server(user, m, cfg)))
            .filter_map(|m| cfg.servers.get(m).map(|&addr| (m.as_str(), addr)))
            .collect();
        if valid.is_empty() {
            return None;
        }
        let chosen = match cfg.load_balance_strategy {
            LoadBalanceStrategy::LeastPlayers => {
                let counts = self.server_player_counts();
                valid
                    .into_iter()
                    .min_by_key(|(m, _)| counts.get(*m).copied().unwrap_or(0))?
            }
            LoadBalanceStrategy::RoundRobin => {
                let idx = self.motd_counter.fetch_add(1, Ordering::Relaxed) as usize % valid.len();
                valid[idx]
            }
        };
        Some((chosen.0.to_owned(), chosen.1))
    }

    /// Finds an online player's display name and current server name.
    #[must_use]
    pub fn find_player(&self, username: &str) -> Option<(String, Option<String>)> {
        let guard = lock_recover(&self.active_players, "active_players");
        guard
            .get(&username.to_ascii_lowercase())
            .map(|p| (p.username.clone(), p.server.clone()))
    }

    /// Sends a single player to `server_name` (`addr`). Returns `true`
    /// iff the switch was queued (a full channel drops it with a warn
    /// via [`try_send_control`]; the player then stays put).
    pub fn send_player(&self, username: &str, server_name: &str, addr: SocketAddr) -> bool {
        let guard = lock_recover(&self.active_players, "active_players");
        if let Some(player) = guard.get(&username.to_ascii_lowercase()) {
            return try_send_control(
                &player.tx,
                PlayerControl::Switch {
                    name: server_name.to_owned(),
                    addr,
                },
            );
        }
        false
    }

    /// Sends all online players to `server_name` (`addr`). Returns the number of players signalled.
    pub fn send_all(&self, server_name: &str, addr: SocketAddr) -> usize {
        // Collect senders under the lock, send after dropping it.
        let txs: Vec<PlayerControlSender> = {
            let guard = lock_recover(&self.active_players, "active_players");
            guard.values().map(|p| p.tx.clone()).collect()
        };
        let mut count = 0;
        for tx in txs {
            if try_send_control(
                &tx,
                PlayerControl::Switch {
                    name: server_name.to_owned(),
                    addr,
                },
            ) {
                count += 1;
            }
        }
        count
    }

    /// Broadcasts a system chat alert to all online players. Returns the number of recipients.
    pub fn alert_all(&self, message: &str) -> usize {
        let txs: Vec<PlayerControlSender> = {
            let guard = lock_recover(&self.active_players, "active_players");
            guard.values().map(|p| p.tx.clone()).collect()
        };
        // One shared allocation for every recipient (plan 7.5-proxy).
        let shared: Arc<str> = Arc::from(message);
        let mut count = 0;
        for tx in txs {
            if try_send_control(&tx, PlayerControl::SystemChat(Arc::clone(&shared))) {
                count += 1;
            }
        }
        count
    }

    /// Kicks a specific online player with `reason`. Returns `true` iff
    /// the kick was queued (after the bounded force-retry in
    /// [`try_send_control_force`]). A channel still full after the
    /// retry budget drops the kick with a warn and reports `false`
    /// rather than claiming a kick that never landed; callers that
    /// must enforce removal (duplicate-login claim, reload bans) use
    /// the force paths and their own retry loops on top.
    pub fn kick_player(&self, username: &str, reason: &str) -> bool {
        let guard = lock_recover(&self.active_players, "active_players");
        if let Some(player) = guard.get(&username.to_ascii_lowercase()) {
            return try_send_control_force(&player.tx, PlayerControl::Kick(reason.to_owned()));
        }
        false
    }

    /// Async [`Self::kick_player`]: same queued-or-`false` semantics,
    /// but the bounded retry awaits instead of blocking a worker
    /// thread (duplicate-login and in-game command paths).
    pub async fn kick_player_force_async(&self, username: &str, reason: &str) -> bool {
        let tx = {
            let guard = lock_recover(&self.active_players, "active_players");
            guard
                .get(&username.to_ascii_lowercase())
                .map(|player| player.tx.clone())
        };
        match tx {
            Some(tx) => send_control_force(&tx, PlayerControl::Kick(reason.to_owned())).await,
            None => false,
        }
    }

    /// Whether a `kick_existing` forced disconnect was issued for
    /// `lower_name` within [`DUPLICATE_LOGIN_COOLDOWN`]. Expired entries
    /// for the queried name are dropped.
    pub(super) fn duplicate_login_cooling_down(&self, lower_name: &str) -> bool {
        let mut guard = lock_recover(&self.duplicate_login_kicks, "duplicate_login_kicks");
        match guard.get(lower_name) {
            Some(ts) if ts.elapsed() < DUPLICATE_LOGIN_COOLDOWN => true,
            Some(_) => {
                guard.remove(lower_name);
                false
            }
            None => false,
        }
    }

    /// Records a `kick_existing` forced disconnect for `lower_name`,
    /// starting its cooldown window. The map is pruned of expired
    /// entries once it grows past a bound so a username flood cannot
    /// grow it without limit.
    pub(super) fn record_duplicate_login_kick(&self, lower_name: &str) {
        let now = Instant::now();
        let mut guard = lock_recover(&self.duplicate_login_kicks, "duplicate_login_kicks");
        if guard.len() >= 1024 {
            guard.retain(|_, ts| ts.elapsed() < DUPLICATE_LOGIN_COOLDOWN);
        }
        guard.insert(lower_name.to_owned(), now);
    }

    /// Kicks all online players (e.g. during graceful proxy shutdown).
    pub fn kick_all(&self, reason: &str) {
        let txs: Vec<PlayerControlSender> = {
            let guard = lock_recover(&self.active_players, "active_players");
            guard.values().map(|p| p.tx.clone()).collect()
        };
        for tx in txs {
            let _ = try_send_control(&tx, PlayerControl::Kick(reason.to_owned()));
        }
    }

    /// Transfers `1.20.5+` players back to the proxy host/port on restart, or kicks legacy clients.
    pub fn transfer_or_kick_all(&self, kick_reason: &str) -> (usize, usize) {
        let cfg = self.current_config();
        let targets: Vec<(PlayerControlSender, i32, String, u16)> = {
            let guard = lock_recover(&self.active_players, "active_players");
            guard
                .values()
                .map(|p| {
                    (
                        p.tx.clone(),
                        p.protocol_version,
                        p.handshake_host.clone(),
                        p.handshake_port,
                    )
                })
                .collect()
        };
        let mut transferred = 0usize;
        let mut kicked = 0usize;
        for (tx, protocol_version, handshake_host, handshake_port) in targets {
            let host = cfg.transfer_host.clone().unwrap_or(handshake_host);
            let port = cfg.transfer_port.unwrap_or(handshake_port);
            if cfg.transfer_on_restart && protocol_version >= 766 && !host.is_empty() && port > 0 {
                if try_send_control(&tx, PlayerControl::Transfer { host, port }) {
                    transferred += 1;
                }
            } else if try_send_control(&tx, PlayerControl::Kick(kick_reason.to_owned())) {
                kicked += 1;
            }
        }
        (transferred, kicked)
    }

    /// Registers a bound [`tokio::net::TcpListener`] for zero-disconnect hot-upgrade handoff.
    #[allow(dead_code)]
    pub fn register_upgrade_listener(&self, listener: Arc<tokio::net::TcpListener>) {
        lock_recover(&self.upgrade_listeners, "upgrade_listeners").push(listener);
    }

    /// Subscribes to the hot-upgrade quiesce signal.
    pub(crate) fn subscribe_quiesce(&self) -> tokio::sync::watch::Receiver<bool> {
        self.quiesce_tx.subscribe()
    }

    /// Sends an exported [`upgrade::SessionSnapshot`] during hot-upgrade quiesce.
    /// Returns `false` when no exporter is collecting (or the channel is
    /// closed) — callers must only `mem::forget` the live sockets after a
    /// successful send, otherwise the fds leak in this process.
    pub(crate) fn send_upgrade_session(&self, snap: upgrade::SessionSnapshot) -> bool {
        if let Some(tx) = lock_recover(&self.upgrade_snapshot_tx, "upgrade_snapshot_tx").as_ref() {
            return tx.send(snap).is_ok();
        }
        false
    }

    /// Signals all active Play sessions to quiesce at the next frame boundary and collects
    /// their [`upgrade::SessionSnapshot`]s alongside all registered listeners.
    pub async fn quiesce_and_export_upgrade(
        &self,
        #[allow(unused_variables)] target_pid: Option<u32>,
    ) -> upgrade::UpgradeSnapshot {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        *lock_recover(&self.upgrade_snapshot_tx, "upgrade_snapshot_tx") = Some(tx);

        let expected = lock_recover(&self.active_players, "active_players").len();
        let _ = self.quiesce_tx.send(true);

        let mut sessions = Vec::with_capacity(expected);
        if expected > 0 {
            // Above the per-session export flush guard (5 s) with margin:
            // sessions still flushing at collection time would be lost.
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(12);
            while sessions.len() < expected {
                match tokio::time::timeout_at(deadline, rx.recv()).await {
                    Ok(Some(snap)) => sessions.push(snap),
                    Ok(None) | Err(_) => break,
                }
            }
            if sessions.len() < expected {
                // Sessions still in login/hold/switch never reach a Play
                // frame boundary to export; they will be disconnected by
                // the exec. Surface it instead of silently losing them.
                warn!(
                    expected,
                    collected = sessions.len(),
                    "hot-upgrade quiesce timed out waiting for all sessions to export"
                );
            }
        }
        *lock_recover(&self.upgrade_snapshot_tx, "upgrade_snapshot_tx") = None;

        let listeners_guard = lock_recover(&self.upgrade_listeners, "upgrade_listeners");
        let mut listeners = Vec::with_capacity(listeners_guard.len());
        for listener in listeners_guard.iter() {
            let Ok(addr) = listener.local_addr() else {
                continue;
            };
            #[cfg(unix)]
            let (raw_fd, wsa_protocol_info) = {
                use std::os::unix::io::AsRawFd;
                let fd = listener.as_raw_fd();
                let _ = upgrade::clear_cloexec(fd);
                (i64::from(fd), Vec::new())
            };
            #[cfg(windows)]
            let (raw_fd, wsa_protocol_info) = {
                use std::os::windows::io::AsRawSocket;
                let sock = listener.as_raw_socket();
                let info = target_pid
                    .and_then(|pid| upgrade::duplicate_wsa_socket(sock, pid).ok())
                    .unwrap_or_default();
                (sock as i64, info)
            };
            listeners.push(upgrade::ListenerSnapshot {
                addr,
                raw_fd,
                wsa_protocol_info,
            });
        }

        let rsa_pkcs8_der = self.keypair.as_ref().and_then(|kp| kp.to_pkcs8_der().ok());
        let favicon_data_uri = self.config.load().favicon.as_deref().map(str::to_owned);

        upgrade::UpgradeSnapshot {
            listeners,
            sessions,
            rsa_pkcs8_der,
            favicon_data_uri,
        }
    }

    /// Records a newly detected `RadProxy` release tag and notifies online admins once per tag.
    pub fn set_available_update(&self, tag: &str) -> bool {
        let mut guard = lock_recover(&self.latest_available_update, "latest_available_update");
        if guard.as_deref() == Some(tag) {
            return false;
        }
        *guard = Some(tag.to_owned());
        drop(guard);
        let msg = format!(
            "§b[RadProxy] §eДоступне оновлення §a{tag} §7(поточна: v{})§e! Напишіть §b/rp update §eдля оновлення без кіку.",
            env!("CARGO_PKG_VERSION")
        );
        self.notify_admins(&msg);
        true
    }

    /// Returns the formatted in-game update notice if a newer release tag is known.
    #[must_use]
    pub fn available_update_notice(&self) -> Option<String> {
        let guard = lock_recover(&self.latest_available_update, "latest_available_update");
        guard.as_deref().map(|tag| {
            format!(
                "§b[RadProxy] §eДоступне оновлення §a{tag} §7(поточна: v{})§e! Напишіть §b/rp update §eдля оновлення без кіку.",
                env!("CARGO_PKG_VERSION")
            )
        })
    }

    /// Sends a system chat notification to all online proxy admins (`[security].admins`).
    pub fn notify_admins(&self, message: &str) {
        let cfg = self.config.load();
        if cfg.admins.is_empty() {
            return;
        }
        // `admins` and the map keys are both lowercased: O(1) lookup,
        // and sends happen after the registry lock is dropped.
        let txs: Vec<PlayerControlSender> = {
            let guard = lock_recover(&self.active_players, "active_players");
            guard
                .iter()
                .filter(|(lower_name, _)| cfg.admins.contains(*lower_name))
                .map(|(_, p)| p.tx.clone())
                .collect()
        };
        let shared: Arc<str> = Arc::from(message);
        for tx in txs {
            let _ = try_send_control(&tx, PlayerControl::SystemChat(Arc::clone(&shared)));
        }
    }

    fn player_uuid(&self, username: &str) -> Option<Uuid> {
        let guard = lock_recover(&self.active_players, "active_players");
        guard.get(&username.to_ascii_lowercase()).map(|p| p.uuid)
    }

    fn forward_to_player(&self, username: &str, channel: &str, data: &[u8]) -> bool {
        let guard = lock_recover(&self.active_players, "active_players");
        if let Some(player) = guard.get(&username.to_ascii_lowercase()) {
            return try_send_control(
                &player.tx,
                PlayerControl::ForwardPluginMessage {
                    channel: channel.to_owned(),
                    data: std::sync::Arc::from(data),
                },
            );
        }
        false
    }

    fn forward_to_server(&self, server: &str, channel: &str, data: &[u8]) -> usize {
        let shared: std::sync::Arc<[u8]> = std::sync::Arc::from(data);
        let txs: Vec<PlayerControlSender> = {
            let guard = lock_recover(&self.active_players, "active_players");
            let all = server.eq_ignore_ascii_case("ALL") || server.eq_ignore_ascii_case("ONLINE");
            let mut sent_servers = std::collections::HashSet::new();
            let mut txs = Vec::new();
            for player in guard.values() {
                let Some(srv) = player.server.as_deref() else {
                    continue;
                };
                if (all || srv.eq_ignore_ascii_case(server)) && sent_servers.insert(srv) {
                    txs.push(player.tx.clone());
                }
            }
            txs
        };
        let mut count = 0usize;
        for tx in txs {
            if try_send_control(
                &tx,
                PlayerControl::ForwardPluginMessage {
                    channel: channel.to_owned(),
                    data: std::sync::Arc::clone(&shared),
                },
            ) {
                count += 1;
            }
        }
        count
    }

    fn sample_players(&self, limit: usize) -> Vec<PlayerSample> {
        let guard = lock_recover(&self.active_players, "active_players");
        guard
            .values()
            .take(limit)
            .map(|p| PlayerSample {
                name: p.username.clone(),
                id: p.uuid,
            })
            .collect()
    }

    fn online_player_names(&self, server_filter: Option<&str>) -> Vec<String> {
        let guard = lock_recover(&self.active_players, "active_players");
        guard
            .values()
            .filter(|p| server_filter.is_none_or(|srv| p.server.as_deref() == Some(srv)))
            .map(|p| p.username.clone())
            .collect()
    }

    /// Returns a snapshot of the current [`ProxyConfig`].
    #[must_use]
    pub fn current_config(&self) -> Arc<ProxyConfig> {
        self.config.load_full()
    }

    /// Returns a snapshot of the current [`RadonManager`].
    #[must_use]
    pub fn current_radons(&self) -> Arc<RadonManager> {
        self.radons.load_full()
    }

    /// Hot-reloads `rad.toml` and `radons/` from disk without dropping active players.
    pub fn reload(&self, config_path: &str) -> Result<usize> {
        // A watcher and an operator can request reload at the same time.
        // Serialize the whole lifecycle so neither reload disables the other's
        // newly installed Radons or publishes an older configuration last.
        let _reload_guard = lock_recover(&self.reload_lock, "reload_lock");
        // Serialize against admin config mutations (modify_proxy_config).
        let _config_write_guard =
            lock_recover(&crate::config::CONFIG_WRITE_LOCK, "CONFIG_WRITE_LOCK");
        let started = Instant::now();
        let prev_bind = self.config.load().bind_addr;
        let new_cfg = ProxyConfig::load_or_create(config_path)?;
        let mut new_radons = RadonManager::new();
        new_radons.load_from_dirs(&new_cfg.radons_dir, &new_cfg.radonfigs_dir)?;
        let count = new_radons.len();

        if new_cfg.bind_addr != prev_bind {
            warn!(
                old = %prev_bind,
                new = %new_cfg.bind_addr,
                "network.server_ip / server_port changed; run 'rp update' or restart RadProxy to rebind"
            );
        }

        self.config.store(Arc::new(new_cfg.clone()));
        self.ip_filter
            .set_limits(new_cfg.max_connections_per_ip, new_cfg.rate_limit_per_sec);
        self.config_epoch.fetch_add(1, Ordering::Relaxed);
        let prev_radons = self.radons.swap(Arc::new(new_radons));
        prev_radons.disable_all();
        lock_recover(&self.status_cache, "status_cache").clear();
        self.passthrough_cache.clear();

        // Immediately enforce newly added bans / whitelist / maintenance.
        // Sets are stored lowercased and map keys are lowercased: O(1)
        // lookups, and kicks are sent after the registry lock is dropped.
        let kicks: Vec<(PlayerControlSender, String)> = {
            let guard = lock_recover(&self.active_players, "active_players");
            let mut kicks = Vec::new();
            for (lower_name, player) in guard.iter() {
                let reason = if new_cfg
                    .banned_ips
                    .contains(&crate::config::canonical_ip(player.peer_addr.ip()))
                {
                    Some("Your IP address is banned from this proxy.".to_owned())
                } else if new_cfg.banned_players.contains(lower_name) {
                    Some("You have been banned from this proxy.".to_owned())
                } else if new_cfg.maintenance_mode && !new_cfg.admins.contains(lower_name) {
                    Some(new_cfg.maintenance_kick_message.clone())
                } else if new_cfg.whitelist_enabled
                    && new_cfg.kick_existing_players
                    && !new_cfg.admins.contains(lower_name)
                    && !new_cfg.whitelist.contains(lower_name)
                {
                    Some("You are not whitelisted on this proxy.".to_owned())
                } else {
                    None
                };
                if let Some(reason) = reason {
                    kicks.push((player.tx.clone(), reason));
                }
            }
            kicks
        };
        for (tx, reason) in kicks {
            // Reload ban/maintenance/whitelist enforcement must not
            // lose a kick on a full channel. `reload` runs on the
            // blocking pool (see reload_current_async), so the sync
            // bounded retry is the right context here.
            let _ = try_send_control_force(&tx, PlayerControl::Kick(reason));
        }
        info!(
            radons = count,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "Reload complete: proxy.toml, favicon, and {count} radon(s) reloaded"
        );
        Ok(count)
    }

    /// Marks whether `addr` is currently in a restart/hold cycle.
    /// Set when a backend signals restart via the `rp:r` plugin channel
    /// (play.rs) and cleared — by that same addr only — when a held or
    /// joining player actually (re)connects to it (login.rs), so a
    /// limbo escalation (connecting to a *different* addr) never clears
    /// the original backend's mark. Drives the restart MOTD in
    /// [`Self::pick_motd`] (plan 10.1).
    pub fn set_backend_restarting_for(&self, addr: SocketAddr, restarting: bool) {
        let mut guard = lock_recover(&self.restarting_backends, "restarting_backends");
        if restarting {
            guard.insert(addr);
        } else {
            guard.remove(&addr);
        }
    }

    /// Clears the restarting mark for exactly `addr` (see
    /// [`Self::set_backend_restarting_for`]).
    pub fn clear_backend_restarting(&self, addr: SocketAddr) {
        self.set_backend_restarting_for(addr, false);
    }

    /// Returns `true` if `addr` is currently marked restarting.
    #[must_use]
    #[allow(dead_code)]
    pub fn is_backend_restarting_for(&self, addr: SocketAddr) -> bool {
        lock_recover(&self.restarting_backends, "restarting_backends").contains(&addr)
    }

    /// Returns `true` if any backend is currently marked restarting
    /// (unchanged display semantics for the restart MOTD).
    #[must_use]
    pub fn is_backend_restarting(&self) -> bool {
        !lock_recover(&self.restarting_backends, "restarting_backends").is_empty()
    }

    pub(crate) fn pick_motd(&self, cfg: &ProxyConfig) -> TextComponent {
        if cfg.maintenance_mode {
            return TextComponent::text(&cfg.maintenance_motd);
        }
        if self.is_backend_restarting() && !cfg.restart_motd.is_empty() {
            return TextComponent::text(&cfg.restart_motd);
        }
        if cfg.motds.is_empty() {
            return cfg.motd.clone();
        }
        let idx = self.motd_counter.fetch_add(1, Ordering::Relaxed) as usize % cfg.motds.len();
        cfg.motds[idx].clone()
    }

    /// Returns a pre-encoded `StatusResponse` wire frame, rebuilding when needed.
    async fn status_frame(&self, cfg: &ProxyConfig, client_protocol: i32) -> Option<Bytes> {
        let current_online = self.online_players.load(Ordering::Relaxed);
        let epoch = self.config_epoch.load(Ordering::Relaxed);
        let restarting = self.is_backend_restarting();

        if cfg.ping_passthrough == PingPassthroughMode::None
            && cfg.motds.is_empty()
            && !cfg.sample_players_in_ping
        {
            let guard = lock_recover(&self.status_cache, "status_cache");
            if let Some(cached) = guard.get(&client_protocol)
                && cached.online_count == current_online
                && cached.epoch == epoch
                && cached.restarting == restarting
            {
                return Some(cached.encoded_frame.clone());
            }
            drop(guard);
        }

        let passthrough = if cfg.ping_passthrough != PingPassthroughMode::None {
            self.fetch_passthrough_status(cfg, client_protocol).await
        } else {
            None
        };

        let sample = if cfg.sample_players_in_ping {
            self.sample_players(12)
        } else {
            Vec::new()
        };

        let advertised_protocol = passthrough
            .as_ref()
            .map(|p| p.version.protocol)
            .filter(|p| *p > 0)
            .unwrap_or_else(|| {
                // Without backend passthrough, advertise the client's own
                // protocol only when this proxy actually supports it
                // (777..=779); unsupported versions fall back to native so
                // they don't appear joinable.
                if (777..=779).contains(&client_protocol) {
                    client_protocol
                } else {
                    rad_core::PROTOCOL_VERSION
                }
            });
        let version_name = format_status_version_name(
            advertised_protocol,
            passthrough.as_ref().map(|p| p.version.name.as_str()),
        );
        let mut payload = StatusPayload {
            version: StatusVersion {
                name: version_name,
                protocol: advertised_protocol,
            },
            players: Some(StatusPlayers {
                max: cfg.max_players,
                online: current_online,
                sample,
            }),
            description: self.pick_motd(cfg),
            favicon: cfg.favicon.as_deref().map(str::to_owned),
            enforces_secure_chat: Some(cfg.online_mode),
            modinfo: cfg
                .announce_forge
                .then(|| serde_json::json!({ "type": "FML", "modList": [] })),
        };

        if let Some(backend_payload) = passthrough {
            match cfg.ping_passthrough {
                PingPassthroughMode::None => {}
                PingPassthroughMode::Players => {
                    if backend_payload.players.is_some() {
                        payload.players = backend_payload.players;
                    }
                }
                PingPassthroughMode::Description => {
                    payload.description = backend_payload.description;
                }
                PingPassthroughMode::All => {
                    payload = backend_payload;
                }
            }
        }

        let resp = StatusResponse::from_payload(&payload).ok()?;
        let mut buf = BytesMut::with_capacity(256);
        encode_packet(&resp, &mut buf).ok()?;
        let frozen = buf.freeze();

        if cfg.ping_passthrough == PingPassthroughMode::None
            && cfg.motds.is_empty()
            && !cfg.sample_players_in_ping
        {
            // Only publish if the config epoch hasn't moved mid-build.
            if self.config_epoch.load(Ordering::Relaxed) == epoch {
                let mut cache = lock_recover(&self.status_cache, "status_cache");
                if cache.len() >= 16 && !cache.contains_key(&client_protocol) {
                    cache.clear();
                }
                cache.insert(
                    client_protocol,
                    Arc::new(CachedStatus {
                        online_count: current_online,
                        epoch,
                        restarting,
                        encoded_frame: frozen.clone(),
                    }),
                );
            }
        }

        Some(frozen)
    }

    async fn fetch_passthrough_status(
        &self,
        cfg: &ProxyConfig,
        client_protocol: i32,
    ) -> Option<StatusPayload> {
        let target = cfg.backend_addr.or_else(|| {
            cfg.try_servers
                .iter()
                .find_map(|n| cfg.servers.get(n).copied())
        })?;
        let connect_timeout = cfg.connect_timeout;
        self.passthrough_cache
            .get_or_fetch(client_protocol, || async move {
                Self::fetch_passthrough_from_backend(target, client_protocol, connect_timeout).await
            })
            .await
            .map(|cached| cached.payload.clone())
    }

    /// One backend status-ping round trip (handshake + status request).
    async fn fetch_passthrough_from_backend(
        target: SocketAddr,
        client_protocol: i32,
        connect_timeout: Duration,
    ) -> Option<StatusPayload> {
        let mut stream = timeout(connect_timeout, TcpStream::connect(target))
            .await
            .ok()?
            .ok()?;

        let mut out = BytesMut::with_capacity(64);
        encode_packet(
            &Handshake {
                protocol_version: VarInt(client_protocol),
                server_address: target.ip().to_string(),
                server_port: target.port(),
                next_state: ConnectionState::Status,
            },
            &mut out,
        )
        .ok()?;
        encode_packet(&StatusRequest, &mut out).ok()?;
        write_all_deadline(&mut stream, &out).await.ok()?;

        let mut in_buf = BytesMut::with_capacity(1024);
        let frame = timeout(
            connect_timeout,
            read_next_frame(&mut stream, &mut in_buf, FrameLimits::status_clientbound()),
        )
        .await
        .ok()?
        .ok()??;
        let resp = frame.decode_as::<StatusResponse>().ok()?;
        serde_json::from_str(&resp.json).ok()
    }
}

/// Authenticated (or offline) player identity established during `Login`.
#[derive(Debug, Clone)]
pub(super) struct PlayerIdentity {
    uuid: Uuid,
    username: String,
    properties: Vec<GameProfileProperty>,
}

/// Host length cap for the first handshake frame: 32 767 UTF-16 units when
/// legacy forwarding data or a handshake listener may occupy the host field,
/// the vanilla 255 otherwise.
fn handshake_host_limit(cfg: &ProxyConfig, handshake_hook: bool) -> usize {
    if handshake_hook
        || matches!(
            cfg.forwarding_mode,
            ForwardingMode::Legacy | ForwardingMode::BungeeGuard
        )
    {
        Handshake::MAX_FORWARDED_ADDRESS_LEN
    } else {
        Handshake::MAX_ADDRESS_LEN
    }
}

/// Handles a single incoming TCP connection from a Minecraft client.
pub async fn handle_connection(
    mut raw_client: TcpStream,
    mut peer_addr: SocketAddr,
    state: Arc<ProxyState>,
) {
    state.metrics.record_connection();

    let cfg = state.config.load();
    let radons = state.radons.load();

    // Long hosts are only legal when forwarding data or a handshake hook may
    // occupy the host field; otherwise the vanilla 255-unit cap applies.
    let host_limit = handshake_host_limit(&cfg, radons.has_handshake_hook());
    let handshake_max_frame = if host_limit > Handshake::MAX_ADDRESS_LEN {
        FrameLimits::handshake_forwarded().max_frame
    } else {
        FrameLimits::handshake().max_frame
    };

    let mut stack_buf = [0u8; 512];
    let mut filled = 0usize;
    let mut pos = 0usize;

    if cfg.haproxy_protocol {
        let trusted =
            cfg.haproxy_trusted_proxies.contains(&peer_addr.ip()) || cfg.haproxy_allow_untrusted;
        if !trusted {
            warn!(%peer_addr, "rejected HAProxy connection from untrusted peer");
            return;
        }
        match timeout(
            cfg.handshake_timeout,
            read_haproxy_peer(&mut raw_client, &mut stack_buf, &mut filled, peer_addr),
        )
        .await
        {
            Ok(Ok(real_addr)) => peer_addr = real_addr,
            Ok(Err(err)) => {
                debug!(%peer_addr, %err, "invalid HAProxy PROXY header");
                return;
            }
            Err(_) => {
                debug!(%peer_addr, "timed out waiting for HAProxy PROXY header");
                return;
            }
        }
    }

    if cfg
        .banned_ips
        .contains(&crate::config::canonical_ip(peer_addr.ip()))
    {
        state
            .metrics
            .blocked_by_filter
            .fetch_add(1, Ordering::Relaxed);
        debug!(%peer_addr, "connection rejected: IP is banned");
        return;
    }

    let Some(_ip_guard) = state.ip_filter.try_acquire(peer_addr.ip()) else {
        state
            .metrics
            .blocked_by_filter
            .fetch_add(1, Ordering::Relaxed);
        debug!(%peer_addr, "connection rejected by IP filter / rate limiter");
        return;
    };

    let _ = raw_client.set_nodelay(true);
    let mut client = EncryptedStream::new(raw_client);

    let first_frame = match timeout(
        cfg.handshake_timeout,
        read_stack_frame(
            &mut client,
            &mut stack_buf,
            &mut filled,
            handshake_max_frame,
        ),
    )
    .await
    {
        Ok(Ok(StackFrame::Ready {
            id,
            payload_start,
            frame_end,
        })) => {
            pos = frame_end;
            Some((id, &stack_buf[payload_start..frame_end]))
        }
        Ok(Ok(StackFrame::Eof)) => {
            debug!(%peer_addr, "client disconnected before handshake");
            return;
        }
        Ok(Ok(StackFrame::TooLarge)) => None,
        Ok(Err(err)) => {
            debug!(%peer_addr, %err, "invalid handshake frame");
            return;
        }
        Err(_) => {
            debug!(%peer_addr, "handshake timed out");
            return;
        }
    };

    if let Some((frame_id, payload)) = first_frame {
        if frame_id != Handshake::ID {
            debug!(%peer_addr, id = frame_id, "expected Handshake packet");
            return;
        }

        // The stack fast path bypasses only handshake hooks: loaded radons
        // that never export `radon_on_handshake` must not disable it.
        if !radons.has_handshake_hook() {
            match Handshake::peek_intent_with_limit(payload, host_limit) {
                Ok(HandshakeIntent::Status) => {
                    let mut peek = payload;
                    let client_protocol =
                        VarInt::decode(&mut peek).map_or(PROTOCOL_VERSION, |v| v.0);
                    let _ = timeout(
                        cfg.handshake_timeout,
                        handle_status_stack(
                            &mut client,
                            &mut stack_buf,
                            &mut pos,
                            &mut filled,
                            peer_addr,
                            client_protocol,
                            &state,
                            &cfg,
                        ),
                    )
                    .await;
                    return;
                }
                // Transfer enters Login like a plain login; the intent is
                // preserved later when replaying the handshake to a backend.
                Ok(HandshakeIntent::Login | HandshakeIntent::Transfer) => {}
                Err(err) => {
                    debug!(%peer_addr, %err, "failed to decode Handshake");
                    return;
                }
            }
        }
    }

    let mut read_buf = BytesMut::with_capacity(4096);
    let (handshake, handshake_intent): (Handshake, HandshakeIntent) =
        if let Some((frame_id, mut payload)) = first_frame {
            if frame_id != Handshake::ID {
                debug!(%peer_addr, id = frame_id, "expected Handshake packet");
                return;
            }
            if pos < filled {
                read_buf.extend_from_slice(&stack_buf[pos..filled]);
            }
            match Handshake::decode_body_with_intent(&mut payload, host_limit) {
                Ok(decoded) => decoded,
                Err(err) => {
                    debug!(%peer_addr, %err, "failed to decode Handshake");
                    return;
                }
            }
        } else {
            read_buf.extend_from_slice(&stack_buf[..filled]);
            let handshake_frame = match timeout(
                cfg.handshake_timeout,
                read_next_frame(&mut client, &mut read_buf, handshake_max_frame),
            )
            .await
            {
                Ok(Ok(Some(frame))) => frame,
                Ok(Ok(None)) => {
                    debug!(%peer_addr, "client disconnected before handshake");
                    return;
                }
                Ok(Err(err)) => {
                    debug!(%peer_addr, %err, "invalid handshake frame");
                    return;
                }
                Err(_) => {
                    debug!(%peer_addr, "handshake timed out");
                    return;
                }
            };

            if handshake_frame.id != Handshake::ID {
                debug!(%peer_addr, id = handshake_frame.id, "expected Handshake packet");
                return;
            }

            let mut payload = handshake_frame.payload;
            match Handshake::decode_body_with_intent(&mut payload, host_limit) {
                Ok(decoded) => decoded,
                Err(err) => {
                    debug!(%peer_addr, %err, "failed to decode Handshake");
                    return;
                }
            }
        };

    let mut target_backend = resolve_forced_host(&handshake.server_address, &cfg)
        .map(|(_, addr)| addr)
        .or(cfg.backend_addr);
    if radons.has_handshake_hook() {
        let ctx = RadonContext {
            peer_addr,
            online_players: state.online_players.load(Ordering::Relaxed),
        };
        match radons.dispatch_handshake(ctx, &handshake) {
            RadonAction::Continue => {}
            RadonAction::RouteTo(addr) => target_backend = Some(addr),
            RadonAction::Deny(reason) => {
                state
                    .metrics
                    .blocked_by_radon
                    .fetch_add(1, Ordering::Relaxed);
                if handshake.next_state == ConnectionState::Login {
                    send_login_disconnect(&mut client, &reason, None).await;
                }
                return;
            }
        }
    }

    match handshake.next_state {
        ConnectionState::Status => {
            let _ = timeout(
                cfg.handshake_timeout,
                handle_status(
                    &mut client,
                    &mut read_buf,
                    peer_addr,
                    handshake.protocol_version.0,
                    &state,
                    &cfg,
                ),
            )
            .await;
        }
        ConnectionState::Login => {
            handle_login(
                client,
                read_buf,
                peer_addr,
                &handshake,
                handshake_intent,
                target_backend,
                &state,
                &cfg,
                &radons,
            )
            .await;
        }
        other => {
            debug!(%peer_addr, state = %other, "unsupported post-handshake state");
        }
    }
}

async fn handle_status(
    client: &mut EncryptedStream,
    read_buf: &mut BytesMut,
    peer_addr: SocketAddr,
    client_protocol: i32,
    state: &ProxyState,
    cfg: &ProxyConfig,
) {
    loop {
        let Ok(Some(frame)) =
            read_next_frame(client, read_buf, FrameLimits::status_serverbound()).await
        else {
            return;
        };

        match frame.id {
            StatusRequest::ID => {
                state.metrics.record_status_ping();
                let Some(encoded) = state.status_frame(cfg, client_protocol).await else {
                    return;
                };
                if write_all_deadline(client, &encoded).await.is_err() {
                    return;
                }
                debug!(%peer_addr, "sent StatusResponse");
            }
            PingRequest::ID => {
                let Ok(ping) = frame.decode_as::<PingRequest>() else {
                    return;
                };
                let ts = ping.timestamp.to_be_bytes();
                let pong_frame: [u8; 10] = [
                    0x09,
                    PongResponse::ID as u8,
                    ts[0],
                    ts[1],
                    ts[2],
                    ts[3],
                    ts[4],
                    ts[5],
                    ts[6],
                    ts[7],
                ];
                let _ = write_all_deadline(client, &pong_frame).await;
                debug!(%peer_addr, "sent PongResponse");
                return;
            }
            other => {
                debug!(%peer_addr, id = other, "unexpected packet in Status state");
                return;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn read_stack_frame<S: AsyncRead + Unpin>(
    stream: &mut S,
    buf: &mut [u8],
    filled: &mut usize,
    max_packet_size: usize,
) -> Result<StackFrame> {
    loop {
        if *filled > 0 {
            match rad_core::packet::limits::peek_frame_length(&buf[..*filled], max_packet_size)? {
                Some((frame_len, header_len)) => {
                    let frame_end = header_len + frame_len;
                    if frame_end > buf.len() {
                        return Ok(StackFrame::TooLarge);
                    }
                    if *filled >= frame_end {
                        let mut frame_slice = &buf[header_len..frame_end];
                        let id = VarInt::decode(&mut frame_slice)?.0;
                        let payload_start = frame_end - frame_slice.len();
                        return Ok(StackFrame::Ready {
                            id,
                            payload_start,
                            frame_end,
                        });
                    }
                }
                None => {
                    if *filled == buf.len() {
                        return Ok(StackFrame::TooLarge);
                    }
                }
            }
        }

        let n = stream.read(&mut buf[*filled..]).await?;
        if n == 0 {
            return Ok(StackFrame::Eof);
        }
        *filled += n;
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_status_stack(
    client: &mut EncryptedStream,
    buf: &mut [u8],
    pos: &mut usize,
    filled: &mut usize,
    peer_addr: SocketAddr,
    client_protocol: i32,
    state: &ProxyState,
    cfg: &ProxyConfig,
) {
    loop {
        if *pos > 0 {
            let rem = *filled - *pos;
            if rem > 0 {
                buf.copy_within(*pos..*filled, 0);
            }
            *filled = rem;
            *pos = 0;
        }

        let Ok(StackFrame::Ready {
            id,
            payload_start,
            frame_end,
        }) = read_stack_frame(
            client,
            buf,
            filled,
            FrameLimits::status_serverbound().max_frame,
        )
        .await
        else {
            return;
        };
        *pos = frame_end;

        match id {
            StatusRequest::ID => {
                state.metrics.record_status_ping();
                let Some(encoded) = state.status_frame(cfg, client_protocol).await else {
                    return;
                };
                if write_all_deadline(client, &encoded).await.is_err() {
                    return;
                }
                debug!(%peer_addr, "sent StatusResponse");
            }
            PingRequest::ID => {
                let mut payload = &buf[payload_start..frame_end];
                let Ok(ping) = PingRequest::decode_body(&mut payload) else {
                    return;
                };
                let ts = ping.timestamp.to_be_bytes();
                let pong_frame: [u8; 10] = [
                    0x09,
                    PongResponse::ID as u8,
                    ts[0],
                    ts[1],
                    ts[2],
                    ts[3],
                    ts[4],
                    ts[5],
                    ts[6],
                    ts[7],
                ];
                let _ = write_all_deadline(client, &pong_frame).await;
                debug!(%peer_addr, "sent PongResponse");
                return;
            }
            other => {
                debug!(%peer_addr, id = other, "unexpected packet in Status state");
                return;
            }
        }
    }
}

/// Reads bytes from `stream` into `buf` until one complete [`RawPacket`] frame is decoded.
async fn read_next_frame<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    buf: &mut BytesMut,
    limits: impl Into<FrameLimits>,
) -> Result<Option<RawPacket>> {
    read_next_frame_with_compression(stream, buf, limits, None).await
}

async fn read_next_frame_with_compression<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    buf: &mut BytesMut,
    limits: impl Into<FrameLimits>,
    compression: Option<CompressionConfig>,
) -> Result<Option<RawPacket>> {
    let limits = limits.into();
    loop {
        // Validate the length prefix (<= 3 bytes, positive, within the
        // state limit) from buffered bytes before reading the body.
        if buf.len() >= rad_core::packet::limits::MAX_FRAME_LENGTH_PREFIX_BYTES {
            limits.check_prefix(buf)?;
        }
        if !buf.is_empty()
            && let Some(frame) = decode_frame_with_compression(buf, limits.max_frame, compression)?
        {
            return Ok(Some(frame));
        }
        let n = stream.read_buf(buf).await?;
        if n == 0 {
            return Ok(None);
        }
    }
}

/// Returns `Some(limbo_server)` when a held player has waited at least
/// `limbo_after_secs`. Used by the join-hold and restart-hold loops in
/// login.rs to escalate a long-held player to the configured limbo
/// backend instead of holding until the client times out (plan 10.2).
pub(crate) fn should_escalate_to_limbo(elapsed: Duration, cfg: &ProxyConfig) -> Option<&str> {
    if !cfg.limbo_server.is_empty() && elapsed >= Duration::from_secs(cfg.limbo_after_secs) {
        Some(cfg.limbo_server.as_str())
    } else {
        None
    }
}

/// Tracks each player's loaded resource-pack `(Uuid, hash)` to deduplicate reconnects.
#[derive(Debug, Default)]
#[allow(dead_code)]
pub(crate) struct ResourcePackCache {
    loaded: Mutex<HashMap<Uuid, String>>,
}

#[allow(dead_code)]
impl ResourcePackCache {
    pub(crate) fn record_loaded(&self, pack_id: Uuid, hash: String) {
        lock_recover(&self.loaded, "resource pack cache").insert(pack_id, hash);
    }

    pub(crate) fn is_already_loaded(&self, pack_id: Uuid, hash: &str) -> bool {
        lock_recover(&self.loaded, "resource pack cache")
            .get(&pack_id)
            .is_some_and(|h| h == hash)
    }

    pub(crate) fn remove(&self, pack_id: Uuid) {
        lock_recover(&self.loaded, "resource pack cache").remove(&pack_id);
    }
}

/// Formats the server-list `version.name` label as `"RadProxy <version>"`.
pub(crate) fn format_status_version_name(
    advertised_protocol: i32,
    passthrough_name: Option<&str>,
) -> String {
    let pv = rad_core::protocol::version::ProtocolVersion::from(advertised_protocol);
    if pv.is_known() {
        return format!("RadProxy {}", pv.name());
    }
    if let Some(raw) = passthrough_name
        && let Some(ver) = raw
            .split_whitespace()
            .rev()
            .find(|tok| tok.bytes().next().is_some_and(|b| b.is_ascii_digit()))
    {
        return format!("RadProxy {ver}");
    }
    format!("RadProxy {}", rad_core::MINECRAFT_VERSION)
}
