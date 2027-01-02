//! Active Play-state forwarding, server switching, commands, and BungeeCord channel.

use rad_core::codec::FramePeeker;

use super::reconnect::protocol_ids::ProtocolReconnectIds;
use super::reconnect::transcript::{ConfigTranscript, TranscriptRecorder};
use super::reconnect::ui_tracker::PlayUiTracker;
use super::*;

mod backend_pump;
mod bungee;
mod client_pump;
mod commands;

use backend_pump::process_backend_buf;
use bungee::send_transfer_for_state;
use client_pump::process_client_buf;
use commands::handle_proxy_command;

pub(super) use bungee::{dispatch_bungee_request, send_bungee_reply};
#[allow(unused_imports)]
pub(super) use commands::{
    format_glist_message, format_server_list_message, format_unknown_server_message,
    inspect_proxy_command, parse_proxy_command_payload,
};
/// Play-state clientbound packet IDs the backend pump interprets, per
/// protocol. In 26.4+ (`778`/`779`) every interpreted clientbound Play
/// packet shifted by +1 versus 26.3 (verified against Mojang's generated
/// `packets.json`); serverbound IDs are unchanged. Configuration-state
/// IDs the pump uses (plugin message, disconnect, finish) are also
/// unchanged in 779 and stay RadCore constants.
#[derive(Debug, Clone, Copy)]
pub(super) struct PlayClientboundIds {
    pub(super) custom_payload: i32,
    pub(super) keep_alive: i32,
    pub(super) play_disconnect: i32,
    pub(super) start_configuration: i32,
    pub(super) declare_commands: i32,
    pub(super) play_login: i32,
    pub(super) synchronize_player_position: i32,
    pub(super) system_chat: i32,
    pub(super) play_transfer: i32,
    pub(super) boss_bar: i32,
}

impl PlayClientboundIds {
    pub(super) fn for_protocol(protocol_version: i32) -> Self {
        let delta = if matches!(protocol_version, 778 | 779) {
            1
        } else {
            0
        };
        Self {
            custom_payload: PlayClientboundPluginMessage::ID + delta,
            keep_alive: KeepAliveClientbound::ID + delta,
            play_disconnect: PlayDisconnect::ID + delta,
            start_configuration: StartConfiguration::ID + delta,
            declare_commands: DeclareCommands::ID + delta,
            play_login: rad_core::packet::play::PlayLogin::ID + delta,
            synchronize_player_position: SynchronizePlayerPosition::ID + delta,
            system_chat: SystemChatMessage::ID + delta,
            play_transfer: rad_core::packet::play::PlayTransfer::ID + delta,
            boss_bar: rad_core::packet::play::BossBar::ID + delta,
        }
    }
}

/// Encodes a `DeclareCommands` packet under the protocol's clientbound
/// Play ID (RadCore's `Packet::ID` is the 777 value; 778/779 shifted +1).
pub(super) fn encode_declare_commands_frame(
    commands: &DeclareCommands,
    out: &mut BytesMut,
    compression: Option<usize>,
    level: Option<u32>,
    protocol_version: i32,
) -> rad_core::error::Result<()> {
    let mut body = BytesMut::new();
    commands.encode_body_for_protocol(&mut body, protocol_version)?;
    encode_frame_with_compression_level(
        PlayClientboundIds::for_protocol(protocol_version).declare_commands,
        &body,
        out,
        compression,
        level,
    )
}

/// Creates a Configuration transcript recorder when seamless reconnect
/// is enabled for this protocol; `None` (zero allocation) otherwise.
fn new_recorder(cfg: &ProxyConfig, protocol_version: i32) -> Option<TranscriptRecorder> {
    if cfg.reconnect_mode == crate::config::ReconnectMode::Seamless {
        ProtocolReconnectIds::for_version(protocol_version)
            .map(|ids| TranscriptRecorder::new(ids, cfg.reconnect_transcript_max_bytes))
    } else {
        None
    }
}

