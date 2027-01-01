//! Holding joins and live sessions across backend restarts: coalesced
//! status probes, join/restart hold loops, freeze-in-place, and the
//! control messages buffered while a player is held.

use super::super::*;
use super::handshake::probe_status_ping;
use super::*;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct PlayerHoldPos {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub yaw: f32,
    pub pitch: f32,
    pub valid: bool,
}

pub(crate) enum HoldResult {
    /// Reconnected to a backend (the original, or the limbo server
    /// when escalated): carries the resolved name/address so the
    /// caller can update its current-server bookkeeping, plus any
    /// control messages buffered during the hold (plan 10.2).
    Reconnected {
        name: Option<String>,
        addr: SocketAddr,
        stream: TcpStream,
        queued: std::collections::VecDeque<PlayerControl>,
    },
    /// Hold budget expired. `limbo_failed` records that a limbo
    /// escalation connect was attempted and failed, so the caller's
    /// final disconnect can say the backend is unreachable rather
    /// than merely restarting.
    Timeout {
        limbo_failed: bool,
    },
    ClientClosed,
}

/// RAII gauge for `held_sessions`: +1 on creation, -1 on drop (every
/// hold-loop exit path).
struct HeldSessionGuard<'a>(&'a crate::metrics::ProxyMetrics);

impl<'a> HeldSessionGuard<'a> {
    fn new(metrics: &'a crate::metrics::ProxyMetrics) -> Self {
        metrics.held_sessions.fetch_add(1, Ordering::Relaxed);
        Self(metrics)
    }
}

impl Drop for HeldSessionGuard<'_> {
    fn drop(&mut self) {
        self.0.held_sessions.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Which question a coalesced probe answers. The two kinds ask
/// opposite questions about the same backend (`probe_ready`: does it
/// answer a status ping? `stopped_accepting`: after a grace sleep,
/// does it *not*?), so they must never share an in-flight probe —
/// coalescing is keyed by `(SocketAddr, ProbeKind)`, not address alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ProbeKind {
    Ready,
    StoppedAccepting,
}

type ProbeReceiver = tokio::sync::watch::Receiver<Option<bool>>;
type PendingProbes = std::sync::Arc<
    std::sync::Mutex<std::collections::HashMap<(SocketAddr, ProbeKind), ProbeReceiver>>,
>;

/// Share only in-flight checks, so a mass disconnect doesn't open one probe per player.
/// Completed results are not cached: the backend can stop or return at any time.
#[derive(Default)]
pub(crate) struct BackendProbes {
    pending: PendingProbes,
    restarting:
        std::sync::Arc<std::sync::Mutex<std::collections::HashMap<SocketAddr, std::time::Instant>>>,
}

