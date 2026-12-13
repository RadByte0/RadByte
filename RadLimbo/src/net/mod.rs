//! Connection lifecycle handler for `RadLimbo`.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use bytes::{BufMut, BytesMut};
use rad_core::codec::{DEFAULT_MAX_PACKET_SIZE, decode_frame, encode_packet};
use rad_core::forwarding::{VELOCITY_FORWARDING_CHANNEL, decode_velocity_forwarding};
use rad_core::nbt::NbtTag;
use rad_core::packet::Packet;
use rad_core::packet::configuration::{
    AcknowledgeFinishConfiguration, ClientboundKnownPacks, ConfigClientboundPluginMessage,
    FinishConfiguration, KnownPack, RegistryData,
};
use rad_core::packet::handshake::Handshake;
use rad_core::packet::login::{
    LoginAcknowledged, LoginDisconnect, LoginPluginRequest, LoginPluginResponse, LoginStart,
    LoginSuccess,
};
use rad_core::packet::play::{
    ChatCommand, ConfirmTeleportation, GameEvent, KeepAliveClientbound, KeepAliveServerbound,
    PlayClientboundPluginMessage, PlayLogin, SetChunkCacheCenter, SetDefaultSpawnPosition,
    SynchronizePlayerPosition,
};
use rad_core::packet::status::{PingRequest, PongResponse, StatusRequest, StatusResponse};
use rad_core::registry_provider::RegistryProvider;
use rad_core::state::ConnectionState;
use rad_core::text::TextComponent;
use rad_core::types::{BlockPos, VarInt, write_string};
use rad_core::{MINECRAFT_VERSION, PROTOCOL_VERSION};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::{interval, timeout};
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::config::{LimboConfig, LimboForwardingMode};

/// Shared runtime state for `RadLimbo`.
pub struct LimboState {
    /// Active configuration (hot-reloadable).
    pub config: arc_swap::ArcSwap<LimboConfig>,
    /// Per-boot server session UUID sent in `login_finished`.
    pub server_session_id: Uuid,
    /// Number of players currently inside the Limbo Play state.
    pub online_players: AtomicUsize,
    /// Total TCP connections handled since boot.
    pub total_connections: AtomicU64,
    /// Total status ping requests served since boot.
    pub status_pings: AtomicU64,
    /// Optional registry/tag provider for Configuration state.
    pub registry_provider: Option<Arc<dyn RegistryProvider>>,
    /// Single-entry cache of the encoded Status response JSON (plan
    /// 10.7), keyed by every dynamic field in the response.
    status_cache: std::sync::Mutex<Option<(StatusCacheKey, Arc<str>)>>,
}

/// Cache key for the encoded Status JSON: every dynamic field that
/// appears in the response (online count, max players, MOTD, favicon).
/// Version name/protocol are compile-time constants, so they are
/// excluded; a config reload changes MOTD/max/favicon and so misses.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StatusCacheKey {
    online: usize,
    max_players: i32,
    motd: String,
    favicon: Option<String>,
}