/// Initial spare capacity for per-session read buffers (item 8.6):
/// 8 KiB covers the common small-frame case immediately; larger
/// frames grow the buffer once via the read reserve logic, after
/// which the grown capacity is retained across batches.
const SESSION_READ_BUF_INITIAL: usize = 8 * 1024;
/// Initial capacity for the per-session staging buffers used only
/// when a batch must be rewritten/transcoded (clean batches are
/// written straight from the read buffer, item 8.11).
const SESSION_STAGING_BUF_INITIAL: usize = 8 * 1024;
/// Capacity above which an empty session buffer is released back to
/// [`SESSION_READ_BUF_INITIAL`] (see [`compact_buffer`]).
const SESSION_BUF_BLOAT_THRESHOLD: usize = 64 * 1024;
/// Single-peek prefix depth for client->backend frames: the largest
/// inspection any clientbound handler needs (chat command, 512;
/// movement 40 and keepalive 16 fit inside it).
const CLIENT_PEEK_PREFIX: usize = 512;
/// Single-peek prefix depth for backend->client frames: plugin
/// channel peek (256, keepalive 16 fits inside it).
const BACKEND_PEEK_PREFIX: usize = 256;

/// Returns a bloated-but-empty buffer's capacity to the session default.
///
/// Read/staging buffers grow on demand to hold one large frame
/// (`max_packet_size` is 2 MiB by default) and would otherwise keep that
/// capacity for the rest of the session: 100 players x 2 MiB retained
/// defeats the 8 KiB initial sizing. Only empty buffers are replaced, so
/// pending bytes are never dropped.
pub(super) fn compact_buffer(buf: &mut BytesMut) {
    if buf.is_empty() && buf.capacity() > SESSION_BUF_BLOAT_THRESHOLD {
        *buf = BytesMut::with_capacity(SESSION_READ_BUF_INITIAL);
    }
}