pub(crate) fn strip_formatting_and_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '§' {
            let _ = chars.next();
            continue;
        }
        if c == '<' {
            for inner in chars.by_ref() {
                if inner == '>' {
                    break;
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// Outcome of one coalesced backend probe (plan 10.3).
///
/// `Unknown` is reserved for probe-infrastructure failure (the probe
/// task died / its watch channel closed before delivering a result);
/// it is deliberately distinct from a completed `NotReady` answer so
/// callers can choose fail-closed vs fail-open per use:
/// [`BackendProbes::probe_ready`] treats `Unknown` as not ready,
/// [`BackendProbes::stopped_accepting`] treats it as "not stopped".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProbeOutcome {
    /// Probe completed and reported the backend ready (for
    /// `stopped_accepting`'s inverted probe: reported stopped).
    Ready,
    /// Probe completed and reported the backend not ready.
    NotReady,
    /// Probe infrastructure failed before any answer was delivered.
    Unknown,
}

impl BackendProbes {
    pub(crate) fn mark_restarting(&self, addr: SocketAddr) {
        super::lock_recover(&self.restarting, "restarting backends")
            .insert(addr, std::time::Instant::now());
    }

    pub(crate) fn is_marked_restarting(&self, addr: SocketAddr) -> bool {
        let mut guard = super::lock_recover(&self.restarting, "restarting backends");
        if let Some(ts) = guard.get(&addr) {
            if ts.elapsed() < Duration::from_secs(10) {
                return true;
            }
            guard.remove(&addr);
        }
        false
    }

    /// Coalesced readiness probe for hold loops: concurrent held players
    /// share one in-flight status ping per backend instead of probing
    /// per player per poll. Fail-closed (plan 10.3): an `Unknown`
    /// outcome (dead probe task) counts as not ready, so hold loops
    /// never connect on unverified infrastructure failure.
    pub(crate) async fn probe_ready(&self, addr: SocketAddr) -> bool {
        matches!(
            self.check_with(addr, ProbeKind::Ready, probe_status_ping(addr))
                .await,
            ProbeOutcome::Ready
        )
    }

    pub(super) async fn stopped_accepting(&self, addr: SocketAddr) -> bool {
        if self.is_marked_restarting(addr) {
            return true;
        }
        // The inverted probe answers `true` = "stopped accepting".
        // `Unknown` (plan 10.3) must not claim the backend stopped:
        // only a completed `Ready` outcome does.
        matches!(
            self.check_with(addr, ProbeKind::StoppedAccepting, async move {
                tokio::time::sleep(Duration::from_millis(100)).await;
                !probe_status_ping(addr).await
            })
            .await,
            ProbeOutcome::Ready
        )
    }

    async fn check_with<F>(&self, addr: SocketAddr, kind: ProbeKind, probe: F) -> ProbeOutcome
    where
        F: std::future::Future<Output = bool> + Send + 'static,
    {
        let key = (addr, kind);
        let mut rx = {
            let mut pending = super::lock_recover(&self.pending, "backend probes");
            if let Some(rx) = pending.get(&key) {
                rx.clone()
            } else {
                let (tx, rx) = tokio::sync::watch::channel(None);
                pending.insert(key, rx.clone());
                let pending = std::sync::Arc::clone(&self.pending);
                tokio::spawn(async move {
                    let result = probe.await;
                    // Send BEFORE removing the pending entry (plan
                    // 10.3): while the entry is still registered, a
                    // new caller of the same kind coalesces onto this
                    // receiver and observes the just-delivered result
                    // instead of spawning a duplicate probe in the
                    // window between removal and delivery.
                    // `watch::send` is non-blocking and the pending
                    // lock is not held across it, so the swap cannot
                    // deadlock. Removal is scoped to this probe's
                    // own `(addr, kind)` key.
                    let _ = tx.send(Some(result));
                    let mut pending = super::lock_recover(&pending, "backend probes");
                    pending.remove(&key);
                });
                rx
            }
        };
        loop {
            if let Some(result) = *rx.borrow_and_update() {
                return if result {
                    ProbeOutcome::Ready
                } else {
                    ProbeOutcome::NotReady
                };
            }
            if rx.changed().await.is_err() {
                // Sender dropped without delivering: probe task died.
                // Evict the dead pending entry for this kind only
                // (best-effort: a racing caller may already have
                // replaced it, and removing that newer entry only
                // costs one extra probe) so the next caller spawns a
                // fresh probe instead of being stuck on this corpse
                // forever.
                let mut pending = super::lock_recover(&self.pending, "backend probes");
                pending.remove(&key);
                return ProbeOutcome::Unknown;
            }
        }
    }
}

/// Sends the final disconnect packet when a hold ends for good
/// (timeout, or a `Kick` control received mid-hold): the packet form
/// follows the client's current wire state (`LoginDisconnect` in
/// Login, `ConfigurationDisconnect` in Configuration, `PlayDisconnect`
/// in Play) via [`send_disconnect_for_state`], bounded to 2 s so a
/// non-reading client cannot park the session teardown. Only used on
/// FINAL hold exits — never per retry — and errors are ignored
/// because the socket is being closed either way.
pub(crate) async fn send_hold_disconnect(
    client: &mut EncryptedStream,
    state: WireState,
    compression: Option<CompressionConfig>,
    protocol_version: i32,
    reason: &str,
) {
    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        send_disconnect_for_state(client, state, compression, protocol_version, reason),
    )
    .await;
}

async fn send_hold_chat(
    client: &mut EncryptedStream,
    compression: Option<CompressionConfig>,
    protocol_version: i32,
    text: &str,
    overlay: bool,
) -> Result<()> {
    let pkt = SystemChatMessage {
        content: NbtTag::String(text.to_owned()),
        overlay,
    };
    let mut body = BytesMut::new();
    pkt.encode_body(&mut body)?;
    let mut out = BytesMut::new();
    encode_frame_with_compression_level(
        super::super::play::PlayClientboundIds::for_protocol(protocol_version).system_chat,
        &body,
        &mut out,
        compression.map(|c| c.threshold),
        None,
    )?;
    super::write_all_deadline(client, &out).await?;
    Ok(())
}

async fn send_freeze_position(
    client: &mut EncryptedStream,
    compression: Option<CompressionConfig>,
    protocol_version: i32,
    pos: PlayerHoldPos,
    teleport_id: i32,
) -> Result<()> {
    if !pos.valid {
        return Ok(());
    }
    let pkt = SynchronizePlayerPosition {
        teleport_id: VarInt(teleport_id),
        x: pos.x,
        y: pos.y,
        z: pos.z,
        vx: 0.0,
        vy: 0.0,
        vz: 0.0,
        yaw: pos.yaw,
        pitch: pos.pitch,
        flags: 0,
    };
    let mut body = BytesMut::new();
    pkt.encode_body(&mut body)?;
    let mut out = BytesMut::new();
    encode_frame_with_compression_level(
        super::super::play::PlayClientboundIds::for_protocol(protocol_version)
            .synchronize_player_position,
        &body,
        &mut out,
        compression.map(|c| c.threshold),
        None,
    )?;
    super::write_all_deadline(client, &out).await?;
    Ok(())
}

/// Minimum spacing between connect attempts in restart-hold after a
/// failed attempt on a ready transition (plan 8.17): the probe said
/// ready but the TCP connect still failed (backend accepting status
/// pings is not quite accepting logins), so retrying on honouring the
/// backoff instead of hammering every poll.
const RESTART_CONNECT_BACKOFF: Duration = Duration::from_millis(500);
/// Minimum spacing between limbo connect attempts during a hold
/// (plans 10.1/10.2): limbo's own connect timeout already paces this,
/// but a fast-refused limbo must not be retried on every poll tick.
const LIMBO_CONNECT_BACKOFF: Duration = Duration::from_secs(2);
/// Join-hold bound while the client is still in Login state and no
/// limbo is configured (plan 10.2): the vanilla login timeout is
/// ~30 s and there is no protocol keepalive in Login state, so the
/// hold is capped well below it and the player gets a clean
/// disconnect reason instead of an ungraceful client timeout.
const JOIN_HOLD_LOGIN_MAX_SECS: u64 = 15;
/// Worst-case Login-state join-hold when limbo escalation IS
/// configured (plan 10.2): `limbo_after_secs + 10`, clamped to
/// `[JOIN_HOLD_LOGIN_MAX_SECS, JOIN_HOLD_LOGIN_LIMBO_MAX_SECS]`, so a
/// configured escalation always gets its chance while the total
/// still stays under the vanilla ~30 s login timeout.
const JOIN_HOLD_LOGIN_LIMBO_MAX_SECS: u64 = 25;
/// Cap on control messages buffered during a hold (plan 10.2):
/// non-Kick messages arriving while held are queued FIFO and
/// re-queued onto the player channel once the hold resolves; beyond
/// the cap they are counted and dropped (with a warn), never allowed
/// to grow memory for the hold's duration.
pub(crate) const HOLD_CONTROL_QUEUE_CAPACITY: usize = 16;

/// Queues one non-Kick control message received during a hold onto
/// `queue`, or counts/drops it when the queue is full (plan 10.2).
/// Returns `true` when the message arrived during the hold (the hold
/// loop must then continue, not exit); `Kick` is handled by callers
/// before this is consulted.
pub(crate) fn queue_hold_control(
    queue: &mut std::collections::VecDeque<PlayerControl>,
    dropped: &mut usize,
    msg: PlayerControl,
) {
    if queue.len() >= HOLD_CONTROL_QUEUE_CAPACITY {
        *dropped += 1;
        if *dropped == 1 {
            warn!("hold control queue full; dropping further control messages until hold resolves");
        }
    } else {
        queue.push_back(msg);
    }
}

/// Logs any hold-time control drops accumulated in `dropped`.
fn warn_hold_control_dropped(dropped: usize) {
    if dropped > 0 {
        warn!(dropped, "control messages dropped while player was held");
    }
}

/// Re-queues messages buffered during a hold onto the player's
/// bounded control channel so `proxy_with_server_switch` handles
/// them through its normal path (plan 10.2 plumbing choice: requeue
/// via the still-live `control_tx` instead of threading a queue
/// parameter through the play loop; ordering vs messages enqueued
/// during the gap is not guaranteed, delivery is). Capacity is
/// bounded-64 and the queue cap is 16, so a full channel here can
/// only mean heavy concurrent alerting; those drops are warned by
/// [`super::super::try_send_control`].
pub(crate) fn requeue_hold_controls(
    tx: &PlayerControlSender,
    queued: std::collections::VecDeque<PlayerControl>,
) {
    for msg in queued {
        let _ = super::try_send_control(tx, msg);
    }
}

pub(crate) enum JoinHoldResult {
    Connected(
        Option<String>,
        SocketAddr,
        TcpStream,
        std::collections::VecDeque<PlayerControl>,
    ),
    ClientClosed,
    Timeout,
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn hold_joining_player_until_backend_ready(
    client: &mut EncryptedStream,
    read_buf: &mut BytesMut,
    client_state: WireState,
    client_compression: Option<CompressionConfig>,
    username: &str,
    current_server: Option<&str>,
    backend_addr: SocketAddr,
    cfg: &ProxyConfig,
    probes: &BackendProbes,
    metrics: &crate::metrics::ProxyMetrics,
    control_rx: &mut PlayerControlReceiver,
    protocol_version: i32,
) -> JoinHoldResult {
    let _held_guard = HeldSessionGuard::new(metrics);
    let hold_timeout_secs = if cfg.hold.enabled && cfg.hold.max_hold_seconds > 0 {
        cfg.hold.max_hold_seconds
    } else {
        cfg.seamless_restart_timeout_secs
    };
    let poll_ms = cfg
        .hold
        .poll_interval_ms
        .max(50)
        .min(cfg.seamless_restart_poll_ms.max(50));
    let now = tokio::time::Instant::now();
    let hold_started = now;
    let mut deadline = now + Duration::from_secs(hold_timeout_secs);
    // Plan 10.2: in Login state there is no protocol keepalive the
    // vanilla client honours (keepalives exist from Configuration
    // onward, handled by the keepalive tick below), and the client
    // login timeout (~30 s) would kill the hold ungracefully. Bound
    // the Login-state hold: 15 s plain, or just past the limbo
    // escalation point (clamped <= 25 s) when limbo is configured so
    // escalation gets its chance before the bound.
    if client_state == WireState::Login {
        let bound_secs = if cfg.limbo_server.is_empty() {
            JOIN_HOLD_LOGIN_MAX_SECS
        } else {
            cfg.limbo_after_secs
                .saturating_add(10)
                .clamp(JOIN_HOLD_LOGIN_MAX_SECS, JOIN_HOLD_LOGIN_LIMBO_MAX_SECS)
        };
        deadline = deadline.min(now + Duration::from_secs(bound_secs));
    }
    let initial_cooldown = if poll_ms >= 200 {
        Duration::from_millis(500)
    } else {
        Duration::from_millis(poll_ms * 2)
    };
    let cooldown_until = now + initial_cooldown;
    let mut consecutive_ready: u8 = 0;
    let mut poll_tick = tokio::time::interval(Duration::from_millis(poll_ms));
    poll_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut keepalive_tick = tokio::time::interval(Duration::from_secs(5));
    keepalive_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut ka_id = 1i64;
    // Plan 10.2: control messages arriving during the hold are
    // buffered (bounded) and handed back with the Connected result;
    // the caller re-queues them for the play loop. Kick stays fatal.
    let mut queued_controls = std::collections::VecDeque::new();
    let mut dropped_controls = 0usize;
    let mut next_limbo_attempt = now;
    let mut limbo_failed = false;

    loop {
        if tokio::time::Instant::now() >= deadline {
            warn_hold_control_dropped(dropped_controls);
            // Final failure: tell the client why instead of dropping
            // the socket silently. Form follows the tracked phase
            // (LoginDisconnect in Login, ConfigurationDisconnect in
            // Configuration) via send_hold_disconnect.
            send_hold_disconnect(
                client,
                client_state,
                client_compression,
                protocol_version,
                if limbo_failed {
                    "Backend unreachable, please rejoin later."
                } else {
                    "Backend restarting, please rejoin."
                },
            )
            .await;
            return JoinHoldResult::Timeout;
        }
        tokio::select! {
            ctrl = control_rx.recv() => {
                match ctrl {
                    Some(PlayerControl::Kick(reason)) => {
                        warn_hold_control_dropped(dropped_controls);
                        send_hold_disconnect(client, client_state, client_compression, protocol_version, &reason)
                            .await;
                        return JoinHoldResult::ClientClosed;
                    }
                    Some(msg) => queue_hold_control(&mut queued_controls, &mut dropped_controls, msg),
                    None => {}
                }
            }
            _ = poll_tick.tick() => {
                if tokio::time::Instant::now() < cooldown_until {
                    continue;
                }
                // Plan 8.17: ALWAYS gate connects on a completed
                // probe — the former `poll_interval_ms < 200 =>
                // ready` shortcut connected blind every poll. Anti-
                // flap hysteresis is kept at slow polls (>= 200 ms
                // requires two consecutive ready probes); the poll
                // interval itself paces retries after a failed
                // connect.
                let ready = if probes.probe_ready(backend_addr).await {
                    consecutive_ready = consecutive_ready.saturating_add(1);
                    consecutive_ready >= if poll_ms >= 200 { 2 } else { 1 }
                } else {
                    consecutive_ready = 0;
                    false
                };
                if ready {
                    if let Some((name, addr, stream)) = connect_with_fallback(
                        username,
                        current_server,
                        backend_addr,
                        cfg,
                    )
                    .await
                    {
                        warn_hold_control_dropped(dropped_controls);
                        return JoinHoldResult::Connected(name, addr, stream, queued_controls);
                    }
                    consecutive_ready = 0;
                    continue;
                }
                // Plan 10.2(b)+10.1: escalate to the limbo backend
                // once the hold has waited long enough. Feasible
                // from here because the Connected return feeds the
                // caller's normal initial-login negotiation against
                // whatever backend it names — no in-Play switch
                // machinery is needed in Login/Configuration state.
                // The caller records the original backend as the
                // auto-return target.
                let elapsed = tokio::time::Instant::now() - hold_started;
                if let Some(limbo_name) = super::should_escalate_to_limbo(elapsed, cfg)
                    && tokio::time::Instant::now() >= next_limbo_attempt
                    && let Some(&limbo_addr) = cfg.servers.get(limbo_name)
                    && can_access_server(username, limbo_name, cfg)
                {
                    next_limbo_attempt = tokio::time::Instant::now() + LIMBO_CONNECT_BACKOFF;
                    info!(%limbo_name, elapsed_secs = elapsed.as_secs(), "join-hold escalating player to limbo server");
                    match connect_with_fallback(username, Some(limbo_name), limbo_addr, cfg).await {
                        Some((name, addr, stream)) => {
                            warn_hold_control_dropped(dropped_controls);
                            return JoinHoldResult::Connected(name, addr, stream, queued_controls);
                        }
                        None => limbo_failed = true,
                    }
                }
            }
            _ = keepalive_tick.tick() => {
                if client_state == WireState::Configuration {
                    let payload = ka_id.to_be_bytes();
                    ka_id = ka_id.wrapping_add(1);
                    let mut out = BytesMut::new();
                    if encode_frame_with_compression(
                        0x04,
                        &payload,
                        &mut out,
                        client_compression.map(|c| c.threshold),
                    )
                    .is_err()
                        || super::write_all_deadline(client, &out).await.is_err()
                    {
                        return JoinHoldResult::ClientClosed;
                    }
                }
            }
            read_res = client.read_buf(read_buf) => {
                match read_res {
                    Ok(0) | Err(_) => return JoinHoldResult::ClientClosed,
                    Ok(_) if read_buf.len() > cfg.max_packet_size.saturating_add(5) => {
                        return JoinHoldResult::ClientClosed;
                    }
                    Ok(_) => {}
                }
            }
        }
    }
}

async fn remove_hold_bossbar(
    client: &mut EncryptedStream,
    client_compression: Option<CompressionConfig>,
    protocol_version: i32,
    bossbar_id: uuid::Uuid,
) {
    let pkt = rad_core::packet::play::BossBar {
        uuid: bossbar_id,
        action: rad_core::packet::play::BossBarAction::Remove,
    };
    let mut body = BytesMut::new();
    if pkt.encode_body(&mut body).is_ok() {
        let mut out = BytesMut::new();
        let _ = encode_frame_with_compression_level(
            super::super::play::PlayClientboundIds::for_protocol(protocol_version).boss_bar,
            &body,
            &mut out,
            client_compression.map(|c| c.threshold),
            None,
        );
        let _ = super::write_all_deadline(client, &out).await;
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn hold_player_during_restart(
    client: &mut EncryptedStream,
    read_buf: &mut BytesMut,
    client_compression: Option<CompressionConfig>,
    backend_addr: SocketAddr,
    last_pos: PlayerHoldPos,
    cfg: &ProxyConfig,
    probes: &BackendProbes,
    metrics: &crate::metrics::ProxyMetrics,
    control_rx: &mut PlayerControlReceiver,
    username: &str,
    protocol_version: i32,
) -> HoldResult {
    let _held_guard = HeldSessionGuard::new(metrics);
    let hold_timeout_secs = if cfg.hold.enabled && cfg.hold.max_hold_seconds > 0 {
        cfg.hold.max_hold_seconds
    } else {
        cfg.seamless_restart_timeout_secs
    };
    let freeze = cfg.seamless_restart_freeze && cfg.hold.freeze_in_place;
    let hold_msg = if !cfg.hold.status_actionbar.is_empty() {
        &cfg.hold.status_actionbar
    } else {
        &cfg.seamless_restart_message
    };
    if send_hold_chat(
        client,
        client_compression,
        protocol_version,
        hold_msg,
        false,
    )
    .await
    .is_err()
    {
        return HoldResult::ClientClosed;
    }
    let mut tp_id = 900_000i32;
    if freeze
        && send_freeze_position(
            client,
            client_compression,
            protocol_version,
            last_pos,
            tp_id,
        )
        .await
        .is_err()
    {
        return HoldResult::ClientClosed;
    }

    let bossbar_id = uuid::Uuid::from_u128(0x5241_4442_5954_455F_5245_5354_4152_5401);
    if cfg.seamless_restart_bossbar {
        let pkt = rad_core::packet::play::BossBar {
            uuid: bossbar_id,
            action: rad_core::packet::play::BossBarAction::Add {
                title: rad_core::nbt::NbtTag::String(cfg.seamless_restart_message.clone()),
                health: 1.0,
                color: rad_core::packet::play::BossBarColor::Yellow,
                division: rad_core::packet::play::BossBarDivision::None,
                flags: 0,
            },
        };
        let mut body = BytesMut::new();
        let mut out = BytesMut::new();
        let encoded = pkt.encode_body(&mut body).and_then(|()| {
            encode_frame_with_compression_level(
                super::super::play::PlayClientboundIds::for_protocol(protocol_version).boss_bar,
                &body,
                &mut out,
                client_compression.map(|c| c.threshold),
                None,
            )
        });
        if encoded.is_err() || super::write_all_deadline(client, &out).await.is_err() {
            return HoldResult::ClientClosed;
        }
    }

    let now = tokio::time::Instant::now();
    let deadline = now + Duration::from_secs(hold_timeout_secs);
    let initial_cooldown = if cfg.seamless_restart_poll_ms >= 200 {
        Duration::from_millis(500)
    } else {
        Duration::from_millis(cfg.seamless_restart_poll_ms * 2)
    };
    let cooldown_until = now + initial_cooldown;
    let hold_started = now;
    // Plan 8.17: connect only on a probe *transition* to ready
    // (`prev_ready` flip), plus a bounded retry after
    // RESTART_CONNECT_BACKOFF when that connect fails while the
    // backend still probes ready.
    let mut prev_ready = false;
    let mut retry_ready = false;
    let mut connect_backoff_until = now;
    // Adaptive hold poll: 150 ms for the first 5 s of the hold, then
    // 250 ms — but never more often than `seamless_restart_poll_ms`
    // (capped at 250 ms), so an operator-raised poll interval still wins.
    let mut next_poll_at = now + Duration::from_millis(cfg.seamless_restart_poll_ms);
    let mut keepalive_tick = tokio::time::interval(Duration::from_secs(2));
    keepalive_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut ka_id = 1i64;
    // Plan 10.2: buffer non-Kick control messages during the hold;
    // the caller re-queues them for the play loop on reconnect.
    let mut queued_controls = std::collections::VecDeque::new();
    let mut dropped_controls = 0usize;
    let mut next_limbo_attempt = now;
    let mut limbo_failed = false;

    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            if cfg.seamless_restart_bossbar {
                remove_hold_bossbar(client, client_compression, protocol_version, bossbar_id).await;
            }
            warn_hold_control_dropped(dropped_controls);
            // Timeout is not necessarily final: the caller may still
            // move the player to a fallback server, so the disconnect
            // packet is sent by the caller only if the session truly
            // ends there (limbo_failed picks the reason wording).
            return HoldResult::Timeout { limbo_failed };
        }
        tokio::select! {
            ctrl = control_rx.recv() => {
                match ctrl {
                    Some(PlayerControl::Kick(reason)) => {
                        warn_hold_control_dropped(dropped_controls);
                        // Final exit (kicked mid-hold): deliver the
                        // kick reason (Play state in this loop).
                        send_hold_disconnect(client, WireState::Play, client_compression, protocol_version, &reason)
                            .await;
                        return HoldResult::ClientClosed;
                    }
                    Some(msg) => queue_hold_control(&mut queued_controls, &mut dropped_controls, msg),
                    None => {}
                }
            }
            _ = tokio::time::sleep_until(next_poll_at) => {
                let poll_elapsed = tokio::time::Instant::now() - hold_started;
                let desired_ms = if poll_elapsed < Duration::from_secs(5) {
                    150
                } else {
                    250
                };
                let period_ms = desired_ms.max(cfg.seamless_restart_poll_ms.min(250));
                next_poll_at = tokio::time::Instant::now() + Duration::from_millis(period_ms);
                if tokio::time::Instant::now() < cooldown_until {
                    continue;
                }
                // Plan 8.17: probe on every poll (the former
                // `poll < 200ms => ready` shortcut connected
                // blind). Connect attempts happen on the
                // transition into ready, or on the post-failure
                // backoff retry while still ready.
                let ready_now = probes.probe_ready(backend_addr).await;
                let transition = ready_now && !prev_ready;
                prev_ready = ready_now;
                if !ready_now {
                    retry_ready = false;
                    // Plan 10.2(b)+10.1: escalate to limbo once the
                    // hold is long. Connect FIRST (a failed limbo
                    // connect leaves the Play session untouched),
                    // then run the normal switch handshake.
                    let elapsed = tokio::time::Instant::now() - hold_started;
                    if let Some(limbo_name) = super::should_escalate_to_limbo(elapsed, cfg)
                        && tokio::time::Instant::now() >= next_limbo_attempt
                        && let Some(&limbo_addr) = cfg.servers.get(limbo_name)
                        && can_access_server(username, limbo_name, cfg)
                    {
                        next_limbo_attempt = tokio::time::Instant::now() + LIMBO_CONNECT_BACKOFF;
                        info!(%limbo_name, elapsed_secs = elapsed.as_secs(), "restart-hold escalating player to limbo server");
                        match tokio::time::timeout(
                            Duration::from_millis(400),
                            TcpStream::connect(limbo_addr),
                        )
                        .await
                        {
                            Ok(Ok(stream)) => {
                                if cfg.seamless_restart_bossbar {
                                    remove_hold_bossbar(client, client_compression, protocol_version, bossbar_id)
                                        .await;
                                }
                                if begin_server_switch(
                                    client,
                                    read_buf,
                                    client_compression,
                                    cfg,
                                    protocol_version,
                                )
                                .await
                                .is_ok()
                                {
                                    warn_hold_control_dropped(dropped_controls);
                                    return HoldResult::Reconnected {
                                        name: Some(limbo_name.to_owned()),
                                        addr: limbo_addr,
                                        stream,
                                        queued: queued_controls,
                                    };
                                }
                                return HoldResult::ClientClosed;
                            }
                            _ => limbo_failed = true,
                        }
                    }
                    continue;
                }
                let due_retry = retry_ready
                    && tokio::time::Instant::now() >= connect_backoff_until;
                if !transition && !due_retry {
                    continue;
                }
                if let Ok(Ok(probe)) = tokio::time::timeout(
                    Duration::from_millis(400),
                    TcpStream::connect(backend_addr),
                ).await {
                    if cfg.seamless_restart_bossbar {
                        remove_hold_bossbar(client, client_compression, protocol_version, bossbar_id).await;
                    }
                    // Same-backend reconnect: the caller runs
                    // `reconnect::execute_reconnect` (silent replay or
                    // accelerated fast-reconfigure) while the client is
                    // still in Play — do NOT send StartConfiguration
                    // here (that would forfeit the seamless path).
                    warn_hold_control_dropped(dropped_controls);
                    return HoldResult::Reconnected {
                        name: None,
                        addr: backend_addr,
                        stream: probe,
                        queued: queued_controls,
                    };
                }
                // Probe said ready but the connect failed: schedule
                // one backoff-paced retry (still gated on ready).
                retry_ready = true;
                connect_backoff_until = tokio::time::Instant::now() + RESTART_CONNECT_BACKOFF;
            }
            _ = keepalive_tick.tick() => {
                ka_id = ka_id.wrapping_add(1);
                let ka = KeepAliveClientbound { id: ka_id };
                let mut ka_body = BytesMut::new();
                let mut out = BytesMut::new();
                let ka_encoded = ka.encode_body(&mut ka_body).and_then(|()| {
                    encode_frame_with_compression_level(
                        super::super::play::PlayClientboundIds::for_protocol(protocol_version)
                            .keep_alive,
                        &ka_body,
                        &mut out,
                        client_compression.map(|c| c.threshold),
                        None,
                    )
                });
                if ka_encoded.is_err() || super::write_all_deadline(client, &out).await.is_err() {
                    return HoldResult::ClientClosed;
                }
                let _ = send_hold_chat(client, client_compression, protocol_version, &cfg.seamless_restart_message, true).await;
                if cfg.seamless_restart_bossbar {
                    let total = cfg.seamless_restart_timeout_secs.max(1) as f32;
                    let rem = deadline.saturating_duration_since(tokio::time::Instant::now()).as_secs_f32();
                    let health = (rem / total).clamp(0.0, 1.0);
                    let bar = rad_core::packet::play::BossBar {
                        uuid: bossbar_id,
                        action: rad_core::packet::play::BossBarAction::UpdateHealth { health },
                    };
                    let mut bar_body = BytesMut::new();
                    let mut bar_out = BytesMut::new();
                    let bar_encoded = bar.encode_body(&mut bar_body).and_then(|()| {
                        encode_frame_with_compression_level(
                            super::super::play::PlayClientboundIds::for_protocol(protocol_version)
                                .boss_bar,
                            &bar_body,
                            &mut bar_out,
                            client_compression.map(|c| c.threshold),
                            None,
                        )
                    });
                    if bar_encoded.is_ok() {
                        let _ = super::write_all_deadline(client, &bar_out).await;
                    }
                }
            }
            res = client.read_buf(read_buf) => {
                match res {
                    Ok(0) | Err(_) => return HoldResult::ClientClosed,
                    Ok(_) => {
                        let mut consumed = 0usize;
                        while let FramePeek::Ready(rel_end) = peek_frame_status(&read_buf[consumed..], cfg.max_packet_size) {
                            let frame_end = consumed + rel_end;
                            if let Ok(pkt) = decode_raw_frame_slice(
                                &read_buf[consumed..frame_end],
                                cfg.max_packet_size,
                                client_compression,
                            ) && cfg.seamless_restart_freeze
                                && last_pos.valid
                                && (pkt.id == MovePlayerPos::ID || pkt.id == MovePlayerPosRot::ID)
                            {
                                tp_id = tp_id.wrapping_add(1);
                                if send_freeze_position(client, client_compression, protocol_version, last_pos, tp_id).await.is_err() {
                                    return HoldResult::ClientClosed;
                                }
                            }
                            consumed = frame_end;
                        }
                        read_buf.advance(consumed);
                        super::play::compact_buffer(read_buf);
                        // Bound the residue: an endless partial frame
                        // must not grow the buffer for the whole hold.
                        if matches!(
                            peek_frame_status(read_buf, cfg.max_packet_size),
                            FramePeek::Invalid
                        ) || read_buf.len() > cfg.max_packet_size.saturating_add(3)
                        {
                            return HoldResult::ClientClosed;
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod disconnect_component_tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn only_holds_when_backend_stops_accepting() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let mut buf = BytesMut::with_capacity(512);
                let _ = s.read_buf(&mut buf).await;
                let mut out = BytesMut::new();
                let resp = StatusResponse {
                    json: r#"{"version":{"name":"26.3","protocol":777},"players":{"max":100,"online":0},"description":{"text":"ok"}}"#.to_owned(),
                };
                let _ = encode_packet_with_compression(&resp, &mut out, None);
                let _ = s.write_all(&out).await;
            }
        });
        let probes = BackendProbes::default();
        assert!(!probes.stopped_accepting(addr).await);
        server_task.abort();
        let _ = server_task.await;
        assert!(probes.stopped_accepting(addr).await);
    }

    #[tokio::test]
    async fn mark_restarting_returns_true_immediately() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let probes = BackendProbes::default();
        probes.mark_restarting(addr);
        let start = std::time::Instant::now();
        assert!(probes.stopped_accepting(addr).await);
        assert!(start.elapsed() < Duration::from_millis(50));
        drop(listener);
    }

    #[tokio::test]
    async fn simultaneous_checks_share_a_probe_and_do_not_cache_results() {
        let probes = std::sync::Arc::new(BackendProbes::default());
        let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let release = std::sync::Arc::new(tokio::sync::Notify::new());
        let addr: SocketAddr = "127.0.0.1:12345".parse().unwrap();
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..16 {
            let probes = probes.clone();
            let count = count.clone();
            let release = release.clone();
            tasks.spawn(async move {
                probes
                    .check_with(addr, ProbeKind::Ready, async move {
                        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        release.notified().await;
                        true
                    })
                    .await
            });
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
        release.notify_one();
        while let Some(result) = tasks.join_next().await {
            assert_eq!(result.unwrap(), ProbeOutcome::Ready);
        }
        assert_eq!(
            probes
                .check_with(addr, ProbeKind::Ready, async { false })
                .await,
            ProbeOutcome::NotReady
        );
    }

    #[tokio::test]
    async fn different_probe_kinds_for_same_addr_run_independently() {
        // `Ready` and `StoppedAccepting` ask opposite questions, so
        // concurrent checks for the same address must NOT coalesce
        // onto each other: both probe futures run (one execution
        // each) and each caller gets its own probe's answer.
        let probes = std::sync::Arc::new(BackendProbes::default());
        let ready_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stopped_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        // Watch (value retained) rather than Notify: no lost wakeup
        // if a probe has not started waiting when we release it.
        let (release_tx, release_rx) = tokio::sync::watch::channel(false);
        let addr: SocketAddr = "127.0.0.1:12347".parse().unwrap();

        let ready_task = {
            let probes = probes.clone();
            let ready_count = ready_count.clone();
            let mut release_rx = release_rx.clone();
            tokio::spawn(async move {
                probes
                    .check_with(addr, ProbeKind::Ready, async move {
                        ready_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let _ = release_rx.wait_for(|released| *released).await;
                        true
                    })
                    .await
            })
        };
        let stopped_task = {
            let probes = probes.clone();
            let stopped_count = stopped_count.clone();
            tokio::spawn(async move {
                probes
                    .check_with(addr, ProbeKind::StoppedAccepting, async move {
                        stopped_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let mut release_rx = release_rx.clone();
                        let _ = release_rx.wait_for(|released| *released).await;
                        false
                    })
                    .await
            })
        };

        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(
            ready_count.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "Ready probe future must run"
        );
        assert_eq!(
            stopped_count.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "StoppedAccepting probe future must run independently"
        );
        let _ = release_tx.send(true);
        assert_eq!(ready_task.await.unwrap(), ProbeOutcome::Ready);
        assert_eq!(stopped_task.await.unwrap(), ProbeOutcome::NotReady);
    }

    #[tokio::test]
    async fn dead_probe_task_is_unknown_and_probe_ready_fails_closed() {
        // Plan 10.3: a pending entry whose sender died without
        // delivering (probe task panicked/aborted) must surface as
        // Unknown, probe_ready must fail closed, and
        // stopped_accepting must not claim the backend stopped.
        let probes = BackendProbes::default();
        let addr: SocketAddr = "127.0.0.1:12346".parse().unwrap();
        // Seed a dead pending entry (sender dropped, nothing ever
        // sent). check_with evicts it on Unknown (self-heal), so
        // re-seed before each assertion.
        let seed_dead = |probes: &BackendProbes, kind: ProbeKind| {
            let (tx, rx) = tokio::sync::watch::channel(None);
            super::super::super::lock_recover(&probes.pending, "backend probes")
                .insert((addr, kind), rx);
            drop(tx);
        };
        seed_dead(&probes, ProbeKind::Ready);
        assert_eq!(
            probes
                .check_with(addr, ProbeKind::Ready, async { true })
                .await,
            ProbeOutcome::Unknown
        );
        seed_dead(&probes, ProbeKind::Ready);
        assert!(!probes.probe_ready(addr).await, "Unknown must fail closed");
        seed_dead(&probes, ProbeKind::StoppedAccepting);
        assert!(
            !probes.stopped_accepting(addr).await,
            "Unknown must not claim stopped"
        );
    }

    #[test]
    fn strip_formatting_and_tags_matches_localized_restart_reason() {
        let stripped = strip_formatting_and_tags(
            "§cТехнічний рестарт сервера!\n<gray>Повертайтесь за мить.</gray>",
        )
        .to_lowercase();
        assert_eq!(
            stripped,
            "технічний рестарт сервера!\nповертайтесь за мить."
        );
        assert!(stripped.contains("технічний рестарт"));
    }
}