impl LimboState {
    /// Creates a new [`LimboState`] without a registry provider.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn new(config: LimboConfig) -> Self {
        Self::with_registry_provider(config, None)
    }

    /// Creates a new [`LimboState`] with an optional [`RegistryProvider`].
    #[must_use]
    pub fn with_registry_provider(
        config: LimboConfig,
        registry_provider: Option<Arc<dyn RegistryProvider>>,
    ) -> Self {
        let boot_seed = format!(
            "radlimbo:{}:{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        );
        Self {
            config: arc_swap::ArcSwap::from_pointee(config),
            server_session_id: Uuid::new_v3(&Uuid::NAMESPACE_OID, boot_seed.as_bytes()),
            online_players: AtomicUsize::new(0),
            total_connections: AtomicU64::new(0),
            status_pings: AtomicU64::new(0),
            registry_provider,
            status_cache: std::sync::Mutex::new(None),
        }
    }

    /// Returns the cached encoded Status JSON for `(cfg, online)`,
    /// rebuilding the `serde_json` value only on a key mismatch
    /// (online-count change or config reload).
    pub fn cached_status_json(&self, cfg: &LimboConfig, online: usize) -> Arc<str> {
        {
            let cache = self
                .status_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((key, json)) = cache.as_ref()
                && key.online == online
                && key.max_players == cfg.max_players
                && key.motd == cfg.motd
                && key.favicon == cfg.favicon
            {
                return Arc::clone(json);
            }
        }
        let mut payload_obj = json!({
            "version": { "name": MINECRAFT_VERSION, "protocol": PROTOCOL_VERSION },
            "players": { "max": cfg.max_players, "online": online },
            "description": { "text": cfg.motd },
        });
        if let Some(ref fav) = cfg.favicon {
            payload_obj["favicon"] = json!(fav);
        }
        let json: Arc<str> = Arc::from(payload_obj.to_string().as_str());
        let key = StatusCacheKey {
            online,
            max_players: cfg.max_players,
            motd: cfg.motd.clone(),
            favicon: cfg.favicon.clone(),
        };
        *self
            .status_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((key, Arc::clone(&json)));
        json
    }

    /// Returns a lock-free guard to the active [`LimboConfig`].
    #[must_use]
    pub fn current_config(&self) -> arc_swap::Guard<Arc<LimboConfig>> {
        self.config.load()
    }

    /// Reloads runtime-safe configuration fields from `path`.
    pub fn reload_from_disk(&self, path: &std::path::Path) -> Result<(), String> {
        let new_cfg = LimboConfig::load_or_create(path)?;
        self.config.store(Arc::new(new_cfg));
        Ok(())
    }
}

struct OnlineGuard<'a> {
    counter: &'a AtomicUsize,
}

impl Drop for OnlineGuard<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Atomically claims one player slot if `counter` is below `max_players`.
///
/// Uses a CAS loop so concurrent logins cannot both claim the last slot.
/// The returned guard releases the slot (decrements `counter`) on drop,
/// i.e. when the connection task ends for any reason.
fn try_claim_player_slot<'a>(
    counter: &'a AtomicUsize,
    max_players: usize,
) -> Option<OnlineGuard<'a>> {
    let max_players = max_players.max(1);
    let mut current = counter.load(Ordering::Acquire);
    loop {
        if current >= max_players {
            return None;
        }
        match counter.compare_exchange_weak(
            current,
            current + 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return Some(OnlineGuard { counter }),
            Err(actual) => current = actual,
        }
    }
}

/// Handles a single accepted TCP connection to `RadLimbo`.
pub async fn handle_connection(
    mut stream: TcpStream,
    peer_addr: SocketAddr,
    state: Arc<LimboState>,
) {
    let _ = stream.set_nodelay(true);
    state.total_connections.fetch_add(1, Ordering::Relaxed);
    let mut read_buf = BytesMut::with_capacity(4096);
    let max_packet = state
        .current_config()
        .max_packet_size
        .max(DEFAULT_MAX_PACKET_SIZE);

    let hs = match timeout(
        Duration::from_secs(5),
        read_typed_packet::<Handshake>(&mut stream, &mut read_buf, max_packet),
    )
    .await
    {
        Ok(Some(hs)) => hs,
        _ => return,
    };

    match hs.next_state {
        ConnectionState::Status => handle_status(&mut stream, &mut read_buf, &state).await,
        ConnectionState::Login => {
            handle_login_and_play(&mut stream, &mut read_buf, peer_addr, &hs, &state).await;
        }
        ConnectionState::Handshaking | ConnectionState::Configuration | ConnectionState::Play => {}
    }
}