/// Proxies traffic with zero-decompress raw frame pass-through when compression matches
/// (and bounded transcoding when compression differs), while tracking protocol state transitions,
/// proxy commands, `DeclareCommands` merging, `minecraft:brand`, and BungeeCord messages.
#[allow(clippy::too_many_arguments)]
pub(super) async fn proxy_with_server_switch(
    client: &mut EncryptedStream,
    backend: &mut TcpStream,
    client_buf: &mut BytesMut,
    mut backend_buf: BytesMut,
    client_state: &mut WireState,
    backend_state: &mut WireState,
    client_compression: Option<CompressionConfig>,
    backend_compression: Option<CompressionConfig>,
    pending_chat: &mut Option<String>,
    state: &Arc<ProxyState>,
    peer_addr: SocketAddr,
    username: &str,
    current_server: Option<&str>,
    control_rx: &mut PlayerControlReceiver,
    last_pos: &mut PlayerHoldPos,
    player_lang: &mut PlayerLocaleState,
    legacy_protocol: bool,
    protocol_version: i32,
    return_target: Option<&(String, SocketAddr)>,
    cfg: &ProxyConfig,
    transcript_slot: &mut Option<ConfigTranscript>,
    ui_tracker: &mut PlayUiTracker,
) -> ProxyExit {
    // Transcript recorder for the Configuration phase this call starts
    // in (server switch / fast-reconfigure entry); phases entered
    // mid-session (backend StartConfiguration, login ack) create a
    // fresh recorder at the transition points below.
    let mut recorder: Option<TranscriptRecorder> = if *backend_state == WireState::Configuration {
        new_recorder(cfg, protocol_version)
    } else {
        None
    };
    let mut commands_sent = false;
    let mut last_keepalive: Option<(i64, tokio::time::Instant)> = None;
    let mut client_rate_limiter = ClientRateLimiter::new(tokio::time::Instant::now());
    // Session buffers start small (8 KiB, item 8.6): most sessions only
    // ever carry small frames, and the buffers grow on demand via the
    // read path's reserve logic and are then retained (with their
    // grown capacity) for the rest of the session. The peek scratch
    // likewise grows once to the largest requested prefix (<= 512)
    // and is reused for every frame in both directions.
    client_buf.reserve(SESSION_READ_BUF_INITIAL);
    backend_buf.reserve(SESSION_READ_BUF_INITIAL);
    let mut to_backend_out = BytesMut::with_capacity(SESSION_STAGING_BUF_INITIAL);
    let mut to_client_out = BytesMut::with_capacity(SESSION_STAGING_BUF_INITIAL);
    let mut peek_scratch: Vec<u8> = Vec::with_capacity(512);
    // One reusable peeker per direction for the whole session: the zlib
    // inflate state and the caller's scratch buffer are reused per frame.
    let mut client_peeker = FramePeeker::new();
    let mut backend_peeker = FramePeeker::new();
    // Set when Configuration frames from the backend are waiting in
    // `backend_buf` for the client's `ConfigurationAcknowledged`.
    let mut backend_deferred = false;
    // One expansion for both call sites (select branch and the resume after
    // the ack): the argument list is long and must stay identical.
    macro_rules! pump_backend {
        () => {
            process_backend_buf(
                client,
                backend,
                client_buf,
                &mut backend_buf,
                &mut to_client_out,
                backend_state,
                *client_state,
                &mut backend_deferred,
                client_compression,
                backend_compression,
                &mut commands_sent,
                pending_chat,
                state,
                peer_addr,
                username,
                current_server,
                last_pos,
                legacy_protocol,
                protocol_version,
                cfg,
                &mut last_keepalive,
                &mut peek_scratch,
                &mut backend_peeker,
                &mut recorder,
                transcript_slot,
                ui_tracker,
            )
            .await
        };
    }

    if !client_buf.is_empty()
        && let Err(exit) = process_client_buf(
            client,
            backend,
            client_buf,
            &mut to_backend_out,
            client_state,
            backend_state,
            client_compression,
            backend_compression,
            &mut commands_sent,
            pending_chat,
            state,
            username,
            current_server,
            last_pos,
            player_lang,
            legacy_protocol,
            protocol_version,
            cfg,
            &mut last_keepalive,
            &mut client_rate_limiter,
            &mut peek_scratch,
            &mut client_peeker,
            tokio::time::Instant::now(),
            &mut recorder,
        )
        .await
    {
        return exit;
    }
    compact_buffer(client_buf);
    compact_buffer(&mut to_backend_out);

    if !backend_buf.is_empty()
        && let Err(exit) = pump_backend!()
    {
        return exit;
    }
    compact_buffer(&mut backend_buf);
    compact_buffer(&mut to_client_out);

    let mut last_activity = tokio::time::Instant::now();
    let mut auto_return_tick = tokio::time::interval(Duration::from_secs(5));
    auto_return_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    auto_return_tick.tick().await;
    let mut quiesce_rx = state.subscribe_quiesce();
    // Hoisted read-deadline sleep: reset only when activity changes
    // instead of recreating a timer-wheel entry every loop iteration.
    let mut read_sleep = Box::pin(tokio::time::sleep(Duration::from_secs(86400 * 365)));
    let mut read_sleep_deadline: Option<tokio::time::Instant> = None;

    loop {
        if *quiesce_rx.borrow() {
            return ProxyExit::HotUpgradeExport { backend_buf };
        }
        let read_deadline = cfg.read_timeout.map(|d| last_activity + d);
        if read_deadline != read_sleep_deadline {
            let target = read_deadline
                .unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(86400 * 365));
            read_sleep.as_mut().reset(target);
            read_sleep_deadline = read_deadline;
        }
        // Keep spare read capacity for the next read: `read_buf` appends
        // into whatever spare capacity exists, so a nearly-full buffer
        // would otherwise read tiny slices (or nothing) per wakeup.
        if client_buf.capacity() - client_buf.len() < 4096 {
            client_buf.reserve(8192);
        }
        if backend_buf.capacity() - backend_buf.len() < 4096 {
            backend_buf.reserve(8192);
        }
        tokio::select! {
            _ = quiesce_rx.changed() => {
                if *quiesce_rx.borrow() {
                    return ProxyExit::HotUpgradeExport { backend_buf };
                }
            }
            ctrl = control_rx.recv() => {
                if let Some(msg) = ctrl {
                    match msg {
                        PlayerControl::Switch { name, addr } => {
                            if *client_state == WireState::Configuration {
                                return ProxyExit::Switch { name, addr };
                            }
                            if begin_server_switch(
                                client,
                                client_buf,
                                client_compression,
                                cfg,
                                protocol_version,
                            )
                            .await
                            .is_ok()
                            {
                                *client_state = WireState::Configuration;
                                return ProxyExit::Switch { name, addr };
                            }
                            return ProxyExit::Closed;
                        }
                        PlayerControl::SystemChat(text) => {
                            if *client_state == WireState::Play {
                                if send_system_chat(client, client_compression, protocol_version, text.to_string())
                                    .await
                                    .is_err()
                                {
                                    return ProxyExit::Closed;
                                }
                            } else {
                                *pending_chat = Some(text.to_string());
                            }
                        }
                        PlayerControl::Kick(reason) => {
                            send_disconnect_for_state(
                                client,
                                *client_state,
                                client_compression,
                                protocol_version,
                                &reason,
                            )
                            .await;
                            return ProxyExit::Closed;
                        }
                        PlayerControl::Transfer { host, port } => {
                            send_transfer_for_state(client, *client_state, client_compression, &host, port, protocol_version).await;
                            return ProxyExit::Closed;
                        }
                        PlayerControl::ForwardPluginMessage { channel, data } => {
                            if *backend_state == WireState::Play {
                                let mut payload = BytesMut::new();
                                write_bungee_utf(&mut payload, &channel);
                                plugin_msg::write_bungee_bytes(&mut payload, &data);
                                let _ = send_bungee_reply(
                                    backend,
                                    "bungeecord:main",
                                    payload.to_vec(),
                                    backend_compression,
                                )
                                .await;
                            }
                        }
                    }
                }
            }
            _ = auto_return_tick.tick(), if cfg.auto_return_from_fallback && return_target.is_some() && *client_state == WireState::Play && !legacy_protocol => {
                // Plan 8.17: gate auto-return on the shared,
                // coalesced backend probe instead of opening (and
                // discarding) a fresh TCP connection per player per
                // tick — a mass fallback episode used to SYN-flood
                // the returning backend. The logged-in connect
                // itself still happens in handle_login's
                // connect_with_fallback after the switch, short and
                // now probe-gated. `ProbeOutcome::Unknown` is
                // fail-closed here (probe_ready == false).
                if let Some((ret_name, ret_addr)) = return_target
                    && state.backend_probes.probe_ready(*ret_addr).await
                {
                    let _ = send_system_chat(
                        client,
                        client_compression,
                        protocol_version,
                        format!("Server {ret_name} is back online, returning..."),
                    )
                    .await;
                    if begin_server_switch(
                        client,
                        client_buf,
                        client_compression,
                        cfg,
                        protocol_version,
                    )
                    .await
                    .is_ok()
                    {
                        *client_state = WireState::Configuration;
                        return ProxyExit::Switch {
                            name: ret_name.clone(),
                            addr: *ret_addr,
                        };
                    }
                    return ProxyExit::Closed;
                }
            }
            _ = &mut read_sleep => {
                send_disconnect_for_state(
                    client,
                    *client_state,
                    client_compression,
                    protocol_version,
                    "Timed out",
                )
                .await;
                return ProxyExit::Closed;
            }
            res = client.read_buf(client_buf) => {
                match res {
                    Ok(0) | Err(_) => return ProxyExit::Closed,
                    Ok(_) => last_activity = tokio::time::Instant::now(),
                }
                let now = tokio::time::Instant::now();
                if let Err(exit) = process_client_buf(
                    client,
                    backend,
                    client_buf,
                    &mut to_backend_out,
                    client_state,
                    backend_state,
                    client_compression,
                    backend_compression,
                    &mut commands_sent,
                    pending_chat,
                    state,
                    username,
                    current_server,
                    last_pos,
                    player_lang,
                    legacy_protocol,
                    protocol_version,
                    cfg,
                    &mut last_keepalive,
                    &mut client_rate_limiter,
                    &mut peek_scratch,
                    &mut client_peeker,
                    now,
                    &mut recorder,
                )
                .await
                {
                    return exit;
                }
                compact_buffer(client_buf);
                compact_buffer(&mut to_backend_out);
                // The client's `ConfigurationAcknowledged` (processed above)
                // released Configuration frames the backend sent while the
                // client still decoded Play ids.
                if backend_deferred && *client_state == WireState::Configuration {
                    backend_deferred = false;
                    if let Err(exit) = pump_backend!() {
                        return exit;
                    }
                    compact_buffer(&mut backend_buf);
                    compact_buffer(&mut to_client_out);
                }
            }
            res = backend.read_buf(&mut backend_buf), if !backend_deferred => {
                match res {
                    Ok(0) | Err(_) => return ProxyExit::BackendClosed { kick_reason: None },
                    Ok(_) => last_activity = tokio::time::Instant::now(),
                }
                if let Err(exit) = pump_backend!() {
                    return exit;
                }
                compact_buffer(&mut backend_buf);
                compact_buffer(&mut to_client_out);
            }
        }
    }
}

