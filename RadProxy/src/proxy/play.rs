//! Active Play-state forwarding, server switching, commands, and BungeeCord channel.

use rad_core::codec::FramePeeker;

use super::reconnect::protocol_ids::ProtocolReconnectIds;
use super::reconnect::transcript::{ConfigTranscript, TranscriptRecorder};
use super::reconnect::ui_tracker::PlayUiTracker;
use super::*;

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
/// Single-peek prefix depth for client->backend frames: the largest
/// inspection any clientbound handler needs (chat command, 512;
/// movement 40 and keepalive 16 fit inside it).
const CLIENT_PEEK_PREFIX: usize = 512;
/// Single-peek prefix depth for backend->client frames: plugin
/// channel peek (256, keepalive 16 fits inside it).
const BACKEND_PEEK_PREFIX: usize = 256;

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

    if !backend_buf.is_empty()
        && let Err(exit) = process_backend_buf(
            client,
            backend,
            client_buf,
            &mut backend_buf,
            &mut to_client_out,
            backend_state,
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
    {
        return exit;
    }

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
                            if begin_server_switch(client, client_buf, client_compression, cfg).await.is_ok() {
                                *client_state = WireState::Configuration;
                                return ProxyExit::Switch { name, addr };
                            }
                            return ProxyExit::Closed;
                        }
                        PlayerControl::SystemChat(text) => {
                            if *client_state == WireState::Play {
                                if send_system_chat(client, client_compression, text.to_string())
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
                            send_disconnect_for_state(client, *client_state, client_compression, &reason).await;
                            return ProxyExit::Closed;
                        }
                        PlayerControl::Transfer { host, port } => {
                            send_transfer_for_state(client, *client_state, client_compression, &host, port).await;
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
                        format!("Server {ret_name} is back online, returning..."),
                    )
                    .await;
                    if begin_server_switch(client, client_buf, client_compression, cfg).await.is_ok() {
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
                send_disconnect_for_state(client, *client_state, client_compression, "Timed out").await;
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
            }
            res = backend.read_buf(&mut backend_buf) => {
                match res {
                    Ok(0) | Err(_) => return ProxyExit::BackendClosed { kick_reason: None },
                    Ok(_) => last_activity = tokio::time::Instant::now(),
                }
                if let Err(exit) = process_backend_buf(
                    client,
                    backend,
                    client_buf,
                    &mut backend_buf,
                    &mut to_client_out,
                    backend_state,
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
                {
                    return exit;
                }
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

/// If `slot` holds token `id`, clears it and returns the send instant;
/// mismatched/stale echoes leave the pending token untouched.
fn take_keepalive_rtt(
    slot: &mut Option<(i64, tokio::time::Instant)>,
    id: i64,
) -> Option<tokio::time::Instant> {
    match *slot {
        Some((sent_id, sent_at)) if sent_id == id => {
            *slot = None;
            Some(sent_at)
        }
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
async fn process_client_buf(
    client: &mut EncryptedStream,
    backend: &mut TcpStream,
    client_buf: &mut BytesMut,
    out: &mut BytesMut,
    client_state: &mut WireState,
    backend_state: &mut WireState,
    client_compression: Option<CompressionConfig>,
    backend_compression: Option<CompressionConfig>,
    _commands_sent: &mut bool,
    _pending_chat: &mut Option<String>,
    state: &Arc<ProxyState>,
    username: &str,
    current_server: Option<&str>,
    last_pos: &mut PlayerHoldPos,
    player_lang: &mut PlayerLocaleState,
    legacy_protocol: bool,
    protocol_version: i32,
    cfg: &ProxyConfig,
    last_keepalive: &mut Option<(i64, tokio::time::Instant)>,
    rate_limiter: &mut ClientRateLimiter,
    peek_scratch: &mut Vec<u8>,
    peeker: &mut FramePeeker,
    now: tokio::time::Instant,
    recorder: &mut Option<TranscriptRecorder>,
) -> std::result::Result<(), ProxyExit> {
    let mut consumed = 0usize;
    let mut frames_forwarded: u64 = 0;
    let mut counted_frames: u64 = 0;
    let mut counted_bytes: u64 = 0;
    let mut command_frames: u64 = 0;
    out.clear();
    // Direct-write segment (item 8.11): while `dirty` is false, every
    // frame in `client_buf[seg_start..consumed]` is forwarded verbatim
    // and in order, so the pending output is exactly that slice and is
    // written with one `write_all_deadline` — no staging copy. The
    // first event that breaks contiguity (rate-limit drop, transcode,
    // rewrite, or an inserted packet) copies the clean prefix into
    // `out` once, sets `dirty`, and the rest of the segment is staged
    // in `out` as before. Flushes reset `seg_start`.
    let mut seg_start = 0usize;
    let mut dirty = false;
    let same_compression = client_compression == backend_compression;
    // Refill once per batch, then every frame is a pure token check:
    // refilling per frame would recompute elapsed time thousands of times
    // for a batch of tiny frames.
    rate_limiter.refill(now);

    if legacy_protocol && same_compression {
        // Rate-limited legacy fast path: only the contiguous admitted
        // prefix is forwarded; once a frame is dropped the rest of this
        // batch is dropped too (frames cannot be spliced out of the
        // contiguous buffer), resuming next batch once tokens refill.
        let mut forwarded_end = 0usize;
        while let FramePeek::Ready(rel_end) =
            peek_frame_status(&client_buf[consumed..], cfg.max_packet_size)
        {
            consumed += rel_end;
            if forwarded_end == consumed - rel_end
                && rate_limiter.try_consume_no_refill(rel_end, now)
            {
                forwarded_end = consumed;
                frames_forwarded += 1;
            }
        }
        if matches!(
            peek_frame_status(&client_buf[consumed..], cfg.max_packet_size),
            FramePeek::Invalid
        ) || client_buf.len().saturating_sub(consumed) > cfg.max_packet_size.saturating_add(5)
        {
            return Err(ProxyExit::Closed);
        }
        if consumed > 0 {
            let write_res = super::write_all_deadline(backend, &client_buf[..forwarded_end]).await;
            client_buf.advance(consumed);
            if write_res.is_err() {
                return Err(ProxyExit::BackendClosed { kick_reason: None });
            }
            if frames_forwarded > 0 {
                state
                    .metrics
                    .packets_in
                    .fetch_add(frames_forwarded, Ordering::Relaxed);
                state
                    .metrics
                    .bytes_in
                    .fetch_add(forwarded_end as u64, Ordering::Relaxed);
            }
        }
        return Ok(());
    }

    while let FramePeek::Ready(rel_end) =
        peek_frame_status(&client_buf[consumed..], cfg.max_packet_size)
    {
        let frame_end = consumed + rel_end;
        // Per-connection flood guard: excess frames are dropped (counted,
        // rarely logged inside the limiter), never disconnected on.
        if !rate_limiter.try_consume_no_refill(rel_end, now) {
            // Dropping this frame breaks the contiguous verbatim
            // segment: stage the clean prefix, then drop as before.
            if !dirty {
                out.extend_from_slice(&client_buf[seg_start..consumed]);
                dirty = true;
            }
            consumed = frame_end;
            continue;
        }
        frames_forwarded += 1;
        let frame = &client_buf[consumed..frame_end];
        // Fast paths (same compression): uninspected IDs are forwarded
        // raw without decode/decompress; inspected packets whose
        // handling needs only a payload prefix (moves, leading chat
        // command) are decoded from an inflated prefix only. One
        // combined peek (512 = largest prefix any handler needs)
        // supplies both the ID and the prefix in a single inflate,
        // reusing `peek_scratch`; verbatim forwards stay in the
        // direct-write segment (staged into `out` only once dirty).
        if same_compression
            && !legacy_protocol
            && let Some(peek_id) = peeker.peek_id_and_prefix(
                frame,
                client_compression,
                |id| {
                    // Only IDs whose handler reads payload bytes need a
                    // prefix; pure pass-through and ID-only checks get 0,
                    // so most frames inflate just the ID VarInt.
                    if id == ChatCommand::ID || id == SIGNED_CHAT_COMMAND_ID {
                        CLIENT_PEEK_PREFIX
                    } else if id == MovePlayerPos::ID || id == MovePlayerPosRot::ID {
                        40 // x/y/z (and yaw/pitch) doubles/floats
                    } else if id == KeepAliveServerbound::ID {
                        16 // one i64 token
                    } else {
                        0
                    }
                },
                peek_scratch,
            )
        {
            if *client_state == WireState::Play
                && (peek_id == MovePlayerPos::ID || peek_id == MovePlayerPosRot::ID)
            {
                let moved = if peek_id == MovePlayerPos::ID {
                    MovePlayerPos::decode_body(&mut &peek_scratch[..])
                        .map(|mv| (mv.x, mv.y, mv.z, None, None))
                        .ok()
                } else {
                    MovePlayerPosRot::decode_body(&mut &peek_scratch[..])
                        .map(|mv| (mv.x, mv.y, mv.z, Some(mv.yaw), Some(mv.pitch)))
                        .ok()
                };
                if let Some((x, y, z, yaw, pitch)) = moved {
                    last_pos.x = x;
                    last_pos.y = y;
                    last_pos.z = z;
                    if let Some(yaw) = yaw {
                        last_pos.yaw = yaw;
                    }
                    if let Some(pitch) = pitch {
                        last_pos.pitch = pitch;
                    }
                    last_pos.valid = true;
                    if dirty {
                        out.extend_from_slice(frame);
                    }
                    consumed = frame_end;
                    continue;
                }
            }
            if *client_state == WireState::Play
                && (peek_id == ChatCommand::ID
                    || (protocol_version == rad_core::PROTOCOL_VERSION
                        && peek_id == SIGNED_CHAT_COMMAND_ID))
            {
                // Authoritative only when the full command string fits
                // in the prefix; recognized proxy commands fall
                // through to the full-decode dispatch below.
                let mut probe: &[u8] = peek_scratch;
                let fits = VarInt::decode(&mut probe)
                    .is_ok_and(|len| len.0 >= 0 && (len.0 as usize) <= probe.len());
                if fits && parse_proxy_command_payload(peek_scratch).is_none() {
                    if dirty {
                        out.extend_from_slice(frame);
                    }
                    consumed = frame_end;
                    continue;
                }
            }
            // KeepAlive RTT: record only the 777 echo matching the
            // sent token; other protocols raw-forward (IDs differ).
            if *client_state == WireState::Play && peek_id == KeepAliveServerbound::ID {
                if protocol_version != rad_core::PROTOCOL_VERSION {
                    if dirty {
                        out.extend_from_slice(frame);
                    }
                    consumed = frame_end;
                    continue;
                }
                if let Ok(ka) = KeepAliveServerbound::decode_body(&mut &peek_scratch[..])
                    && let Some(sent_at) = take_keepalive_rtt(last_keepalive, ka.id)
                {
                    state.metrics.record_rtt_ms(
                        u64::try_from(sent_at.elapsed().as_millis()).unwrap_or(u64::MAX),
                    );
                    if dirty {
                        out.extend_from_slice(frame);
                    }
                    consumed = frame_end;
                    continue;
                }
            }
            if !matches!(
                peek_id,
                0x00 | 0x0E
                    | MovePlayerPos::ID
                    | MovePlayerPosRot::ID
                    | LoginAcknowledged::ID
                    // AcknowledgeFinishConfiguration::ID is also 0x03
                    // (different wire state), already covered above.
                    | ConfigurationAcknowledged::ID
                    | ChatCommand::ID
                    | KeepAliveServerbound::ID
                    | SIGNED_CHAT_COMMAND_ID
            ) && !(*client_state == WireState::Configuration && recorder.is_some())
            {
                if dirty {
                    out.extend_from_slice(frame);
                }
                consumed = frame_end;
                continue;
            }
        }
        let Ok(pkt) = decode_raw_frame_slice(frame, cfg.max_packet_size, client_compression) else {
            return Err(ProxyExit::Closed);
        };

        if *client_state == WireState::Configuration
            && let Some(rec) = recorder.as_mut()
        {
            rec.observe_serverbound(pkt.id, &pkt.payload);
        }

        if !legacy_protocol {
            if ((*client_state == WireState::Configuration && pkt.id == 0x00)
                || (*client_state == WireState::Play && pkt.id == 0x0E))
                && let Some(locale) = rad_core::i18n::decode_client_locale(&pkt.payload)
            {
                player_lang.detected = rad_core::i18n::ClientLang::from_locale(&locale);
            }

            if *client_state == WireState::Play {
                if pkt.id == MovePlayerPos::ID
                    && let Ok(mv) = MovePlayerPos::decode_body(&mut &pkt.payload[..])
                {
                    last_pos.x = mv.x;
                    last_pos.y = mv.y;
                    last_pos.z = mv.z;
                    last_pos.valid = true;
                } else if pkt.id == MovePlayerPosRot::ID
                    && let Ok(mv) = MovePlayerPosRot::decode_body(&mut &pkt.payload[..])
                {
                    last_pos.x = mv.x;
                    last_pos.y = mv.y;
                    last_pos.z = mv.z;
                    last_pos.yaw = mv.yaw;
                    last_pos.pitch = mv.pitch;
                    last_pos.valid = true;
                } else if pkt.id == KeepAliveServerbound::ID
                    && protocol_version == rad_core::PROTOCOL_VERSION
                    && let Ok(ka) = KeepAliveServerbound::decode_body(&mut &pkt.payload[..])
                    && let Some(sent_at) = take_keepalive_rtt(last_keepalive, ka.id)
                {
                    state.metrics.record_rtt_ms(
                        u64::try_from(sent_at.elapsed().as_millis()).unwrap_or(u64::MAX),
                    );
                }
            }

            if *client_state == WireState::Login && pkt.id == LoginAcknowledged::ID {
                *client_state = WireState::Configuration;
                *backend_state = WireState::Configuration;
                *recorder = new_recorder(cfg, protocol_version);
            } else if *client_state == WireState::Play && pkt.id == ConfigurationAcknowledged::ID {
                // Backend-initiated reconfiguration (StartConfiguration).
                *client_state = WireState::Configuration;
                *recorder = new_recorder(cfg, protocol_version);
            } else if *client_state == WireState::Configuration
                && pkt.id == AcknowledgeFinishConfiguration::ID
            {
                *client_state = WireState::Play;
            } else if *client_state == WireState::Play
                && (pkt.id == ChatCommand::ID
                    || (protocol_version == rad_core::PROTOCOL_VERSION
                        && pkt.id == SIGNED_CHAT_COMMAND_ID))
                && let Some(cmd) = parse_proxy_command_payload(&pkt.payload)
            {
                if cfg.log_command_executions {
                    debug!(%username, "executed proxy command");
                }
                // Flush everything forwarded before this command (the
                // command frame itself is consumed, breaking the
                // segment): direct slice when clean, staged `out`
                // when dirty. The segment restarts after the command.
                if dirty {
                    if !out.is_empty() && super::write_all_deadline(backend, out).await.is_err() {
                        return Err(ProxyExit::BackendClosed { kick_reason: None });
                    }
                    out.clear();
                } else if consumed > seg_start
                    && super::write_all_deadline(backend, &client_buf[seg_start..consumed])
                        .await
                        .is_err()
                {
                    return Err(ProxyExit::BackendClosed { kick_reason: None });
                }
                dirty = false;
                // Record metrics for frames forwarded before this command.
                command_frames += 1;
                state.metrics.packets_in.fetch_add(
                    frames_forwarded - command_frames - counted_frames,
                    Ordering::Relaxed,
                );
                state
                    .metrics
                    .bytes_in
                    .fetch_add(consumed as u64 - counted_bytes, Ordering::Relaxed);
                counted_frames = frames_forwarded - command_frames;
                counted_bytes = consumed as u64;

                if let Some(exit) = handle_proxy_command(
                    cmd,
                    client,
                    client_buf,
                    frame_end,
                    client_state,
                    client_compression,
                    state,
                    username,
                    current_server,
                    player_lang,
                )
                .await
                {
                    return Err(exit);
                }
                consumed = frame_end;
                seg_start = frame_end;
                continue;
            }
        }

        if same_compression {
            // Verbatim forward: stays in the direct segment when
            // clean; staged only when the segment is already dirty.
            if dirty {
                out.extend_from_slice(frame);
            }
        } else {
            // Transcoding rewrites this frame: stage the clean prefix
            // once, then encode into `out` as before.
            if !dirty {
                out.extend_from_slice(&client_buf[seg_start..consumed]);
                dirty = true;
            }
            if encode_frame_with_compression_level(
                pkt.id,
                &pkt.payload,
                out,
                backend_compression.map(|c| c.threshold),
                (cfg.compression_level >= 0).then_some(cfg.compression_level as u32),
            )
            .is_err()
            {
                return Err(ProxyExit::Closed);
            }
        }
        consumed = frame_end;
    }

    if matches!(
        peek_frame_status(&client_buf[consumed..], cfg.max_packet_size),
        FramePeek::Invalid
    ) || client_buf.len().saturating_sub(consumed) > cfg.max_packet_size.saturating_add(5)
    {
        return Err(ProxyExit::Closed);
    }

    // One write for the whole batch: the verbatim segment straight
    // from the read buffer when clean, the staged buffer when dirty.
    let write_res = if dirty {
        if out.is_empty() {
            Ok(())
        } else {
            super::write_all_deadline(backend, out).await
        }
    } else if consumed > seg_start {
        // Never issue a 0-byte write: an empty segment has nothing to
        // flush and would only add a syscall/deadline setup.
        super::write_all_deadline(backend, &client_buf[seg_start..consumed]).await
    } else {
        Ok(())
    };
    client_buf.advance(consumed);
    if write_res.is_err() {
        return Err(ProxyExit::BackendClosed { kick_reason: None });
    }

    if frames_forwarded > command_frames + counted_frames {
        state.metrics.packets_in.fetch_add(
            frames_forwarded - command_frames - counted_frames,
            Ordering::Relaxed,
        );
    }
    if (consumed as u64) > counted_bytes {
        state
            .metrics
            .bytes_in
            .fetch_add(consumed as u64 - counted_bytes, Ordering::Relaxed);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn handle_proxy_command(
    cmd: ProxyCommand<'_>,
    client: &mut EncryptedStream,
    client_buf: &mut BytesMut,
    frame_end: usize,
    client_state: &mut WireState,
    client_compression: Option<CompressionConfig>,
    state: &Arc<ProxyState>,
    username: &str,
    current_server: Option<&str>,
    player_lang: &mut PlayerLocaleState,
) -> Option<ProxyExit> {
    use rad_core::i18n::{ClientLang, ClientMsg, translate};
    // Resolve permissions and routing from the live configuration so that
    // `rp reload` applies to players who are already connected.
    let live_cfg = state.current_config();
    let cfg = &*live_cfg;
    let is_admin = cfg.admins.contains(&username.to_ascii_lowercase());
    let lang = player_lang.effective();
    match cmd {
        ProxyCommand::ServerSwitch(target_name) => {
            let target_owned = target_name.to_owned();
            if let Some((resolved_name, next_addr)) =
                state.resolve_named_target_for_user(username, &target_owned, cfg)
            {
                client_buf.advance(frame_end);
                if begin_server_switch(client, client_buf, client_compression, cfg)
                    .await
                    .is_ok()
                {
                    *client_state = WireState::Configuration;
                    return Some(ProxyExit::Switch {
                        name: resolved_name,
                        addr: next_addr,
                    });
                }
                return Some(ProxyExit::Closed);
            }
            let msg = if state.resolve_named_target(&target_owned, cfg).is_some() {
                translate(lang, ClientMsg::NoServerPermission(&target_owned))
            } else {
                format_unknown_server_message(&target_owned, username, cfg)
            };
            if send_system_chat(client, client_compression, msg)
                .await
                .is_err()
            {
                return Some(ProxyExit::Closed);
            }
        }
        ProxyCommand::ServerList => {
            let msg = format_server_list_message(state, username, current_server, cfg);
            if send_system_chat(client, client_compression, msg)
                .await
                .is_err()
            {
                return Some(ProxyExit::Closed);
            }
        }
        ProxyCommand::Glist => {
            let msg = format_glist_message(state, username, cfg);
            if send_system_chat(client, client_compression, msg)
                .await
                .is_err()
            {
                return Some(ProxyExit::Closed);
            }
        }
        ProxyCommand::Find(target_player) => {
            let target_owned = target_player.to_owned();
            let msg = if !is_admin {
                translate(lang, ClientMsg::NoPermission("/find"))
            } else if let Some((name, srv)) = state.find_player(&target_owned) {
                translate(
                    lang,
                    ClientMsg::PlayerOnServer {
                        player: &name,
                        server: srv.as_deref().unwrap_or("unknown"),
                    },
                )
            } else {
                translate(lang, ClientMsg::PlayerNotOnline(&target_owned))
            };
            if send_system_chat(client, client_compression, msg)
                .await
                .is_err()
            {
                return Some(ProxyExit::Closed);
            }
        }
        ProxyCommand::Send { target, server } => {
            let target_owned = target.to_owned();
            let server_owned = server.to_owned();
            let msg = if !is_admin {
                translate(lang, ClientMsg::NoPermission("/send"))
            } else if let Some(&addr) = cfg.servers.get(&server_owned) {
                if target_owned.eq_ignore_ascii_case("all") {
                    let count = state.send_all(&server_owned, addr);
                    translate(
                        lang,
                        ClientMsg::SentMany {
                            count,
                            server: &server_owned,
                        },
                    )
                } else if state.send_player(&target_owned, &server_owned, addr) {
                    translate(
                        lang,
                        ClientMsg::SentOne {
                            player: &target_owned,
                            server: &server_owned,
                        },
                    )
                } else {
                    translate(lang, ClientMsg::PlayerNotOnline(&target_owned))
                }
            } else {
                format_unknown_server_message(&server_owned, username, cfg)
            };
            if send_system_chat(client, client_compression, msg)
                .await
                .is_err()
            {
                return Some(ProxyExit::Closed);
            }
        }
        ProxyCommand::Alert(text) => {
            if !is_admin {
                if send_system_chat(
                    client,
                    client_compression,
                    translate(lang, ClientMsg::NoPermission("/alert")),
                )
                .await
                .is_err()
                {
                    return Some(ProxyExit::Closed);
                }
            } else {
                state.alert_all(&format!("[Alert] {text}"));
            }
        }
        ProxyCommand::Kick { target, reason } => {
            let msg = if !is_admin {
                translate(lang, ClientMsg::NoPermission("/kick"))
            } else if state.kick_player_force_async(target, reason).await {
                translate(
                    lang,
                    ClientMsg::KickedPlayer {
                        player: target,
                        reason,
                    },
                )
            } else {
                translate(lang, ClientMsg::PlayerNotOnline(target))
            };
            if send_system_chat(client, client_compression, msg)
                .await
                .is_err()
            {
                return Some(ProxyExit::Closed);
            }
        }
        ProxyCommand::Ban(target) => {
            let msg = if !is_admin {
                translate(lang, ClientMsg::NoPermission("/ban"))
            } else {
                match crate::config::set_player_ban(state.config_path(), target, true) {
                    Ok(changed) => {
                        let _ = state.reload_current_async().await;
                        state
                            .kick_player_force_async(target, "You are banned from this proxy.")
                            .await;
                        if changed {
                            format!("Banned player {target}.")
                        } else {
                            format!("Player {target} is already banned.")
                        }
                    }
                    Err(err) => format!("Failed to ban {target}: {err}"),
                }
            };
            if send_system_chat(client, client_compression, msg)
                .await
                .is_err()
            {
                return Some(ProxyExit::Closed);
            }
        }
        ProxyCommand::Unban(target) => {
            let msg = if !is_admin {
                translate(lang, ClientMsg::NoPermission("/unban"))
            } else {
                match crate::config::set_player_ban(state.config_path(), target, false) {
                    Ok(changed) => {
                        let _ = state.reload_current_async().await;
                        if changed {
                            format!("Unbanned player {target}.")
                        } else {
                            format!("Player {target} was not banned.")
                        }
                    }
                    Err(err) => format!("Failed to unban {target}: {err}"),
                }
            };
            if send_system_chat(client, client_compression, msg)
                .await
                .is_err()
            {
                return Some(ProxyExit::Closed);
            }
        }
        ProxyCommand::BanIp(ip) => {
            let msg = if !is_admin {
                translate(lang, ClientMsg::NoPermission("/ban-ip"))
            } else {
                match crate::config::set_ip_ban(state.config_path(), ip, true) {
                    Ok(changed) => match state.reload_current_async().await {
                        Ok(_) => {
                            if changed {
                                format!("Banned IP {ip}.")
                            } else {
                                format!("IP {ip} is already banned.")
                            }
                        }
                        Err(err) => format!("Failed to apply ban for {ip}: {err}"),
                    },
                    Err(err) => format!("Failed to ban IP {ip}: {err}"),
                }
            };
            if send_system_chat(client, client_compression, msg)
                .await
                .is_err()
            {
                return Some(ProxyExit::Closed);
            }
        }
        ProxyCommand::UnbanIp(ip) => {
            let msg = if !is_admin {
                translate(lang, ClientMsg::NoPermission("/unban-ip"))
            } else {
                match crate::config::set_ip_ban(state.config_path(), ip, false) {
                    Ok(changed) => match state.reload_current_async().await {
                        Ok(_) => {
                            if changed {
                                format!("Unbanned IP {ip}.")
                            } else {
                                format!("IP {ip} was not banned.")
                            }
                        }
                        Err(err) => format!("Failed to apply unban for {ip}: {err}"),
                    },
                    Err(err) => format!("Failed to unban IP {ip}: {err}"),
                }
            };
            if send_system_chat(client, client_compression, msg)
                .await
                .is_err()
            {
                return Some(ProxyExit::Closed);
            }
        }
        ProxyCommand::Whitelist(subcmd) => {
            let msg = if !is_admin {
                translate(lang, ClientMsg::NoPermission("/whitelist"))
            } else {
                let mut parts = subcmd.split_whitespace();
                match (parts.next(), parts.next()) {
                    (Some("on"), None) => {
                        match crate::config::set_whitelist_enabled(state.config_path(), true) {
                            Ok(_) => {
                                let _ = state.reload_current_async().await;
                                "Whitelist enabled.".to_owned()
                            }
                            Err(err) => format!("Failed to enable whitelist: {err}"),
                        }
                    }
                    (Some("off"), None) => {
                        match crate::config::set_whitelist_enabled(state.config_path(), false) {
                            Ok(_) => {
                                let _ = state.reload_current_async().await;
                                "Whitelist disabled.".to_owned()
                            }
                            Err(err) => format!("Failed to disable whitelist: {err}"),
                        }
                    }
                    (Some("add"), Some(player)) => {
                        match crate::config::set_whitelist_player(state.config_path(), player, true)
                        {
                            Ok(changed) => {
                                let _ = state.reload_current_async().await;
                                if changed {
                                    format!("Added {player} to whitelist.")
                                } else {
                                    format!("{player} is already whitelisted.")
                                }
                            }
                            Err(err) => format!("Failed to whitelist {player}: {err}"),
                        }
                    }
                    (Some("remove"), Some(player)) => {
                        match crate::config::set_whitelist_player(
                            state.config_path(),
                            player,
                            false,
                        ) {
                            Ok(changed) => {
                                let _ = state.reload_current_async().await;
                                if changed {
                                    format!("Removed {player} from whitelist.")
                                } else {
                                    format!("{player} was not whitelisted.")
                                }
                            }
                            Err(err) => format!("Failed to unwhitelist {player}: {err}"),
                        }
                    }
                    (None | Some("list"), None) => {
                        let cur = state.config.load();
                        format!(
                            "Whitelist: {} ({} players)",
                            if cur.whitelist_enabled { "on" } else { "off" },
                            cur.whitelist.len()
                        )
                    }
                    _ => "Usage: /whitelist <on|off|list|add <player>|remove <player>>".to_owned(),
                }
            };
            if send_system_chat(client, client_compression, msg)
                .await
                .is_err()
            {
                return Some(ProxyExit::Closed);
            }
        }
        ProxyCommand::RadProxy(subcmd) => {
            let msg = if !is_admin {
                translate(lang, ClientMsg::NoPermission("/radproxy"))
            } else if subcmd.eq_ignore_ascii_case("reload") {
                match state.reload_current_async().await {
                    Ok(radons) => translate(lang, ClientMsg::Reloaded(radons)),
                    Err(err) => format!("Failed to reload proxy config: {err}"),
                }
            } else if subcmd.eq_ignore_ascii_case("stats") {
                let snap = state.metrics.snapshot();
                let avg_rtt = state.metrics.average_rtt_ms();
                format!(
                    "RadProxy Stats | Online: {} | Held: {} | In: {} B ({} pkts) | Out: {} B ({} pkts) | Avg Ping: {} ms",
                    state.online_players.load(Ordering::Relaxed),
                    snap.held_sessions,
                    snap.bytes_in,
                    snap.packets_in,
                    snap.bytes_out,
                    snap.packets_out,
                    avg_rtt
                )
            } else if subcmd.eq_ignore_ascii_case("ping")
                || subcmd.to_ascii_lowercase().starts_with("ping ")
            {
                let avg_rtt = state.metrics.average_rtt_ms();
                format!("Proxy Average RTT: {avg_rtt} ms")
            } else if let Some(arg) = subcmd.strip_prefix("maintenance").map(str::trim) {
                match arg.to_ascii_lowercase().as_str() {
                    "on" => match crate::config::set_maintenance_mode(state.config_path(), true) {
                        Ok(changed) => {
                            if changed {
                                let _ = state.reload_current_async().await;
                            }
                            "Maintenance mode enabled.".to_owned()
                        }
                        Err(err) => format!("Failed to enable maintenance mode: {err}"),
                    },
                    "off" => {
                        match crate::config::set_maintenance_mode(state.config_path(), false) {
                            Ok(changed) => {
                                if changed {
                                    let _ = state.reload_current_async().await;
                                }
                                "Maintenance mode disabled.".to_owned()
                            }
                            Err(err) => format!("Failed to disable maintenance mode: {err}"),
                        }
                    }
                    _ => "Usage: /rp maintenance <on|off>".to_owned(),
                }
            } else {
                let snap = state.metrics.snapshot();
                format!(
                    "RadProxy | Online: {} | Connections: {} | Switches: {}",
                    state.online_players.load(Ordering::Relaxed),
                    snap.total_connections,
                    snap.server_switches
                )
            };
            if send_system_chat(client, client_compression, msg)
                .await
                .is_err()
            {
                return Some(ProxyExit::Closed);
            }
        }
        ProxyCommand::Lang(arg) => {
            let msg = if arg.is_empty() {
                translate(lang, ClientMsg::LangCurrent(lang))
            } else if arg.eq_ignore_ascii_case("auto") {
                player_lang.override_lang = None;
                let detected = player_lang.detected;
                translate(detected, ClientMsg::LangAuto(detected))
            } else if let Some(new_lang) = ClientLang::from_code(arg) {
                player_lang.override_lang = Some(new_lang);
                translate(new_lang, ClientMsg::LangSet(new_lang))
            } else {
                translate(lang, ClientMsg::LangUsage)
            };
            if send_system_chat(client, client_compression, msg)
                .await
                .is_err()
            {
                return Some(ProxyExit::Closed);
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
async fn process_backend_buf(
    client: &mut EncryptedStream,
    backend: &mut TcpStream,
    client_buf: &mut BytesMut,
    backend_buf: &mut BytesMut,
    out: &mut BytesMut,
    backend_state: &mut WireState,
    client_compression: Option<CompressionConfig>,
    backend_compression: Option<CompressionConfig>,
    commands_sent: &mut bool,
    pending_chat: &mut Option<String>,
    state: &Arc<ProxyState>,
    peer_addr: SocketAddr,
    username: &str,
    current_server: Option<&str>,
    last_pos: &mut PlayerHoldPos,
    legacy_protocol: bool,
    protocol_version: i32,
    cfg: &ProxyConfig,
    last_keepalive: &mut Option<(i64, tokio::time::Instant)>,
    peek_scratch: &mut Vec<u8>,
    peeker: &mut FramePeeker,
    recorder: &mut Option<TranscriptRecorder>,
    transcript_slot: &mut Option<ConfigTranscript>,
    ui_tracker: &mut PlayUiTracker,
) -> std::result::Result<(), ProxyExit> {
    let mut consumed = 0usize;
    let mut frames_forwarded: u64 = 0;
    let counted_frames: u64 = 0;
    let mut injected_packets: u64 = 0;
    out.clear();
    // Direct-write segment (item 8.11), as in `process_client_buf`:
    // while `dirty` is false the pending output is exactly
    // `backend_buf[seg_start..consumed]` verbatim and is written
    // straight to the (encrypted) client stream with no staging
    // copy — the stream's own pending buffer still copies per write,
    // so per-frame slices here are fine. The first segment-breaking
    // event (DeclareCommands merge, brand rewrite, injected proxy
    // commands after PlayLogin, transcoding) stages the clean prefix
    // into `out` once and sets `dirty`; flushes reset `seg_start`.
    let mut seg_start = 0usize;
    let mut dirty = false;
    // Bytes flushed mid-batch ahead of bungee dispatch (which may
    // switch servers); added to the final `bytes_out` accounting so
    // metrics match the pre-direct-write behaviour.
    let mut pre_flushed_bytes: u64 = 0;
    let same_compression = client_compression == backend_compression;
    let mut saw_play_login = false;

    if legacy_protocol && same_compression {
        while let FramePeek::Ready(rel_end) =
            peek_frame_status(&backend_buf[consumed..], cfg.max_packet_size)
        {
            consumed += rel_end;
            frames_forwarded += 1;
        }
        if matches!(
            peek_frame_status(&backend_buf[consumed..], cfg.max_packet_size),
            FramePeek::Invalid
        ) || backend_buf.len().saturating_sub(consumed) > cfg.max_packet_size.saturating_add(5)
        {
            return Err(ProxyExit::BackendClosed { kick_reason: None });
        }
        if consumed > 0 {
            let write_res = super::write_all_deadline(client, &backend_buf[..consumed]).await;
            backend_buf.advance(consumed);
            if write_res.is_err() {
                return Err(ProxyExit::Closed);
            }
            if frames_forwarded > 0 {
                state
                    .metrics
                    .packets_out
                    .fetch_add(frames_forwarded, Ordering::Relaxed);
                state
                    .metrics
                    .bytes_out
                    .fetch_add(consumed as u64, Ordering::Relaxed);
            }
        }
        return Ok(());
    }

    while let FramePeek::Ready(rel_end) =
        peek_frame_status(&backend_buf[consumed..], cfg.max_packet_size)
    {
        let frame_end = consumed + rel_end;
        frames_forwarded += 1;
        let frame = &backend_buf[consumed..frame_end];
        // One combined peek (256 = largest prefix any handler needs:
        // plugin channel; keepalive fits inside) supplies ID + prefix
        // in a single inflate, reusing `peek_scratch`.
        if same_compression
            && !legacy_protocol
            && let Some(peek_id) = peeker.peek_id_and_prefix(
                frame,
                backend_compression,
                |id| {
                    // Channel peeks need a prefix; keepalive needs its i64
                    // token; everything else is ID-only or fully decoded.
                    if id == PlayClientboundPluginMessage::ID {
                        BACKEND_PEEK_PREFIX
                    } else if id == KeepAliveClientbound::ID {
                        16
                    } else {
                        0
                    }
                },
                peek_scratch,
            )
        {
            // PlayLogin needs no body inspection: raw-forward it and
            // inject proxy DeclareCommands exactly as the full path does.
            if *backend_state == WireState::Play && peek_id == rad_core::packet::play::PlayLogin::ID
            {
                saw_play_login = true;
                if protocol_version == rad_core::PROTOCOL_VERSION && !*commands_sent {
                    // Injection breaks the verbatim segment: stage the
                    // clean prefix *including* this frame, then append
                    // the injected packet after it, preserving order.
                    if !dirty {
                        out.extend_from_slice(&backend_buf[seg_start..frame_end]);
                        dirty = true;
                    } else {
                        out.extend_from_slice(frame);
                    }
                    let live_is_admin = state
                        .current_config()
                        .admins
                        .contains(&username.to_ascii_lowercase());
                    encode_packet_with_compression_level(
                        &build_proxy_declare_commands(live_is_admin),
                        out,
                        client_compression.map(|c| c.threshold),
                        (cfg.compression_level >= 0).then_some(cfg.compression_level as u32),
                    )
                    .map_err(|_| ProxyExit::Closed)?;
                    *commands_sent = true;
                    injected_packets += 1;
                } else if dirty {
                    out.extend_from_slice(frame);
                }
                consumed = frame_end;
                continue;
            }
            // Plugin messages: peek only the channel; unrelated
            // channels raw-forward without full inflation. rp:r and
            // Bungee channels fall through to full decode below.
            if *backend_state == WireState::Play
                && peek_id == PlayClientboundPluginMessage::ID
                && let Some(channel) = peek_plugin_channel(peek_scratch)
                && channel != "rp:r"
                && channel != "bungeecord:main"
                && channel != "BungeeCord"
            {
                if dirty {
                    out.extend_from_slice(frame);
                }
                consumed = frame_end;
                continue;
            }
            // KeepAlive RTT: stamp the 777 token; other protocols
            // raw-forward below (IDs differ).
            if *backend_state == WireState::Play
                && peek_id == KeepAliveClientbound::ID
                && protocol_version == rad_core::PROTOCOL_VERSION
                && let Ok(ka) = KeepAliveClientbound::decode_body(&mut &peek_scratch[..])
            {
                *last_keepalive = Some((ka.id, tokio::time::Instant::now()));
                if dirty {
                    out.extend_from_slice(frame);
                }
                consumed = frame_end;
                continue;
            }
            // Conditionally uninspected: brand rewrite disabled,
            // kick-reason scanning disabled by configuration, or
            // non-777 keepalive (no RTT tracking).
            let dynamically_uninspected = (peek_id == ConfigClientboundPluginMessage::ID
                && cfg.proxy_brand.is_none())
                || ((peek_id == PlayDisconnect::ID || peek_id == ConfigurationDisconnect::ID)
                    && cfg.try_servers.is_empty()
                    && !cfg.seamless_restart)
                || (peek_id == KeepAliveClientbound::ID
                    && protocol_version != rad_core::PROTOCOL_VERSION);
            // Transcript/UI observation needs the decoded payload for
            // Configuration packets (recorder active) and tracked Play
            // UI packets; those bypass the raw-forward shortcut.
            let needs_observe_decode = (*backend_state == WireState::Configuration
                && recorder.is_some())
                || ui_tracker.observes_packet(peek_id);
            if !needs_observe_decode
                && (dynamically_uninspected
                    || !matches!(
                        peek_id,
                        StartConfiguration::ID
                            | FinishConfiguration::ID
                            | ConfigClientboundPluginMessage::ID
                            | SynchronizePlayerPosition::ID
                            | DeclareCommands::ID
                            | PlayClientboundPluginMessage::ID
                            | PlayDisconnect::ID
                            | ConfigurationDisconnect::ID
                            | KeepAliveClientbound::ID
                            | rad_core::packet::play::PlayLogin::ID
                    ))
            {
                if dirty {
                    out.extend_from_slice(frame);
                }
                consumed = frame_end;
                continue;
            }
        }
        let Ok(pkt) = decode_raw_frame_slice(frame, cfg.max_packet_size, backend_compression)
        else {
            return Err(ProxyExit::BackendClosed { kick_reason: None });
        };

        if *backend_state == WireState::Configuration
            && let Some(rec) = recorder.as_mut()
        {
            rec.observe_clientbound(pkt.id, &pkt.payload);
        }
        if *backend_state == WireState::Play {
            ui_tracker.observe_clientbound(pkt.id, &pkt.payload);
        }

        if !legacy_protocol {
            if *backend_state == WireState::Play && pkt.id == StartConfiguration::ID {
                // Backend-initiated reconfiguration.
                *backend_state = WireState::Configuration;
                *recorder = new_recorder(cfg, protocol_version);
            }
            if *backend_state == WireState::Configuration && pkt.id == FinishConfiguration::ID {
                *backend_state = WireState::Play;
                if let Some(rec) = recorder.take() {
                    let addr = backend.peer_addr().unwrap_or(peer_addr);
                    *transcript_slot = Some(rec.finalize(addr, protocol_version));
                }
            }

            if *backend_state == WireState::Configuration
                && pkt.id == ConfigClientboundPluginMessage::ID
                && let Some(ref brand) = cfg.proxy_brand
                && let Ok(plugin_pkt) =
                    ConfigClientboundPluginMessage::decode_body(&mut &pkt.payload[..])
                && plugin_pkt.channel == "minecraft:brand"
            {
                let replacement = ConfigClientboundPluginMessage {
                    channel: plugin_pkt.channel,
                    data: encode_brand_payload(brand),
                };
                // Rewrite breaks the segment: stage the clean prefix
                // before encoding the replacement into `out`.
                if !dirty {
                    out.extend_from_slice(&backend_buf[seg_start..consumed]);
                    dirty = true;
                }
                if encode_packet_with_compression_level(
                    &replacement,
                    out,
                    client_compression.map(|c| c.threshold),
                    (cfg.compression_level >= 0).then_some(cfg.compression_level as u32),
                )
                .is_ok()
                {
                    consumed = frame_end;
                    continue;
                }
            }

            if *backend_state == WireState::Play
                && pkt.id == SynchronizePlayerPosition::ID
                && let Ok(pos) = SynchronizePlayerPosition::decode_body(&mut &pkt.payload[..])
            {
                last_pos.x = pos.x;
                last_pos.y = pos.y;
                last_pos.z = pos.z;
                last_pos.yaw = pos.yaw;
                last_pos.pitch = pos.pitch;
                last_pos.valid = true;
            }

            if *backend_state == WireState::Play
                && pkt.id == KeepAliveClientbound::ID
                && protocol_version == rad_core::PROTOCOL_VERSION
                && let Ok(ka) = KeepAliveClientbound::decode_body(&mut &pkt.payload[..])
            {
                *last_keepalive = Some((ka.id, tokio::time::Instant::now()));
            }

            if *backend_state == WireState::Play && pkt.id == DeclareCommands::ID {
                *commands_sent = true;
                if let Ok(backend_cmds) = DeclareCommands::decode_body(&mut &pkt.payload[..]) {
                    // Live admin state (reload may have granted/revoked
                    // mid-session); computed only for relevant packets.
                    let live_is_admin = state
                        .current_config()
                        .admins
                        .contains(&username.to_ascii_lowercase());
                    let merged = merge_declare_commands(backend_cmds, live_is_admin);
                    // Merged replacement breaks the segment (see brand).
                    if !dirty {
                        out.extend_from_slice(&backend_buf[seg_start..consumed]);
                        dirty = true;
                    }
                    if encode_packet_with_compression_level(
                        &merged,
                        out,
                        client_compression.map(|c| c.threshold),
                        (cfg.compression_level >= 0).then_some(cfg.compression_level as u32),
                    )
                    .is_ok()
                    {
                        consumed = frame_end;
                        continue;
                    }
                }
            }

            // Peek the channel without copying the payload; decode only
            // for channels this proxy actually handles.
            let plugin_channel = if *backend_state == WireState::Play
                && pkt.id == PlayClientboundPluginMessage::ID
            {
                peek_plugin_channel(&pkt.payload)
            } else {
                None
            };
            if plugin_channel == Some("rp:r") {
                if let Ok(addr) = backend.peer_addr() {
                    state.backend_probes.mark_restarting(addr);
                    // Plan 10.1: the backend just signalled its restart
                    // on rp:r — this is the production path that drives
                    // the restart MOTD, keyed by this backend's addr.
                    // Cleared again only when a held or joining player
                    // actually (re)connects to that same addr (login.rs).
                    state.set_backend_restarting_for(addr, true);
                }
                let flushed_bytes = if dirty {
                    out.len() as u64
                } else {
                    (consumed - seg_start) as u64
                };
                let write_res = if dirty {
                    if out.is_empty() {
                        Ok(())
                    } else {
                        super::write_all_deadline(client, out).await
                    }
                } else {
                    super::write_all_deadline(client, &backend_buf[seg_start..consumed]).await
                };
                if write_res.is_err() {
                    return Err(ProxyExit::Closed);
                }
                state
                    .metrics
                    .packets_out
                    .fetch_add(frames_forwarded - 1 - counted_frames, Ordering::Relaxed);
                state
                    .metrics
                    .bytes_out
                    .fetch_add(flushed_bytes, Ordering::Relaxed);
                backend_buf.advance(frame_end);
                return Err(ProxyExit::BackendClosed { kick_reason: None });
            }

            if cfg.bungeecord_messaging
                && (plugin_channel == Some("bungeecord:main")
                    || plugin_channel == Some("BungeeCord"))
                && let Ok(plugin_pkt) =
                    PlayClientboundPluginMessage::decode_body(&mut &pkt.payload[..])
                && let Some(req) = parse_bungee_request(&plugin_pkt.data)
            {
                // `dispatch_bungee_request` may flush `out` itself
                // before a server switch; flush the pending segment
                // first (direct slice when clean, `out` when dirty)
                // so ordering is preserved either way. The bungee
                // frame is consumed by the handler, restarting the
                // segment after it.
                let pre_flush = if dirty {
                    if out.is_empty() {
                        Ok(())
                    } else {
                        super::write_all_deadline(client, out).await
                    }
                } else {
                    super::write_all_deadline(client, &backend_buf[seg_start..consumed]).await
                };
                if pre_flush.is_err() {
                    return Err(ProxyExit::Closed);
                }
                pre_flushed_bytes += if dirty {
                    out.len() as u64
                } else {
                    (consumed - seg_start) as u64
                };
                out.clear();
                dirty = false;
                if let Some(exit) = dispatch_bungee_request(
                    req,
                    &plugin_pkt.channel,
                    client,
                    backend,
                    client_buf,
                    out,
                    client_compression,
                    backend_compression,
                    state,
                    peer_addr,
                    username,
                    current_server,
                )
                .await
                {
                    backend_buf.advance(frame_end);
                    return Err(exit);
                }
                consumed = frame_end;
                seg_start = frame_end;
                continue;
            }

            if !cfg.try_servers.is_empty() || cfg.seamless_restart {
                let kick_reason =
                    if *backend_state == WireState::Play && pkt.id == PlayDisconnect::ID {
                        PlayDisconnect::decode_body(&mut &pkt.payload[..])
                            .ok()
                            .map(|p| p.reason)
                    } else if *backend_state == WireState::Configuration
                        && pkt.id == ConfigurationDisconnect::ID
                    {
                        ConfigurationDisconnect::decode_body(&mut &pkt.payload[..])
                            .ok()
                            .map(|p| p.reason)
                    } else {
                        None
                    };
                if let Some(reason) = kick_reason {
                    let flushed_bytes = if dirty {
                        out.len() as u64
                    } else {
                        (consumed - seg_start) as u64
                    };
                    let write_res = if dirty {
                        if out.is_empty() {
                            Ok(())
                        } else {
                            super::write_all_deadline(client, out).await
                        }
                    } else {
                        super::write_all_deadline(client, &backend_buf[seg_start..consumed]).await
                    };
                    if write_res.is_err() {
                        return Err(ProxyExit::Closed);
                    }
                    state
                        .metrics
                        .packets_out
                        .fetch_add(frames_forwarded - 1 - counted_frames, Ordering::Relaxed);
                    state
                        .metrics
                        .bytes_out
                        .fetch_add(flushed_bytes, Ordering::Relaxed);
                    backend_buf.advance(frame_end);
                    return Err(ProxyExit::BackendClosed {
                        kick_reason: Some(reason),
                    });
                }
            }
        }

        if same_compression {
            if dirty {
                out.extend_from_slice(frame);
            }
        } else {
            if !dirty {
                out.extend_from_slice(&backend_buf[seg_start..consumed]);
                dirty = true;
            }
            if encode_frame_with_compression_level(
                pkt.id,
                &pkt.payload,
                out,
                client_compression.map(|c| c.threshold),
                (cfg.compression_level >= 0).then_some(cfg.compression_level as u32),
            )
            .is_err()
            {
                return Err(ProxyExit::Closed);
            }
        }
        if protocol_version == rad_core::PROTOCOL_VERSION
            && *backend_state == WireState::Play
            && pkt.id == rad_core::packet::play::PlayLogin::ID
        {
            saw_play_login = true;
            if !*commands_sent {
                // Injection must follow this frame in `out`: when the
                // frame is still only in the clean segment, stage the
                // segment including it first.
                if !dirty {
                    out.extend_from_slice(&backend_buf[seg_start..frame_end]);
                    dirty = true;
                }
                let live_is_admin = state
                    .current_config()
                    .admins
                    .contains(&username.to_ascii_lowercase());
                encode_packet_with_compression_level(
                    &build_proxy_declare_commands(live_is_admin),
                    out,
                    client_compression.map(|c| c.threshold),
                    (cfg.compression_level >= 0).then_some(cfg.compression_level as u32),
                )
                .map_err(|_| ProxyExit::Closed)?;
                *commands_sent = true;
                injected_packets += 1;
            }
        }
        consumed = frame_end;
    }

    if matches!(
        peek_frame_status(&backend_buf[consumed..], cfg.max_packet_size),
        FramePeek::Invalid
    ) || backend_buf.len().saturating_sub(consumed) > cfg.max_packet_size.saturating_add(5)
    {
        return Err(ProxyExit::BackendClosed { kick_reason: None });
    }

    // One write for the batch: verbatim segment straight from the
    // read buffer to the client stream when clean (the stream copies
    // into its encrypted pending buffer per write, as before), or
    // the staged buffer when dirty.
    let out_len = pre_flushed_bytes
        + if dirty {
            out.len() as u64
        } else {
            (consumed - seg_start) as u64
        };
    let write_res = if dirty {
        if out.is_empty() {
            Ok(())
        } else {
            super::write_all_deadline(client, out).await
        }
    } else if consumed > seg_start {
        // Never issue a 0-byte write (see process_client_buf).
        super::write_all_deadline(client, &backend_buf[seg_start..consumed]).await
    } else {
        Ok(())
    };
    backend_buf.advance(consumed);
    if write_res.is_err() {
        return Err(ProxyExit::Closed);
    }
    let uncounted_packets = (frames_forwarded - counted_frames) + injected_packets;
    if uncounted_packets > 0 {
        state
            .metrics
            .packets_out
            .fetch_add(uncounted_packets, Ordering::Relaxed);
    }
    if out_len > 0 {
        state
            .metrics
            .bytes_out
            .fetch_add(out_len, Ordering::Relaxed);
    }

    if saw_play_login
        && let Some(msg) = pending_chat.take()
        && send_system_chat(client, client_compression, msg)
            .await
            .is_err()
    {
        return Err(ProxyExit::Closed);
    }

    Ok(())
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

#[allow(clippy::too_many_arguments)]
pub(super) async fn dispatch_bungee_request(
    req: BungeeRequest,
    channel: &str,
    client: &mut EncryptedStream,
    backend: &mut TcpStream,
    client_buf: &mut BytesMut,
    out: &mut BytesMut,
    client_compression: Option<CompressionConfig>,
    backend_compression: Option<CompressionConfig>,
    state: &ProxyState,
    peer_addr: SocketAddr,
    username: &str,
    current_server: Option<&str>,
) -> Option<ProxyExit> {
    // Read the LIVE config per backend plugin message (dispatch is
    // per-plugin-message, not per-packet, so this is cheap): revoking
    // `backend_privileged_actions` via reload must apply to sessions that
    // are already connected, matching admin commands. The `cfg` snapshot
    // captured when the session started is deliberately not used here.
    let live_cfg = state.current_config();
    let cfg = &*live_cfg;
    if !cfg.backend_privileged_actions && req.is_privileged_for(username) {
        warn!(%username, kind = req.name(), "blocked backend BungeeCord action requiring backend_privileged_actions (backend_privileged_actions = false)");
        return None;
    }
    // Unprivileged backends may list only their OWN session server's
    // players: a specific-server PlayerList for any other server is
    // silently unanswered (same no-reply style as the privileged
    // block above; "ALL" is already blocked by is_privileged_for).
    if !cfg.backend_privileged_actions
        && let BungeeRequest::PlayerList { server } = &req
        && !server.eq_ignore_ascii_case("ALL")
        && !current_server.is_some_and(|cur| cur.eq_ignore_ascii_case(server))
    {
        warn!(%username, server = %server, "blocked unprivileged backend PlayerList for other server");
        return None;
    }
    match req {
        BungeeRequest::Connect { server } => {
            if let Some((name, addr)) = state.resolve_named_target_for_user(username, &server, cfg)
            {
                if !out.is_empty() && super::write_all_deadline(client, out).await.is_err() {
                    return Some(ProxyExit::Closed);
                }
                out.clear();
                if begin_server_switch(client, client_buf, client_compression, cfg)
                    .await
                    .is_ok()
                {
                    return Some(ProxyExit::Switch { name, addr });
                }
                return Some(ProxyExit::Closed);
            }
        }
        BungeeRequest::ConnectOther { player, server } => {
            if let Some((name, addr)) = state.resolve_named_target_for_user(&player, &server, cfg) {
                state.send_player(&player, &name, addr);
            }
        }
        BungeeRequest::Ip => {
            let mut resp = BytesMut::new();
            write_bungee_utf(&mut resp, "IP");
            write_bungee_utf(&mut resp, &peer_addr.ip().to_string());
            resp.extend_from_slice(&peer_addr.port().to_be_bytes());
            let _ = send_bungee_reply(backend, channel, resp.to_vec(), backend_compression).await;
        }
        BungeeRequest::PlayerCount { server } => {
            let count = if server.eq_ignore_ascii_case("ALL") {
                state.online_players.load(Ordering::Relaxed)
            } else {
                state
                    .server_player_counts()
                    .get(&server)
                    .copied()
                    .unwrap_or(0) as i32
            };
            let mut resp = BytesMut::new();
            write_bungee_utf(&mut resp, "PlayerCount");
            write_bungee_utf(&mut resp, &server);
            resp.extend_from_slice(&count.to_be_bytes());
            let _ = send_bungee_reply(backend, channel, resp.to_vec(), backend_compression).await;
        }
        BungeeRequest::PlayerList { server } => {
            let names = if server.eq_ignore_ascii_case("ALL") {
                state.online_player_names(None)
            } else {
                state.online_player_names(Some(&server))
            };
            let mut resp = BytesMut::new();
            write_bungee_utf(&mut resp, "PlayerList");
            write_bungee_utf(&mut resp, &server);
            write_bungee_utf(&mut resp, &names.join(", "));
            let _ = send_bungee_reply(backend, channel, resp.to_vec(), backend_compression).await;
        }
        BungeeRequest::GetServers => {
            let mut names: Vec<&str> = cfg.servers.keys().map(String::as_str).collect();
            names.sort_unstable();
            let mut resp = BytesMut::new();
            write_bungee_utf(&mut resp, "GetServers");
            write_bungee_utf(&mut resp, &names.join(", "));
            let _ = send_bungee_reply(backend, channel, resp.to_vec(), backend_compression).await;
        }
        BungeeRequest::Message { player, message } => {
            if player.eq_ignore_ascii_case("ALL") {
                state.alert_all(&message);
            } else if let Some(p) = super::lock_recover(&state.active_players, "active_players")
                .get(&player.to_ascii_lowercase())
            {
                let _ = try_send_control(&p.tx, PlayerControl::SystemChat(Arc::from(message)));
            }
        }
        BungeeRequest::KickPlayer { player, reason } => {
            state.kick_player_force_async(&player, &reason).await;
        }
        BungeeRequest::Uuid => {
            if let Some(uuid) = state.player_uuid(username) {
                let mut reply = BytesMut::new();
                write_bungee_utf(&mut reply, "UUID");
                write_bungee_utf(&mut reply, &uuid.simple().to_string());
                let _ =
                    send_bungee_reply(backend, channel, reply.to_vec(), backend_compression).await;
            }
        }
        BungeeRequest::UuidOther { player } => {
            if let Some(uuid) = state.player_uuid(&player) {
                let mut reply = BytesMut::new();
                write_bungee_utf(&mut reply, "UUIDOther");
                write_bungee_utf(&mut reply, &player);
                write_bungee_utf(&mut reply, &uuid.simple().to_string());
                let _ =
                    send_bungee_reply(backend, channel, reply.to_vec(), backend_compression).await;
            }
        }
        BungeeRequest::ServerIp { server } => {
            if let Some((_, addr)) = state.resolve_named_target(&server, cfg) {
                let mut reply = BytesMut::new();
                write_bungee_utf(&mut reply, "ServerIP");
                write_bungee_utf(&mut reply, &server);
                write_bungee_utf(&mut reply, &addr.ip().to_string());
                reply.extend_from_slice(&addr.port().to_be_bytes());
                let _ =
                    send_bungee_reply(backend, channel, reply.to_vec(), backend_compression).await;
            }
        }
        BungeeRequest::Forward {
            server,
            channel: fwd_channel,
            data,
        } => {
            let _ = state.forward_to_server(&server, &fwd_channel, &data);
        }
        BungeeRequest::ForwardToPlayer {
            player,
            channel: fwd_channel,
            data,
        } => {
            let _ = state.forward_to_player(&player, &fwd_channel, &data);
        }
    }
    None
}

async fn send_transfer_for_state(
    client: &mut EncryptedStream,
    state: WireState,
    compression: Option<CompressionConfig>,
    host: &str,
    port: u16,
) {
    let mut out = BytesMut::new();
    let res = match state {
        WireState::Configuration => encode_packet_with_compression(
            &rad_core::packet::configuration::ConfigTransfer {
                host: host.to_owned(),
                port: VarInt(i32::from(port)),
            },
            &mut out,
            compression.map(|c| c.threshold),
        ),
        WireState::Play => encode_packet_with_compression(
            &rad_core::packet::play::PlayTransfer {
                host: host.to_owned(),
                port: VarInt(i32::from(port)),
            },
            &mut out,
            compression.map(|c| c.threshold),
        ),
        _ => return,
    };
    if res.is_ok() {
        let _ = super::write_all_deadline(client, &out).await;
    }
}

#[allow(dead_code)]
pub(super) fn inspect_play_disconnect(
    raw_frame: &[u8],
    compression: Option<CompressionConfig>,
) -> Option<String> {
    let pkt = decode_raw_frame_slice(raw_frame, DEFAULT_MAX_PACKET_SIZE, compression).ok()?;
    if pkt.id != PlayDisconnect::ID {
        return None;
    }
    let body = PlayDisconnect::decode_body(&mut &pkt.payload[..]).ok()?;
    Some(format_nbt_reason(&body.reason))
}

pub(super) async fn send_bungee_reply(
    backend: &mut TcpStream,
    channel: &str,
    data: Vec<u8>,
    compression: Option<CompressionConfig>,
) -> Result<()> {
    let reply = PlayServerboundPluginMessage {
        channel: channel.to_owned(),
        data,
    };
    let mut out = BytesMut::new();
    encode_packet_with_compression(&reply, &mut out, compression.map(|c| c.threshold))?;
    super::write_all_deadline(backend, &out).await?;
    Ok(())
}

pub(super) async fn send_system_chat(
    client: &mut EncryptedStream,
    compression: Option<CompressionConfig>,
    message: String,
) -> Result<()> {
    let pkt = SystemChatMessage {
        content: NbtTag::String(message),
        overlay: false,
    };
    let mut out = BytesMut::new();
    encode_packet_with_compression(&pkt, &mut out, compression.map(|c| c.threshold))?;
    super::write_all_deadline(client, &out).await?;
    Ok(())
}

pub(super) fn format_unknown_server_message(
    target: &str,
    username: &str,
    cfg: &ProxyConfig,
) -> String {
    // Only servers this player may access (see format_glist_message):
    // enumerating restricted backends here would leak them the same way.
    let mut names: Vec<&str> = cfg
        .servers
        .keys()
        .map(String::as_str)
        .filter(|name| can_access_server(username, name, cfg))
        .collect();
    names.sort_unstable();
    format!("Unknown server '{target}'. Available: {}", names.join(", "))
}

pub(super) fn format_server_list_message(
    state: &ProxyState,
    username: &str,
    current_server: Option<&str>,
    cfg: &ProxyConfig,
) -> String {
    let counts = state.server_player_counts();
    // Only servers this player may access: listing restricted servers
    // would enumerate backends they cannot join.
    let mut names: Vec<&str> = cfg
        .servers
        .keys()
        .map(String::as_str)
        .filter(|name| can_access_server(username, name, cfg))
        .collect();
    names.sort_unstable();
    let entries: Vec<String> = names
        .into_iter()
        .map(|name| {
            let count = counts.get(name).copied().unwrap_or(0);
            if current_server == Some(name) {
                format!("{name}* ({count})")
            } else {
                format!("{name} ({count})")
            }
        })
        .collect();
    format!("Servers: {}", entries.join(", "))
}

pub(super) fn format_glist_message(
    state: &ProxyState,
    username: &str,
    cfg: &ProxyConfig,
) -> String {
    let total = state.online_players.load(Ordering::Relaxed);
    let counts = state.server_player_counts();
    // Only servers this player may access (see format_server_list_message).
    let mut names: Vec<&str> = cfg
        .servers
        .keys()
        .map(String::as_str)
        .filter(|name| can_access_server(username, name, cfg))
        .collect();
    names.sort_unstable();
    let per_server: Vec<String> = names
        .into_iter()
        .map(|name| format!("{name}: {}", counts.get(name).copied().unwrap_or(0)))
        .collect();
    if per_server.is_empty() {
        format!("Total players online: {total}")
    } else {
        format!("Total players online: {total} ({})", per_server.join(", "))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FramePeek {
    Incomplete,
    Ready(usize),
    Invalid,
}

pub(super) fn peek_frame_status(buf: &[u8], max_packet_size: usize) -> FramePeek {
    if buf.is_empty() {
        return FramePeek::Incomplete;
    }
    let mut peek = buf;
    let frame_len = match VarInt::decode(&mut peek) {
        Ok(v) => v.0,
        Err(_) => {
            // A Minecraft VarInt is at most 5 bytes; if we already have 5+ bytes or a
            // byte without continuation bit failed, the length prefix is malformed.
            let incomplete_varint = buf.len() < 5 && buf.iter().all(|b| (b & 0x80) != 0);
            return if incomplete_varint {
                FramePeek::Incomplete
            } else {
                FramePeek::Invalid
            };
        }
    };
    if frame_len <= 0 || (frame_len as usize) > max_packet_size {
        return FramePeek::Invalid;
    }
    let header_len = buf.len() - peek.len();
    let frame_end = header_len + frame_len as usize;
    if buf.len() >= frame_end {
        FramePeek::Ready(frame_end)
    } else {
        FramePeek::Incomplete
    }
}

#[allow(dead_code)]
pub(super) fn peek_raw_frame_end(buf: &[u8], max_packet_size: usize) -> Option<usize> {
    match peek_frame_status(buf, max_packet_size) {
        FramePeek::Ready(end) => Some(end),
        FramePeek::Incomplete | FramePeek::Invalid => None,
    }
}

#[allow(dead_code)]
pub(super) fn inspect_proxy_command(
    raw_frame: &[u8],
    compression: Option<CompressionConfig>,
) -> Option<ProxyCommand<'_>> {
    let mut slice = raw_frame;
    let _frame_len = VarInt::decode(&mut slice).ok()?;
    if compression.is_some() {
        let data_len = VarInt::decode(&mut slice).ok()?.0;
        if data_len != 0 {
            return None;
        }
    }
    let packet_id = VarInt::decode(&mut slice).ok()?.0;
    if packet_id != ChatCommand::ID && packet_id != SIGNED_CHAT_COMMAND_ID {
        return None;
    }
    parse_proxy_command_payload(slice)
}

/// Serverbound `Chat Command Signed` packet id in Play (`0x08` in protocol 777).
///
/// The payload starts with the same `String command` field as [`ChatCommand`],
/// followed by the timestamp, salt, argument signatures, and last-seen update.
pub(super) const SIGNED_CHAT_COMMAND_ID: i32 = 0x08;

/// Peeks the channel string of a clientbound plugin-message payload
/// (`String channel` + opaque data) without copying the data.
fn peek_plugin_channel(payload: &[u8]) -> Option<&str> {
    let mut slice = payload;
    let len = VarInt::decode(&mut slice).ok()?.0;
    let len = usize::try_from(len).ok()?;
    if len > slice.len() {
        return None;
    }
    core::str::from_utf8(&slice[..len]).ok()
}

pub(super) fn parse_proxy_command_payload(mut slice: &[u8]) -> Option<ProxyCommand<'_>> {
    // ChatCommand wire format: VarInt string length + UTF-8 command bytes.
    let cmd_len = VarInt::decode(&mut slice).ok()?.0;
    if cmd_len <= 0 || (cmd_len as usize) > slice.len() {
        return None;
    }
    let cmd = core::str::from_utf8(&slice[..cmd_len as usize])
        .ok()?
        .trim();
    if cmd == "server" {
        return Some(ProxyCommand::ServerList);
    }
    if let Some(target) = cmd.strip_prefix("server ") {
        let target = target.trim();
        return if target.is_empty() {
            Some(ProxyCommand::ServerList)
        } else {
            Some(ProxyCommand::ServerSwitch(target))
        };
    }
    if cmd == "glist" {
        return Some(ProxyCommand::Glist);
    }
    if let Some(target) = cmd.strip_prefix("find ") {
        let target = target.trim();
        if !target.is_empty() {
            return Some(ProxyCommand::Find(target));
        }
    }
    if let Some(rest) = cmd.strip_prefix("send ") {
        let mut parts = rest.split_whitespace();
        if let (Some(target), Some(server)) = (parts.next(), parts.next()) {
            return Some(ProxyCommand::Send { target, server });
        }
    }
    if let Some(msg) = cmd.strip_prefix("alert ") {
        let msg = msg.trim();
        if !msg.is_empty() {
            return Some(ProxyCommand::Alert(msg));
        }
    }
    if let Some(rest) = cmd.strip_prefix("kick ") {
        let rest = rest.trim();
        if let Some((target, reason)) = rest.split_once(char::is_whitespace) {
            let reason = reason.trim();
            return Some(ProxyCommand::Kick {
                target,
                reason: if reason.is_empty() {
                    "Kicked by an administrator."
                } else {
                    reason
                },
            });
        } else if !rest.is_empty() {
            return Some(ProxyCommand::Kick {
                target: rest,
                reason: "Kicked by an administrator.",
            });
        }
    }
    if let Some(target) = cmd.strip_prefix("ban ") {
        let target = target.trim();
        if !target.is_empty() {
            return Some(ProxyCommand::Ban(target));
        }
    }
    if let Some(target) = cmd.strip_prefix("unban ") {
        let target = target.trim();
        if !target.is_empty() {
            return Some(ProxyCommand::Unban(target));
        }
    }
    if let Some(ip) = cmd.strip_prefix("ban-ip ") {
        let ip = ip.trim();
        if !ip.is_empty() {
            return Some(ProxyCommand::BanIp(ip));
        }
    }
    if let Some(ip) = cmd.strip_prefix("unban-ip ") {
        let ip = ip.trim();
        if !ip.is_empty() {
            return Some(ProxyCommand::UnbanIp(ip));
        }
    }
    if cmd == "whitelist" {
        return Some(ProxyCommand::Whitelist("list"));
    }
    if let Some(sub) = cmd.strip_prefix("whitelist ") {
        return Some(ProxyCommand::Whitelist(sub.trim()));
    }
    if cmd == "lang" {
        return Some(ProxyCommand::Lang(""));
    }
    if let Some(arg) = cmd.strip_prefix("lang ") {
        return Some(ProxyCommand::Lang(arg.trim()));
    }
    if cmd == "radproxy" || cmd == "rp" {
        return Some(ProxyCommand::RadProxy("info"));
    }
    if let Some(sub) = cmd
        .strip_prefix("radproxy ")
        .or_else(|| cmd.strip_prefix("rp "))
    {
        let sub = sub.trim();
        return Some(ProxyCommand::RadProxy(if sub.is_empty() {
            "info"
        } else {
            sub
        }));
    }
    None
}

#[cfg(test)]
mod keepalive_rtt_tests {
    use super::take_keepalive_rtt;

    #[test]
    fn matching_token_is_consumed_mismatch_is_retained() {
        let sent_at = tokio::time::Instant::now();
        let mut slot = Some((7, sent_at));
        assert_eq!(take_keepalive_rtt(&mut slot, 8), None);
        assert_eq!(slot, Some((7, sent_at)));
        assert_eq!(take_keepalive_rtt(&mut slot, 7), Some(sent_at));
        assert_eq!(slot, None);
        assert_eq!(take_keepalive_rtt(&mut slot, 7), None);
    }
}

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
}