async fn handle_status(stream: &mut TcpStream, read_buf: &mut BytesMut, state: &LimboState) {
    let cfg = state.current_config();
    let max_packet = cfg.max_packet_size;
    if timeout(
        Duration::from_secs(5),
        read_typed_packet::<StatusRequest>(stream, read_buf, max_packet),
    )
    .await
    .ok()
    .flatten()
    .is_none()
    {
        return;
    }

    state.status_pings.fetch_add(1, Ordering::Relaxed);
    let online = state.online_players.load(Ordering::Relaxed);
    let payload = state.cached_status_json(&cfg, online);

    if send_packet(
        stream,
        &StatusResponse {
            json: payload.to_string(),
        },
    )
    .await
    .is_err()
    {
        return;
    }

    if let Ok(Some(ping)) = timeout(
        Duration::from_secs(5),
        read_typed_packet::<PingRequest>(stream, read_buf, max_packet),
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

async fn handle_login_and_play(
    stream: &mut TcpStream,
    read_buf: &mut BytesMut,
    peer_addr: SocketAddr,
    hs: &Handshake,
    state: &LimboState,
) {
    let cfg = state.current_config();
    let login_start = match timeout(
        Duration::from_secs(10),
        read_typed_packet::<LoginStart>(stream, read_buf, cfg.max_packet_size),
    )
    .await
    {
        Ok(Some(pkt)) => pkt,
        _ => return,
    };

    let (player_uuid, username) =
        match verify_forwarding(stream, read_buf, hs, &login_start, &cfg).await {
            Ok(identity) => identity,
            Err(reason) => {
                warn!(%peer_addr, player = %login_start.username, %reason, "rejected limbo login");
                let json_reason = TextComponent::text(reason)
                    .to_json()
                    .unwrap_or_else(|_| format!(r#"{{"text":"{reason}"}}"#));
                let _ = send_packet(
                    stream,
                    &LoginDisconnect {
                        reason_json: json_reason,
                    },
                )
                .await;
                return;
            }
        };

    // Claim a player slot before LoginSuccess/Configuration/Play so
    // concurrent logins cannot race past `max_players` while in flight.
    // The guard lives in this frame (across `run_play`) and releases the
    // slot on disconnect or any early return below.
    let max_players = usize::try_from(cfg.max_players.max(1)).unwrap_or(usize::MAX);
    let _online_guard = match try_claim_player_slot(&state.online_players, max_players) {
        Some(guard) => guard,
        None => {
            warn!(%peer_addr, player = %username, max_players, "rejected limbo login: server full");
            let reason = "The server is full!";
            let json_reason = TextComponent::text(reason)
                .to_json()
                .unwrap_or_else(|_| format!(r#"{{"text":"{reason}"}}"#));
            let _ = send_packet(
                stream,
                &LoginDisconnect {
                    reason_json: json_reason,
                },
            )
            .await;
            return;
        }
    };

    if send_packet(
        stream,
        &LoginSuccess {
            uuid: player_uuid,
            username: username.clone(),
            properties: Vec::new(),
            session_id: state.server_session_id,
        },
    )
    .await
    .is_err()
    {
        return;
    }

    // Wait for client's LoginAcknowledged (0x03) to enter Configuration.
    if timeout(
        Duration::from_secs(10),
        read_typed_packet::<LoginAcknowledged>(stream, read_buf, cfg.max_packet_size),
    )
    .await
    .ok()
    .flatten()
    .is_none()
    {
        return;
    }

    if !run_configuration(stream, read_buf, &cfg, state.registry_provider.as_deref()).await {
        return;
    }

    run_play(stream, read_buf, peer_addr, &username, state).await;
}

async fn verify_forwarding(
    stream: &mut TcpStream,
    read_buf: &mut BytesMut,
    hs: &Handshake,
    login_start: &LoginStart,
    cfg: &LimboConfig,
) -> Result<(Uuid, String), &'static str> {
    match cfg.forwarding_mode {
        // Direct (no-forwarding) mode: never trust the client-supplied
        // UUID in LoginStart — derive the offline UUID from the username,
        // exactly like RadServer (`rad_core::crypto::offline_player_uuid`).
        LimboForwardingMode::None => Ok((
            rad_core::crypto::offline_player_uuid(&login_start.username),
            login_start.username.clone(),
        )),
        LimboForwardingMode::Legacy => parse_legacy_handshake(&hs.server_address, None)
            .map(|uuid| (uuid, login_start.username.clone())),
        LimboForwardingMode::BungeeGuard => {
            let token = std::str::from_utf8(&cfg.forwarding_secret).unwrap_or("");
            parse_legacy_handshake(&hs.server_address, Some(token))
                .map(|uuid| (uuid, login_start.username.clone()))
        }
        LimboForwardingMode::Modern => {
            let req = LoginPluginRequest {
                message_id: VarInt(1),
                channel: VELOCITY_FORWARDING_CHANNEL.into(),
                data: Vec::new(),
            };
            if send_packet(stream, &req).await.is_err() {
                return Err("Failed to send Velocity forwarding request");
            }
            let resp = timeout(
                Duration::from_secs(5),
                read_typed_packet::<LoginPluginResponse>(stream, read_buf, cfg.max_packet_size),
            )
            .await
            .ok()
            .flatten()
            .ok_or("Timed out waiting for Velocity forwarding response")?;
            if !resp.successful || resp.message_id.0 != 1 {
                return Err("Proxy did not provide Velocity forwarding data");
            }
            let fwd = decode_velocity_forwarding(&resp.data, &cfg.forwarding_secret)
                .map_err(|_| "Invalid Velocity forwarding signature")?;
            Ok((fwd.uuid, fwd.username))
        }
    }
}

/// Constant-time byte-slice equality for secrets (plan 2.8).
/// Length mismatch returns `false` immediately (token lengths are not
/// secret); equal-length inputs are compared without early exit.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

fn parse_legacy_handshake(
    server_address: &str,
    required_bungeeguard_token: Option<&str>,
) -> Result<Uuid, &'static str> {
    let parts: Vec<&str> = server_address.split('\0').collect();
    if parts.len() < 3 {
        return Err("Missing legacy forwarding data in Handshake");
    }
    let uuid = Uuid::parse_str(parts[2]).map_err(|_| "Invalid forwarded UUID")?;
    if let Some(expected_token) = required_bungeeguard_token {
        let props_json = parts.get(3).ok_or("Missing BungeeGuard properties")?;
        let props: Vec<serde_json::Value> =
            serde_json::from_str(props_json).map_err(|_| "Invalid BungeeGuard JSON")?;
        let has_valid_token = props.iter().any(|p| {
            p.get("name").and_then(|v| v.as_str()) == Some("bungeeguard-token")
                && p.get("value")
                    .and_then(|v| v.as_str())
                    .is_some_and(|v| ct_eq(v.as_bytes(), expected_token.as_bytes()))
        });
        if !has_valid_token {
            return Err("Invalid BungeeGuard token");
        }
    }
    Ok(uuid)
}

async fn run_configuration(
    stream: &mut TcpStream,
    read_buf: &mut BytesMut,
    cfg: &LimboConfig,
    registry_provider: Option<&dyn RegistryProvider>,
) -> bool {
    let mut batch = BytesMut::with_capacity(1024);

    let mut brand_payload = BytesMut::new();
    if write_string(&mut brand_payload, &cfg.brand, 32_767).is_err() {
        return false;
    }
    if encode_packet(
        &ConfigClientboundPluginMessage {
            channel: "minecraft:brand".into(),
            data: brand_payload.to_vec(),
        },
        &mut batch,
    )
    .is_err()
    {
        return false;
    }

    if encode_packet(
        &ClientboundKnownPacks {
            packs: vec![KnownPack {
                namespace: "minecraft".into(),
                id: "core".into(),
                version: MINECRAFT_VERSION.into(),
            }],
        },
        &mut batch,
    )
    .is_err()
    {
        return false;
    }

    if stream.write_all(&batch).await.is_err() {
        return false;
    }
    batch.clear();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let client_has_core = loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let frame = match timeout(
            remaining,
            read_raw_frame(stream, read_buf, cfg.max_packet_size),
        )
        .await
        {
            Ok(Some(frame)) => frame,
            _ => return false,
        };
        if frame.id == rad_core::packet::configuration::ServerboundKnownPacks::ID {
            let Ok(known) =
                frame.decode_as::<rad_core::packet::configuration::ServerboundKnownPacks>()
            else {
                return false;
            };
            break known.packs.iter().any(|p| {
                p.namespace == "minecraft" && p.id == "core" && p.version == MINECRAFT_VERSION
            });
        }
    };

    let registries = if client_has_core {
        RegistryData::minimal_vanilla_26_3()
    } else {
        RegistryData::minimal_fallback_nbt_26_3()
    };
    for reg in &registries {
        if encode_packet(reg, &mut batch).is_err() {
            return false;
        }
    }

    let Some(provider) = registry_provider else {
        tracing::warn!("missing configuration tag provider; refusing configuration handshake");
        return false;
    };
    let tags = match rad_core::packet::configuration::ConfigUpdateTags::for_registries_with_provider(
        &registries,
        provider,
    ) {
        Ok(tags) => tags,
        Err(rad_core::registry_provider::RegistryProviderError::MissingData(reason)) => {
            tracing::warn!(
                reason = %reason,
                "configuration tags not packaged in version data; sending minimal empty update_tags"
            );
            rad_core::packet::configuration::ConfigUpdateTags {
                registries: Vec::new(),
            }
        }
        Err(err) => {
            tracing::warn!(error = %err, "configuration tag tables invalid; refusing configuration handshake");
            return false;
        }
    };
    if encode_packet(&tags, &mut batch).is_err() {
        return false;
    }

    if encode_packet(&FinishConfiguration, &mut batch).is_err() {
        return false;
    }

    if stream.write_all(&batch).await.is_err() {
        return false;
    }

    // Drain ClientInformation / PluginMessages until AcknowledgeFinishConfiguration.
    let mut detected_lang = rad_core::i18n::ClientLang::En;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let frame = match timeout(
            remaining,
            read_raw_frame(stream, read_buf, cfg.max_packet_size),
        )
        .await
        {
            Ok(Some(frame)) => frame,
            _ => return false,
        };
        if frame.id == 0x00
            && let Some(loc) = rad_core::i18n::decode_client_locale(&frame.payload)
        {
            detected_lang = rad_core::i18n::ClientLang::from_locale(&loc);
        } else if frame.id == AcknowledgeFinishConfiguration::ID {
            let _ = detected_lang;
            return true;
        }
    }
}

async fn run_play(
    stream: &mut TcpStream,
    read_buf: &mut BytesMut,
    peer_addr: SocketAddr,
    username: &str,
    state: &LimboState,
) {
    let cfg = state.current_config();
    // The player slot was already claimed in `handle_login_and_play`
    // (before LoginSuccess); its guard is held by the caller frame for
    // the whole of this call and releases the slot on return.
    info!(%peer_addr, %username, "player entered RadLimbo");

    let mut batch = BytesMut::with_capacity(1024);
    let play_login = PlayLogin {
        entity_id: 1,
        is_hardcore: false,
        dimension_names: vec!["minecraft:overworld".into()],
        max_players: VarInt(cfg.max_players),
        view_distance: VarInt(cfg.view_distance),
        simulation_distance: VarInt(cfg.view_distance),
        reduced_debug_info: false,
        enable_respawn_screen: false,
        do_limited_crafting: false,
        dimension_type: VarInt(0),
        dimension_name: "minecraft:overworld".into(),
        hashed_seed: 0,
        game_mode: cfg.game_mode,
        previous_game_mode: -1,
        is_debug: false,
        is_flat: true,
        portal_cooldown: VarInt(0),
        sea_level: VarInt(64),
        online_mode: false,
        enforces_secure_chat: false,
    };
    if encode_packet(&play_login, &mut batch).is_err() {
        return;
    }
    if encode_packet(
        &SetChunkCacheCenter {
            chunk_x: VarInt(0),
            chunk_z: VarInt(0),
        },
        &mut batch,
    )
    .is_err()
    {
        return;
    }
    if encode_packet(
        &SetDefaultSpawnPosition {
            dimension_name: "minecraft:overworld".into(),
            location: BlockPos::new(cfg.spawn_x as i32, cfg.spawn_y as i32, cfg.spawn_z as i32),
            yaw: 0.0,
            pitch: 0.0,
        },
        &mut batch,
    )
    .is_err()
    {
        return;
    }
    if encode_packet(
        &GameEvent {
            event: GameEvent::START_WAITING_FOR_CHUNKS,
            value: 0.0,
        },
        &mut batch,
    )
    .is_err()
    {
        return;
    }
    if encode_packet(
        &SynchronizePlayerPosition {
            teleport_id: VarInt(1),
            x: cfg.spawn_x,
            y: cfg.spawn_y,
            z: cfg.spawn_z,
            vx: 0.0,
            vy: 0.0,
            vz: 0.0,
            yaw: 0.0,
            pitch: 0.0,
            flags: 0,
        },
        &mut batch,
    )
    .is_err()
    {
        return;
    }

    if stream.write_all(&batch).await.is_err() {
        return;
    }

    let mut ka_ticker = interval(cfg.keep_alive_interval);
    ka_ticker.tick().await;
    let ka_timeout = cfg.keep_alive_interval.saturating_mul(2);
    let mut keep_alive_seq: i64 = 1;
    let mut pending_ka: Option<(i64, tokio::time::Instant)> = None;
    let mut detected_lang = rad_core::i18n::ClientLang::En;
    let mut lang_override: Option<rad_core::i18n::ClientLang> = None;

    loop {
        let ka_deadline = async {
            match pending_ka {
                Some((_, sent_at)) => tokio::time::sleep_until(sent_at + ka_timeout).await,
                None => std::future::pending::<()>().await,
            }
        };

        tokio::select! {
            _ = ka_deadline => {
                warn!(%username, "limbo keep-alive timed out");
                let _ = send_packet(stream, &rad_core::packet::play::PlayDisconnect {
                    reason: NbtTag::String("Timed out".into()),
                }).await;
                break;
            }
            _ = ka_ticker.tick() => {
                if pending_ka.is_none() {
                    keep_alive_seq = keep_alive_seq.wrapping_add(1);
                    if send_packet(stream, &KeepAliveClientbound { id: keep_alive_seq }).await.is_err() {
                        break;
                    }
                    pending_ka = Some((keep_alive_seq, tokio::time::Instant::now()));
                }
            }
            frame_opt = read_raw_frame(stream, read_buf, cfg.max_packet_size) => {
                let Some(frame) = frame_opt else { break; };
                if frame.id == KeepAliveServerbound::ID {
                    if let Ok(ka) = frame.decode_as::<KeepAliveServerbound>() {
                        match pending_ka {
                            Some((expected, _)) if ka.id == expected => {
                                pending_ka = None;
                                debug!(%username, id = ka.id, "limbo keep-alive ack");
                            }
                            Some((expected, _)) => {
                                warn!(%username, expected, got = ka.id, "limbo mismatched keep-alive id");
                                let _ = send_packet(stream, &rad_core::packet::play::PlayDisconnect {
                                    reason: NbtTag::String("Invalid keep-alive".into()),
                                }).await;
                                break;
                            }
                            None => {
                                warn!(%username, got = ka.id, "limbo unexpected keep-alive");
                                break;
                            }
                        }
                    }
                } else if frame.id == ConfirmTeleportation::ID {
                    let _ = frame.decode_as::<ConfirmTeleportation>();
                } else if frame.id == 0x0E
                    && let Some(loc) = rad_core::i18n::decode_client_locale(&frame.payload)
                {
                    detected_lang = rad_core::i18n::ClientLang::from_locale(&loc);
                } else if frame.id == ChatCommand::ID
                    && let Ok(cmd) = frame.decode_as::<ChatCommand>()
                {
                    let trimmed = cmd.command.trim();
                    let cur_lang = lang_override.unwrap_or(detected_lang);
                    if trimmed == "lang" || trimmed.starts_with("lang ") {
                        let arg = trimmed.strip_prefix("lang").unwrap_or("").trim();
                        let reply = if arg.is_empty() {
                            rad_core::i18n::translate(
                                cur_lang,
                                rad_core::i18n::ClientMsg::LangCurrent(cur_lang),
                            )
                        } else if arg.eq_ignore_ascii_case("auto") {
                            lang_override = None;
                            rad_core::i18n::translate(
                                detected_lang,
                                rad_core::i18n::ClientMsg::LangAuto(detected_lang),
                            )
                        } else if let Some(new_lang) = rad_core::i18n::ClientLang::from_code(arg) {
                            lang_override = Some(new_lang);
                            rad_core::i18n::translate(
                                new_lang,
                                rad_core::i18n::ClientMsg::LangSet(new_lang),
                            )
                        } else {
                            rad_core::i18n::translate(cur_lang, rad_core::i18n::ClientMsg::LangUsage)
                        };
                        let chat = rad_core::packet::play::SystemChatMessage {
                            content: rad_core::nbt::NbtTag::String(reply),
                            overlay: false,
                        };
                        if send_packet(stream, &chat).await.is_err() {
                            break;
                        }
                    } else if trimmed.eq_ignore_ascii_case("help") {
                        let chat = rad_core::packet::play::SystemChatMessage {
                            content: rad_core::nbt::NbtTag::String(rad_core::i18n::translate(
                                cur_lang,
                                rad_core::i18n::ClientMsg::LimboHelp,
                            )),
                            overlay: false,
                        };
                        if send_packet(stream, &chat).await.is_err() {
                            break;
                        }
                    } else if (trimmed.eq_ignore_ascii_case("lobby")
                        || trimmed.eq_ignore_ascii_case("hub"))
                        && let Some(ref target) = cfg.reconnect_server
                    {
                        let mut data = BytesMut::new();
                        write_bungee_utf(&mut data, "Connect");
                        write_bungee_utf(&mut data, target);
                        let pkt = PlayClientboundPluginMessage {
                            channel: "bungeecord:main".into(),
                            data: data.to_vec(),
                        };
                        if send_packet(stream, &pkt).await.is_err() {
                            break;
                        }
                    }
                }
            }
        }
    }

    info!(%peer_addr, %username, "player left RadLimbo");
}

fn write_bungee_utf(buf: &mut BytesMut, s: &str) {
    let bytes = s.as_bytes();
    let len = u16::try_from(bytes.len()).unwrap_or(u16::MAX);
    buf.put_u16(len);
    buf.put_slice(&bytes[..usize::from(len)]);
}

async fn send_packet<P: Packet>(stream: &mut TcpStream, pkt: &P) -> std::io::Result<()> {
    let mut out = BytesMut::new();
    encode_packet(pkt, &mut out)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
    stream.write_all(&out).await
}

async fn read_raw_frame(
    stream: &mut TcpStream,
    buf: &mut BytesMut,
    max_packet: usize,
) -> Option<rad_core::codec::RawPacket> {
    let max_buf = max_packet.saturating_add(5);
    loop {
        match decode_frame(buf, max_packet) {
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

async fn read_typed_packet<P: Packet>(
    stream: &mut TcpStream,
    buf: &mut BytesMut,
    max_packet: usize,
) -> Option<P> {
    let frame = read_raw_frame(stream, buf, max_packet).await?;
    frame.decode_as::<P>().ok()
}

/// Pre-encoded chunk packet cache for void or static schematic worlds.
#[derive(Debug, Default)]
#[allow(dead_code)]
pub struct PrebakedChunkCache {
    chunks: std::sync::Mutex<std::collections::HashMap<(i32, i32), bytes::Bytes>>,
}

#[allow(dead_code)]
impl PrebakedChunkCache {
    /// Stores a pre-encoded chunk packet for `(chunk_x, chunk_z)`.
    pub fn insert(&self, chunk_x: i32, chunk_z: i32, encoded: bytes::Bytes) {
        self.chunks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert((chunk_x, chunk_z), encoded);
    }

    /// Returns a zero-copy `Bytes` handle to the pre-encoded chunk packet, if cached.
    #[must_use]
    pub fn get(&self, chunk_x: i32, chunk_z: i32) -> Option<bytes::Bytes> {
        self.chunks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&(chunk_x, chunk_z))
            .cloned()
    }

    /// Returns the number of cached chunks.
    #[must_use]
    pub fn len(&self) -> usize {
        self.chunks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Returns `true` if no chunks are cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// `RadAPI` v1 gate allowing a Radon to hold movement/chat until a player authenticates.
#[derive(Debug, Default)]
#[allow(dead_code)]
pub struct LimboRadonGate {
    authenticated: std::sync::Mutex<std::collections::HashSet<String>>,
}

#[allow(dead_code)]
impl LimboRadonGate {
    /// Returns the `RadAPI` v1 capability bitmask for `RadLimbo`.
    #[must_use]
    pub const fn capabilities() -> u32 {
        rad_api::v1::capabilities::LIMBO
    }

    /// Marks `username` as authenticated, allowing movement and chat.
    pub fn mark_authenticated(&self, username: &str) {
        self.authenticated
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(username.to_ascii_lowercase());
    }

    /// Returns `true` if `username` is authenticated.
    #[must_use]
    pub fn is_authenticated(&self, username: &str) -> bool {
        self.authenticated
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&username.to_ascii_lowercase())
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod slot_and_identity_tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn ct_eq_matches_only_identical_slices() {
        assert!(ct_eq(b"", b""));
        assert!(ct_eq(b"test-key", b"test-key"));
        assert!(!ct_eq(b"test-key", b"test-keX"));
        assert!(!ct_eq(b"Xest-key", b"test-key"));
        assert!(!ct_eq(b"test-key", b"test-ke"));
        assert!(!ct_eq(b"test-ke", b"test-key"));
        assert!(!ct_eq(b"", b"x"));
    }

    #[test]
    fn status_json_cache_hits_same_key_and_recomputes_on_change() {
        let cfg = LimboConfig::from_file_struct(crate::config::LimboConfigFile::default()).unwrap();
        let state = LimboState::new(cfg.clone());
        let first = state.cached_status_json(&cfg, 3);
        let second = state.cached_status_json(&cfg, 3);
        assert!(
            Arc::ptr_eq(&first, &second),
            "same key must reuse the cached Arc"
        );
        assert!(first.contains("\"online\":3"), "{first}");

        let third = state.cached_status_json(&cfg, 4);
        assert!(
            !Arc::ptr_eq(&first, &third),
            "changed online count must recompute"
        );
        assert!(third.contains("\"online\":4"), "{third}");

        let mut reloaded = cfg.clone();
        reloaded.motd = "Other MOTD".into();
        let fourth = state.cached_status_json(&reloaded, 4);
        assert!(
            !Arc::ptr_eq(&third, &fourth),
            "changed MOTD (config reload) must recompute"
        );
        assert!(fourth.contains("Other MOTD"), "{fourth}");
    }

    #[test]
    fn player_slot_claim_rejects_beyond_max_players() {
        let counter = AtomicUsize::new(0);
        let first = try_claim_player_slot(&counter, 2).expect("first slot");
        assert_eq!(counter.load(Ordering::Relaxed), 1);
        let second = try_claim_player_slot(&counter, 2).expect("second slot");
        assert_eq!(counter.load(Ordering::Relaxed), 2);

        // Third concurrent login exceeds max_players and is rejected
        // without mutating the counter.
        assert!(try_claim_player_slot(&counter, 2).is_none());
        assert_eq!(counter.load(Ordering::Relaxed), 2);

        // Releasing a slot (disconnect) admits a new login again.
        drop(first);
        assert_eq!(counter.load(Ordering::Relaxed), 1);
        let third = try_claim_player_slot(&counter, 2).expect("slot after release");
        assert_eq!(counter.load(Ordering::Relaxed), 2);
        drop(second);
        drop(third);
        assert_eq!(counter.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn none_forwarding_derives_offline_uuid_from_username_not_packet() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _client = TcpStream::connect(addr).await.unwrap();
        let (mut server_stream, _peer) = listener.accept().await.unwrap();

        let cfg = LimboConfig::from_file_struct(crate::config::LimboConfigFile {
            forwarding_mode: LimboForwardingMode::None,
            ..Default::default()
        })
        .unwrap();
        let bogus_uuid = Uuid::from_u128(0xdead_beef);
        let hs = Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "localhost".into(),
            server_port: addr.port(),
            next_state: ConnectionState::Login,
        };
        let login_start = LoginStart {
            username: "Alice".into(),
            // A custom client can put anything here; it must be ignored.
            player_uuid: bogus_uuid,
        };
        let mut read_buf = BytesMut::new();
        let (uuid, username) =
            verify_forwarding(&mut server_stream, &mut read_buf, &hs, &login_start, &cfg)
                .await
                .unwrap();
        assert_eq!(username, "Alice");
        assert_eq!(uuid, rad_core::crypto::offline_player_uuid("Alice"));
        assert_ne!(uuid, bogus_uuid);
    }
}