/// Sustained client→proxy packet-rate allowance. Legitimate vanilla
/// traffic is ~20 movement packets/s plus keepalives, chunk-batch acks,
/// inventory clicks and occasional plugin messages/resource-pack replies
/// -- orders of magnitude below this. 2000/s only trips on floods (tens
/// of thousands of tiny frames/s), and the 4000 burst absorbs legit
/// spikes (e.g. a burst of pending packets flushed after a teleport).
const CLIENT_PACKET_RATE_PER_SEC: f64 = 2000.0;
const CLIENT_PACKET_BURST: f64 = 4000.0;
/// Sustained client→proxy byte-rate allowance (8 MiB/s, 16 MiB burst).
/// Clientbound traffic is normally tiny (movement/chat are tens of
/// bytes); large legit uploads are plugin messages and resource-pack
/// status payloads, still far below this. Catches byte floods that stay
/// under the packet-rate cap by using jumbo frames.
const CLIENT_BYTE_RATE_PER_SEC: f64 = 8.0 * 1024.0 * 1024.0;
const CLIENT_BYTE_BURST: f64 = 16.0 * 1024.0 * 1024.0;

/// Per-connection token bucket for the client→proxy direction only
/// (backend→client traffic is server-paced and needs no policing here).
/// Excess frames are dropped, never disconnected on: bursts over the
/// sustained rate are transient for legit clients, and a dropped
/// movement/plugin frame self-heals with the next one. Drops are counted
/// and warned about at most once a minute, never per frame.
struct ClientRateLimiter {
    packet_tokens: f64,
    byte_tokens: f64,
    last_refill: tokio::time::Instant,
    dropped_frames: u64,
    last_warn: tokio::time::Instant,
}

impl ClientRateLimiter {
    fn new(now: tokio::time::Instant) -> Self {
        Self {
            packet_tokens: CLIENT_PACKET_BURST,
            byte_tokens: CLIENT_BYTE_BURST,
            last_refill: now,
            dropped_frames: 0,
            last_warn: now,
        }
    }

    fn refill(&mut self, now: tokio::time::Instant) {
        let elapsed = now.saturating_duration_since(self.last_refill);
        if !elapsed.is_zero() {
            self.packet_tokens = (self.packet_tokens
                + elapsed.as_secs_f64() * CLIENT_PACKET_RATE_PER_SEC)
                .min(CLIENT_PACKET_BURST);
            self.byte_tokens = (self.byte_tokens
                + elapsed.as_secs_f64() * CLIENT_BYTE_RATE_PER_SEC)
                .min(CLIENT_BYTE_BURST);
            self.last_refill = now;
        }
    }

    /// Admits one frame of `frame_len` bytes at instant `now` using only
    /// the tokens already in the buckets; callers that process a batch
    /// refill once up front ([`Self::refill`]) and then check every frame
    /// without recomputing elapsed time.
    fn try_consume_no_refill(&mut self, frame_len: usize, now: tokio::time::Instant) -> bool {
        let len = frame_len as f64;
        if self.packet_tokens >= 1.0 && self.byte_tokens >= len {
            self.packet_tokens -= 1.0;
            self.byte_tokens -= len;
            return true;
        }
        self.dropped_frames = self.dropped_frames.saturating_add(1);
        if self.dropped_frames == 1
            || now.saturating_duration_since(self.last_warn) >= Duration::from_secs(60)
        {
            self.last_warn = now;
            warn!(
                dropped_frames = self.dropped_frames,
                packet_tokens = self.packet_tokens,
                byte_tokens = self.byte_tokens,
                "client->proxy rate limit: dropping excess frames"
            );
        }
        false
    }

    /// Admits one frame of `frame_len` bytes at instant `now` if both
    /// buckets afford it; denied frames deduct nothing.
    fn try_acquire_at(&mut self, frame_len: usize, now: tokio::time::Instant) -> bool {
        self.refill(now);
        self.try_consume_no_refill(frame_len, now)
    }

    #[allow(dead_code)]
    fn try_acquire(&mut self, frame_len: usize) -> bool {
        self.try_acquire_at(frame_len, tokio::time::Instant::now())
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn dropped_frames(&self) -> u64 {
        self.dropped_frames
    }
}

pub(super) fn format_nbt_reason(reason: &NbtTag) -> String {
    fn append(tag: &NbtTag, out: &mut String) {
        match tag {
            NbtTag::String(s) => out.push_str(s),
            NbtTag::List(items) => {
                for item in items {
                    append(item, out);
                }
            }
            NbtTag::Compound(fields) => {
                for key in ["text", "translate", "with", "extra"] {
                    if let Some(value) = fields.get(key) {
                        append(value, out);
                    }
                }
            }
            _ => {}
        }
    }
    let mut text = String::new();
    append(reason, &mut text);
    text
}

#[allow(dead_code)]
pub(super) fn inspect_play_disconnect(
    raw_frame: &[u8],
    compression: Option<CompressionConfig>,
) -> Option<String> {
    let pkt = decode_raw_frame_slice(raw_frame, DEFAULT_MAX_PACKET_SIZE, compression).ok()?;
    if pkt.id != PlayDisconnect::ID && pkt.id != PlayDisconnect::ID + 1 {
        return None;
    }
    let body = PlayDisconnect::decode_body(&mut &pkt.payload[..]).ok()?;
    Some(format_nbt_reason(&body.reason))
}

pub(super) async fn send_system_chat(
    client: &mut EncryptedStream,
    compression: Option<CompressionConfig>,
    protocol_version: i32,
    message: String,
) -> Result<()> {
    let pkt = SystemChatMessage {
        content: NbtTag::String(message),
        overlay: false,
    };
    let mut body = BytesMut::new();
    pkt.encode_body(&mut body)?;
    let mut out = BytesMut::new();
    // 778/779 shifted play clientbound IDs by +1 (system_chat 124 -> 125).
    encode_frame_with_compression_level(
        PlayClientboundIds::for_protocol(protocol_version).system_chat,
        &body,
        &mut out,
        compression.map(|c| c.threshold),
        None,
    )?;
    super::write_all_deadline(client, &out).await?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FramePeek {
    Incomplete,
    Ready(usize),
    Invalid,
}

pub(super) fn peek_frame_status(buf: &[u8], max_packet_size: usize) -> FramePeek {
    // Shared strict prefix validation: the frame length prefix is capped at
    // three bytes (the wire maximum), zero/negative lengths are rejected, and
    // the claimed length must fit the play-state limit. This runs purely on
    // the prefix bytes already buffered, so it stays a cheap bounds check.
    match rad_core::packet::limits::FrameLimits::play(max_packet_size).check_prefix(buf) {
        Ok(Some((frame_len, header_len))) => {
            let frame_end = header_len + frame_len;
            if buf.len() >= frame_end {
                FramePeek::Ready(frame_end)
            } else {
                FramePeek::Incomplete
            }
        }
        Ok(None) => FramePeek::Incomplete,
        Err(_) => FramePeek::Invalid,
    }
}

#[allow(dead_code)]
pub(super) fn peek_raw_frame_end(buf: &[u8], max_packet_size: usize) -> Option<usize> {
    match peek_frame_status(buf, max_packet_size) {
        FramePeek::Ready(end) => Some(end),
        FramePeek::Incomplete | FramePeek::Invalid => None,
    }
}

/// Serverbound `Chat Command Signed` packet id in Play (`0x08` in protocol 777).
///
/// The payload starts with the same `String command` field as [`ChatCommand`],
/// followed by the timestamp, salt, argument signatures, and last-seen update.
pub(super) const SIGNED_CHAT_COMMAND_ID: i32 = 0x08;

#[cfg(test)]
mod rate_limiter_tests {
    use super::ClientRateLimiter;
    use std::time::Duration;

    #[test]
    fn burst_then_packet_rate_deny_then_refill() {
        let mut limiter = ClientRateLimiter::new(tokio::time::Instant::now());
        let t0 = limiter.last_refill;
        // Full burst of 4000 tiny frames is admitted at the same instant.
        for _ in 0..4000 {
            assert!(limiter.try_acquire_at(10, t0));
        }
        // Packet burst exhausted: denied, counted, deducts nothing.
        assert!(!limiter.try_acquire_at(10, t0));
        assert_eq!(limiter.dropped_frames(), 1);

        // Half a second refills 1000 packets (2000/s).
        let t1 = t0 + Duration::from_millis(500);
        for _ in 0..1000 {
            assert!(limiter.try_acquire_at(10, t1));
        }
        assert!(!limiter.try_acquire_at(10, t1));
        assert_eq!(limiter.dropped_frames(), 2);
    }

    #[test]
    fn byte_bucket_denies_jumbo_frames() {
        let mut limiter = ClientRateLimiter::new(tokio::time::Instant::now());
        let t0 = limiter.last_refill;
        // One frame larger than the whole byte burst can never be admitted.
        assert!(!limiter.try_acquire_at(17 * 1024 * 1024, t0));
        // Denied frame deducted nothing: a normal frame still fits.
        assert!(limiter.try_acquire_at(100, t0));
        assert_eq!(limiter.dropped_frames(), 1);
    }

    #[test]
    fn refill_caps_at_burst_after_idle() {
        let mut limiter = ClientRateLimiter::new(tokio::time::Instant::now());
        let t0 = limiter.last_refill;
        assert!(limiter.try_acquire_at(10, t0));
        let later = t0 + Duration::from_secs(3600);
        assert_eq!(limiter.packet_tokens, 3999.0);
        limiter.refill(later);
        assert_eq!(limiter.packet_tokens, super::CLIENT_PACKET_BURST);
        assert_eq!(limiter.byte_tokens, super::CLIENT_BYTE_BURST);
    }

    #[test]
    fn compact_buffer_releases_bloated_empty_buffers_only() {
        // A big frame grew the buffer; pending bytes keep the capacity.
        let mut buf = bytes::BytesMut::with_capacity(256 * 1024);
        buf.extend_from_slice(b"pending");
        super::compact_buffer(&mut buf);
        assert!(
            buf.capacity() > 64 * 1024,
            "non-empty buffer keeps capacity"
        );
        assert_eq!(&buf[..], b"pending");
        // Once fully consumed the retained capacity is released.
        buf.clear();
        super::compact_buffer(&mut buf);
        assert!(
            buf.capacity() <= 16 * 1024,
            "empty bloated buffer reset to the session default, got {}",
            buf.capacity()
        );
        // Small buffers are left untouched.
        let mut small = bytes::BytesMut::with_capacity(1024);
        super::compact_buffer(&mut small);
        assert_eq!(small.capacity(), 1024);
    }
}

#[cfg(test)]
mod frame_peek_tests {
    use super::{FramePeek, peek_frame_status};

    const LIMIT: usize = 2 * 1024 * 1024;

    #[test]
    fn four_byte_length_prefix_is_invalid() {
        // Non-minimal 4-byte encoding of 1: the wire format caps the
        // length prefix at three bytes, so this is malformed even though
        // a generic VarInt decoder would accept it.
        assert_eq!(
            peek_frame_status(&[0x81, 0x80, 0x80, 0x00], LIMIT),
            FramePeek::Invalid
        );
        // Three continuation bytes already prove a fourth is required.
        assert_eq!(
            peek_frame_status(&[0x80, 0x80, 0x80], LIMIT),
            FramePeek::Invalid
        );
    }

    #[test]
    fn truncated_prefix_is_incomplete_until_complete() {
        assert_eq!(peek_frame_status(&[], LIMIT), FramePeek::Incomplete);
        assert_eq!(peek_frame_status(&[0x80], LIMIT), FramePeek::Incomplete);
        // Prefix 5, body of 5: incomplete until all six bytes are present.
        assert_eq!(
            peek_frame_status(&[0x05, 0, 0], LIMIT),
            FramePeek::Incomplete
        );
        assert_eq!(
            peek_frame_status(&[0x05, 0, 0, 0, 0, 0], LIMIT),
            FramePeek::Ready(6)
        );
    }

    #[test]
    fn zero_and_above_limit_lengths_are_invalid() {
        assert_eq!(peek_frame_status(&[0x00], LIMIT), FramePeek::Invalid);
        assert_eq!(peek_frame_status(&[0x05], 4), FramePeek::Invalid);
    }
}
