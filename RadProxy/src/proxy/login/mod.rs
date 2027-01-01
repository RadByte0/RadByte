//! Login, Mojang authentication, and Velocity forwarding for `RadProxy`.

mod adopted;
mod handshake;
mod hold;

pub(super) use super::reconnect::fast_reconfig::{
    begin_server_switch, complete_backend_login_for_switch,
};
use super::*;
pub(super) use adopted::WireState;
pub use adopted::resume_adopted_session;
pub(super) use adopted::wire_state_code;
#[allow(unused_imports)]
pub(crate) use handshake::{LOGIN_VERIFY_FAILED_MESSAGE, validate_login_pre_auth};
pub(super) use handshake::{
    authenticate_online_client, negotiate_initial_backend_login,
    send_component_disconnect_for_state, send_disconnect_for_state, send_login_disconnect,
};
pub(super) use hold::{
    BackendProbes, HoldResult, JoinHoldResult, PlayerHoldPos,
    hold_joining_player_until_backend_ready, hold_player_during_restart, requeue_hold_controls,
    send_hold_disconnect, strip_formatting_and_tags,
};
#[allow(unused_imports)]
pub(crate) use hold::{HOLD_CONTROL_QUEUE_CAPACITY, ProbeKind, ProbeOutcome, queue_hold_control};

/// Builds a session compression config whose uncompressed-size cap is
/// the proxy's configured `max_packet_size` (not RadCore's 8 MiB default),
/// keeping inner/outer frame limits coherent across negotiate/restore.
pub(super) fn compression_config(threshold: usize, max_packet_size: usize) -> CompressionConfig {
    CompressionConfig {
        threshold,
        max_uncompressed_size: max_packet_size,
    }
}

/// After a `kick_existing` forced disconnect for a username, further
/// login attempts for that username are rejected for this long instead
/// of kicking the (possibly legitimate) live session again. Bounds
/// duplicate-login kick-DoS, especially in offline mode where the
/// username needs no proof of ownership.
pub(super) const DUPLICATE_LOGIN_COOLDOWN: Duration = Duration::from_secs(5);

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_login(
    mut client: EncryptedStream,
    mut read_buf: BytesMut,
    peer_addr: SocketAddr,
    handshake: &Handshake,
    intent: HandshakeIntent,
    mut target_backend: Option<SocketAddr>,
    state: &Arc<ProxyState>,
    cfg: &ProxyConfig,
    radons: &RadonManager,
) {
    read_buf.reserve(4096);
    let login_frame = match timeout(
        cfg.handshake_timeout,
        read_next_frame(&mut client, &mut read_buf, FrameLimits::login()),
    )
    .await
    {
        Ok(Ok(Some(frame))) if frame.id == LoginStart::ID => frame,
        _ => return,
    };

    let legacy_protocol = handshake.protocol_version.0 < 764;
    let login = if legacy_protocol {
        let mut p = &login_frame.payload[..];
        let Ok(username) = rad_core::types::read_string(&mut p, LoginStart::MAX_USERNAME_LEN)
        else {
            return;
        };
        let player_uuid = rad_core::crypto::offline_player_uuid(&username);
        LoginStart {
            username,
            player_uuid,
        }
    } else {
        let Ok(login) = login_frame.decode_as::<LoginStart>() else {
            return;
        };
        login
    };

    let ctx = RadonContext {
        peer_addr,
        online_players: state.online_players.load(Ordering::Relaxed),
    };

    if let Err(msg) = validate_login_pre_auth(
        handshake,
        &login,
        handshake_host_limit(cfg, radons.has_handshake_hook()),
        matches!(
            cfg.forwarding_mode,
            ForwardingMode::Legacy | ForwardingMode::BungeeGuard
        ) || radons.has_handshake_hook(),
    ) {
        let reason = TextComponent::text(msg).color("red");
        send_login_disconnect(&mut client, &reason, None).await;
        return;
    }

    // 26.4 (778) / 26.4.1 (779): login packet IDs/structures match 26.3 (777).
    // Accept on the 26.3-compatible path (reconnect IDs also share the 777 map).
    if matches!(handshake.protocol_version.0, 778 | 779) {
        tracing::info!(
            peer_addr = %peer_addr,
            protocol = handshake.protocol_version.0,
            "accepting 26.4/26.4.1 client on 26.3-compatible login path"
        );
    }

    if cfg
        .banned_ips
        .contains(&crate::config::canonical_ip(peer_addr.ip()))
    {
        let reason = TextComponent::text("Your IP address is banned from this proxy.").color("red");
        send_login_disconnect(&mut client, &reason, None).await;
        return;
    }

    match radons.dispatch_login(ctx, handshake, &login) {
        RadonAction::Continue => {}
        RadonAction::RouteTo(addr) => target_backend = Some(addr),
        RadonAction::Deny(reason) => {
            state
                .metrics
                .blocked_by_radon
                .fetch_add(1, Ordering::Relaxed);
            send_login_disconnect(&mut client, &reason, None).await;
            return;
        }
    }

    // Perform online-mode authentication if enabled: RSA + AES-128-CFB8
    // for `766..=777`, X25519 + directional stream keys for `778`/`779`.
    let identity = if cfg.online_mode {
        if !(766..=779).contains(&handshake.protocol_version.0) {
            let reason = TextComponent::text(format!(
                "Incompatible Minecraft version! Please change your game version to {}.",
                rad_core::MINECRAFT_VERSION
            ))
            .color("red");
            send_login_disconnect(&mut client, &reason, None).await;
            return;
        }
        match authenticate_online_client(
            &mut client,
            &mut read_buf,
            &login,
            peer_addr,
            state,
            cfg,
            handshake.protocol_version.0,
        )
        .await
        {
            Ok(id) => id,
            Err(reason) => {
                send_login_disconnect(&mut client, &reason, None).await;
                return;
            }
        }
    } else {
        // Offline mode: never trust the client-supplied UUID — derive it
        // from the username exactly like the server does, so a custom
        // client cannot claim another player's identity.
        PlayerIdentity {
            uuid: rad_core::crypto::offline_player_uuid(&login.username),
            username: login.username.clone(),
            properties: Vec::new(),
        }
    };

    let lower_name = identity.username.to_ascii_lowercase();
    let is_admin = cfg.admins.contains(&lower_name);

    if cfg.banned_players.contains(&lower_name) {
        let reason = TextComponent::text("You are banned from this proxy.").color("red");
        send_login_disconnect(&mut client, &reason, None).await;
        return;
    }

    if cfg.maintenance_mode && !is_admin {
        let reason = TextComponent::text(&cfg.maintenance_kick_message).color("red");
        send_login_disconnect(&mut client, &reason, None).await;
        return;
    }

    if cfg.whitelist_enabled && !is_admin && !cfg.whitelist.contains(&lower_name) {
        let reason = TextComponent::text("You are not whitelisted on this server.").color("red");
        send_login_disconnect(&mut client, &reason, None).await;
        return;
    }

    if cfg.enforce_max_players
        && !is_admin
        && state.online_players.load(Ordering::Relaxed) >= cfg.max_players
    {
        let reason = TextComponent::text("The server is currently full.").color("red");
        send_login_disconnect(&mut client, &reason, None).await;
        return;
    }

    // Duplicate-login cooldown: a forced `kick_existing` disconnect
    // rate-limits further logins for this username (see
    // `DUPLICATE_LOGIN_COOLDOWN`), so repeated logins under a victim's
    // name cannot keep kicking their session.
    if state.duplicate_login_cooling_down(&lower_name) {
        let reason = TextComponent::text("You are already connected to this proxy.").color("red");
        send_login_disconnect(&mut client, &reason, None).await;
        return;
    }

    if state.find_player(&identity.username).is_some() {
        if cfg.kick_existing_players {
            // Force path: a full control channel must not silently
            // lose the duplicate-login kick (bounded async retry).
            state
                .kick_player_force_async(&identity.username, "You logged in from another location.")
                .await;
            state.record_duplicate_login_kick(&lower_name);
        } else {
            let reason =
                TextComponent::text("You are already connected to this proxy.").color("red");
            send_login_disconnect(&mut client, &reason, None).await;
            return;
        }
    }

    let forced_host_match = resolve_forced_host(&handshake.server_address, cfg);
    if let Some((ref fh_name, _)) = forced_host_match
        && !can_access_server(&identity.username, fh_name, cfg)
    {
        let reason =
            TextComponent::text(format!("You do not have permission to join '{fh_name}'."))
                .color("red");
        send_login_disconnect(&mut client, &reason, None).await;
        return;
    }
    let Some((mut current_server, mut backend_addr)) = forced_host_match
        .map(|(name, addr)| (Some(name), addr))
        .or_else(|| resolve_initial_server(&identity.username, target_backend, cfg))
    else {
        info!(%peer_addr, username = %identity.username, uuid = %identity.uuid, "login attempt (no backend configured)");
        let reason = TextComponent::text("RadProxy is online! ")
            .color("aqua")
            .extra(TextComponent::text("No backend server configured yet.").color("gray"));
        send_login_disconnect(&mut client, &reason, None).await;
        return;
    };

    // Re-check access gates against the LIVE config right before
    // registration: this login may have spent seconds in Mojang auth
    // while an operator enabled maintenance/bans/whitelist changes.
    let live_cfg = state.current_config();
    let cfg = &*live_cfg;
    let is_admin = cfg.admins.contains(&lower_name);
    if cfg
        .banned_ips
        .contains(&crate::config::canonical_ip(peer_addr.ip()))
    {
        let reason = TextComponent::text("Your IP address is banned from this proxy.").color("red");
        send_login_disconnect(&mut client, &reason, None).await;
        return;
    }
    if cfg.banned_players.contains(&lower_name) {
        let reason = TextComponent::text("You are banned from this proxy.").color("red");
        send_login_disconnect(&mut client, &reason, None).await;
        return;
    }
    if cfg.maintenance_mode && !is_admin {
        let reason = TextComponent::text(&cfg.maintenance_kick_message).color("red");
        send_login_disconnect(&mut client, &reason, None).await;
        return;
    }
    if cfg.whitelist_enabled && !is_admin && !cfg.whitelist.contains(&lower_name) {
        let reason = TextComponent::text("You are not whitelisted on this server.").color("red");
        send_login_disconnect(&mut client, &reason, None).await;
        return;
    }

    // Atomic claim (the advisory checks above race parallel logins):
    // on duplicate, kick the previous session and briefly retry while
    // its teardown frees the username slot.
    let max_claim = if cfg.enforce_max_players && !is_admin {
        Some(cfg.max_players)
    } else {
        None
    };
    let mut claimed: Option<(PlayerControlReceiver, PlayerControlSender)> = None;
    let mut full_reject = false;
    // Retry budget must exceed the kicked session's disconnect-flush
    // deadline (10 s write timeout) or replacement logins at a full
    // server would always lose the race.
    let claim_deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    // Poll with a short initial backoff (5 ms, doubling to a 50 ms cap)
    // instead of a fixed 25 ms: the common case (kicked session frees
    // the slot almost immediately) claims fast, while a stuck duplicate
    // does not spin the loop at full rate for the whole 12 s.
    let mut claim_poll = Duration::from_millis(5);
    let mut attempt = 0u32;
    loop {
        attempt += 1;
        let (control_tx, control_rx) = mpsc::channel(super::PLAYER_CONTROL_CHANNEL_CAPACITY);
        match state.try_register_player(
            identity.username.clone(),
            identity.uuid,
            current_server.clone(),
            handshake.protocol_version.0,
            handshake.server_address.clone(),
            handshake.server_port,
            peer_addr,
            control_tx.clone(),
            max_claim,
        ) {
            super::RegisterClaim::Ok => {
                claimed = Some((control_rx, control_tx));
                break;
            }
            super::RegisterClaim::Full => {
                full_reject = true;
                break;
            }
            super::RegisterClaim::Duplicate => {
                if attempt == 1 && cfg.kick_existing_players {
                    state
                        .kick_player_force_async(
                            &identity.username,
                            "You logged in from another location.",
                        )
                        .await;
                    state.record_duplicate_login_kick(&lower_name);
                }
                if tokio::time::Instant::now() >= claim_deadline {
                    break;
                }
                tokio::time::sleep(claim_poll).await;
                claim_poll = (claim_poll * 2).min(Duration::from_millis(50));
            }
        }
    }
    let Some((mut control_rx, control_tx)) = claimed else {
        let msg = if full_reject {
            "The server is currently full."
        } else {
            "You are already connected to this proxy."
        };
        let reason = TextComponent::text(msg).color("red");
        send_login_disconnect(&mut client, &reason, None).await;
        return;
    };
    state.online_players.fetch_add(1, Ordering::Relaxed);
    if cfg
        .admins
        .iter()
        .any(|a| a.eq_ignore_ascii_case(&identity.username))
        && let Some(notice) = state.available_update_notice()
    {
        let _ = super::try_send_control(
            &control_tx,
            PlayerControl::SystemChat(std::sync::Arc::from(notice.as_str())),
        );
    }
    if cfg.log_player_connections {
        info!(%peer_addr, username = %identity.username, uuid = %identity.uuid, "player connected");
    }

    let mut pending_chat: Option<String> = None;
    let mut client_state = WireState::Login;
    let mut client_compression: Option<CompressionConfig> = None;
    let mut last_pos = PlayerHoldPos::default();
    let mut player_lang = PlayerLocaleState::default();
    let mut preconnected_backend: Option<TcpStream> = None;
    let mut preconnected_ready: Option<(
        TcpStream,
        Option<CompressionConfig>,
        BytesMut,
        WireState,
    )> = None;
    let mut reconnect_transcript: Option<super::reconnect::transcript::ConfigTranscript> = None;
    let mut ui_tracker = super::reconnect::ui_tracker::PlayUiTracker::new(
        cfg.reconnect_mode == crate::config::ReconnectMode::Seamless,
        super::reconnect::protocol_ids::ProtocolReconnectIds::for_version(
            handshake.protocol_version.0,
        ),
    );
    let mut return_target: Option<(String, SocketAddr)> = None;

    loop {
        // Pick up hot-reloaded routing/permission settings between backend switches.
        let live_cfg = state.current_config();
        let cfg = &*live_cfg;
        let Some((connected_name, connected_addr, mut backend)) =
            (if let Some(stream) = preconnected_backend.take() {
                Some((current_server.clone(), backend_addr, stream))
            } else {
                connect_with_fallback(
                    &identity.username,
                    current_server.as_deref(),
                    backend_addr,
                    cfg,
                )
                .await
            })
        else {
            if cfg.seamless_restart && cfg.hold.enabled && cfg.hold.hold_on_join {
                info!(
                    %peer_addr,
                    username = %identity.username,
                    %backend_addr,
                    "backend offline on join; holding player until backend is ready"
                );
                match hold_joining_player_until_backend_ready(
                    &mut client,
                    &mut read_buf,
                    client_state,
                    client_compression,
                    &identity.username,
                    current_server.as_deref(),
                    backend_addr,
                    cfg,
                    &state.backend_probes,
                    &state.metrics,
                    &mut control_rx,
                    handshake.protocol_version.0,
                )
                .await
                {
                    JoinHoldResult::Connected(name, addr, stream, queued_controls) => {
                        // Limbo escalation (plans 10.1/10.2): if the
                        // hold connected us to a *different* server
                        // (the limbo), remember the intended backend
                        // as the auto-return target so play.rs
                        // returns the player once it recovers.
                        if cfg.auto_return_from_fallback
                            && name != current_server
                            && let Some(prev_name) = current_server.clone()
                        {
                            return_target = Some((prev_name, backend_addr));
                        }
                        // Only the backend that actually answered
                        // clears its restarting mark (10.1): a limbo
                        // connect must leave the original backend's
                        // mark (and restart MOTD) in place.
                        state.clear_backend_restarting(addr);
                        requeue_hold_controls(&control_tx, queued_controls);
                        current_server = name;
                        backend_addr = addr;
                        preconnected_backend = Some(stream);
                        continue;
                    }
                    JoinHoldResult::ClientClosed => break,
                    // The hold loop already sent the final disconnect
                    // packet with its reason before returning Timeout.
                    JoinHoldResult::Timeout => {
                        warn!(%peer_addr, %backend_addr, "join hold timed out; player disconnected with reason");
                        break;
                    }
                }
            }
            warn!(%peer_addr, %backend_addr, "failed to connect to backend and all fallback servers");
            send_disconnect_for_state(
                &mut client,
                client_state,
                client_compression,
                handshake.protocol_version.0,
                "Backend server is currently unavailable.",
            )
            .await;
            break;
        };
        current_server = connected_name;
        backend_addr = connected_addr;
        state.update_player_server(&identity.username, current_server.clone());
        let _ = backend.set_nodelay(true);

        let (backend_compression, initial_backend_buf, mut backend_state) =
            if let Some((ready_backend, ready_comp, ready_buf, ready_state)) =
                preconnected_ready.take()
            {
                // Reconnect engine already completed the backend login
                // (silent replay lands in Play, parallel fast-reconfigure
                // in Configuration); skip the handshake/login replay.
                backend = ready_backend;
                (ready_comp, ready_buf, ready_state)
            } else {
                // Replay Handshake + LoginStart to the backend (with optional Legacy/BungeeGuard forwarding).
                let forwarded_handshake =
                    format_forwarded_handshake(handshake, peer_addr, &identity, cfg);
                let mut initial_out = BytesMut::with_capacity(256);
                // Preserve the client's intent (transfer stays 3) instead of
                // collapsing it to a plain login on the backend leg.
                let forwarded_host_limit = if matches!(
                    cfg.forwarding_mode,
                    ForwardingMode::Legacy | ForwardingMode::BungeeGuard
                ) {
                    Handshake::MAX_FORWARDED_ADDRESS_LEN
                } else {
                    Handshake::MAX_ADDRESS_LEN
                };
                if forwarded_handshake
                    .encode_with_intent(intent, forwarded_host_limit, &mut initial_out)
                    .is_err()
                {
                    break;
                }
                // Replay the verified identity, never the client-supplied
                // LoginStart fields: a modded client can claim any UUID in its
                // packet, and backends trusting `LoginStart.player_uuid` must see
                // the UUID the proxy authenticated/derived. Mirrors the
                // server-switch path. Legacy (<1.20.2) LoginStart carries no UUID
                // field on the wire, so replay only the verified username there.
                let verified_login = LoginStart {
                    username: identity.username.clone(),
                    player_uuid: identity.uuid,
                };
                let login_encoded = if legacy_protocol {
                    let mut payload = BytesMut::new();
                    match rad_core::types::write_string(
                        &mut payload,
                        &verified_login.username,
                        LoginStart::MAX_USERNAME_LEN,
                    ) {
                        Ok(()) => encode_frame_with_compression(
                            LoginStart::ID,
                            &payload,
                            &mut initial_out,
                            None,
                        ),
                        Err(e) => Err(e),
                    }
                } else {
                    encode_packet(&verified_login, &mut initial_out)
                };
                if login_encoded.is_err()
                    || super::write_all_deadline(&mut backend, &initial_out)
                        .await
                        .is_err()
                {
                    break;
                }

                if client_state == WireState::Configuration {
                    let Some((backend_comp, buf)) = complete_backend_login_for_switch(
                        &mut backend,
                        peer_addr,
                        &identity,
                        cfg,
                        handshake.protocol_version.0,
                    )
                    .await
                    else {
                        break;
                    };
                    (backend_comp, buf, WireState::Configuration)
                } else {
                    let Some((client_comp, backend_comp, buf, ack_consumed)) =
                        negotiate_initial_backend_login(
                            &mut client,
                            &mut read_buf,
                            &mut backend,
                            peer_addr,
                            &identity,
                            cfg,
                            handshake.protocol_version.0,
                        )
                        .await
                    else {
                        break;
                    };
                    client_compression = client_comp;
                    if ack_consumed {
                        // 26.4+ flow already consumed the client's
                        // LoginAcknowledged inside negotiate.
                        client_state = WireState::Configuration;
                        (backend_comp, buf, WireState::Configuration)
                    } else if legacy_protocol {
                        client_state = WireState::Play;
                        (backend_comp, buf, WireState::Play)
                    } else {
                        (backend_comp, buf, WireState::Login)
                    }
                }
            };

        if let Some(ref server_name) = current_server {
            state.increment_server_player(server_name);
        }

        info!(%peer_addr, username = %identity.username, %backend_addr, server = ?current_server, "proxying connection");

        ui_tracker.set_enabled(cfg.reconnect_mode == crate::config::ReconnectMode::Seamless);
        let exit = proxy_with_server_switch(
            &mut client,
            &mut backend,
            &mut read_buf,
            initial_backend_buf,
            &mut client_state,
            &mut backend_state,
            client_compression,
            backend_compression,
            &mut pending_chat,
            state,
            peer_addr,
            &identity.username,
            current_server.as_deref(),
            &mut control_rx,
            &mut last_pos,
            &mut player_lang,
            legacy_protocol,
            handshake.protocol_version.0,
            return_target.as_ref(),
            cfg,
            &mut reconnect_transcript,
            &mut ui_tracker,
        )
        .await;

        if let Some(ref server_name) = current_server {
            state.decrement_server_player(server_name);
        }

        match exit {
            ProxyExit::Switch { name, addr } => {
                return_target = None;
                state
                    .metrics
                    .server_switches
                    .fetch_add(1, Ordering::Relaxed);
                info!(%peer_addr, username = %identity.username, %addr, server = %name, "switching backend server");
                current_server = Some(name);
                backend_addr = addr;
                client_state = WireState::Configuration;
            }
            ProxyExit::BackendClosed { kick_reason } => {
                let should_check_backend = client_state == WireState::Play
                    && matches!(handshake.protocol_version.0, 777..=779)
                    && cfg.seamless_restart;
                let reason_matches_restart = kick_reason.as_ref().is_some_and(|r| {
                    let plain = super::play::format_nbt_reason(r);
                    let s = strip_formatting_and_tags(&plain).to_lowercase();
                    cfg.restart_disconnect_reasons
                        .iter()
                        .any(|pat| !pat.is_empty() && s.contains(&pat.to_lowercase()))
                });
                let unexpected_eof = kick_reason.is_none() && cfg.hold_on_unexpected_eof;
                let backend_down = if should_check_backend
                    && (reason_matches_restart || unexpected_eof)
                {
                    Some(true)
                } else if should_check_backend {
                    let check = state.backend_probes.stopped_accepting(backend_addr);
                    tokio::pin!(check);
                    loop {
                        tokio::select! {
                            result = client.read_buf(&mut read_buf) => match result {
                                Ok(0) | Err(_) => break None,
                                Ok(_) if read_buf.len() > cfg.max_packet_size.saturating_add(5) => break None,
                                Ok(_) => {}
                            },
                            unavailable = &mut check => break Some(unavailable),
                        }
                    }
                } else {
                    Some(false)
                };
                let Some(backend_down) = backend_down else {
                    break;
                };
                // Set when the restart hold times out: used for the
                // final disconnect packet if no fallback switch and
                // no backend kick reason follow (see below).
                let mut hold_timeout_reason: Option<&'static str> = None;
                if backend_down {
                    info!(
                        %peer_addr,
                        username = %identity.username,
                        %backend_addr,
                        timeout_secs = cfg.seamless_restart_timeout_secs,
                        "backend closed during play; holding player for seamless restart"
                    );
                    match hold_player_during_restart(
                        &mut client,
                        &mut read_buf,
                        client_compression,
                        backend_addr,
                        last_pos,
                        cfg,
                        &state.backend_probes,
                        &state.metrics,
                        &mut control_rx,
                        &identity.username,
                        handshake.protocol_version.0,
                    )
                    .await
                    {
                        HoldResult::Reconnected {
                            name,
                            addr,
                            stream,
                            queued,
                        } => {
                            if name.is_none() {
                                // Same-backend restart: the client is
                                // still in Play and was NOT sent
                                // StartConfiguration by the hold. The
                                // reconnect engine either replays the
                                // Configuration silently (client stays
                                // in Play) or fast-reconfigures it in
                                // parallel; limbo escalation below keeps
                                // the legacy path.
                                match super::reconnect::execute_reconnect(
                                    &mut client,
                                    &mut read_buf,
                                    client_compression,
                                    Some(stream),
                                    addr,
                                    handshake,
                                    peer_addr,
                                    &identity,
                                    cfg,
                                    legacy_protocol,
                                    handshake.protocol_version.0,
                                    reconnect_transcript.as_ref(),
                                    &mut ui_tracker,
                                    &state.metrics,
                                )
                                .await
                                {
                                    super::reconnect::ReconnectOutcome::Play {
                                        backend,
                                        backend_compression: bcomp,
                                        backend_buf: bbuf,
                                    } => {
                                        state.clear_backend_restarting(addr);
                                        requeue_hold_controls(&control_tx, queued);
                                        backend_addr = addr;
                                        preconnected_ready =
                                            Some((backend, bcomp, bbuf, WireState::Play));
                                    }
                                    super::reconnect::ReconnectOutcome::Configuration {
                                        backend,
                                        backend_compression: bcomp,
                                        backend_buf: bbuf,
                                    } => {
                                        state.clear_backend_restarting(addr);
                                        requeue_hold_controls(&control_tx, queued);
                                        backend_addr = addr;
                                        client_state = WireState::Configuration;
                                        preconnected_ready =
                                            Some((backend, bcomp, bbuf, WireState::Configuration));
                                        pending_chat = Some(rad_core::i18n::translate(
                                            player_lang.effective(),
                                            rad_core::i18n::ClientMsg::Reconnected,
                                        ));
                                    }
                                    super::reconnect::ReconnectOutcome::ClientClosed => break,
                                }
                                continue;
                            }
                            // Limbo escalation (10.1/10.2): the hold
                            // reconnected to a different server; keep
                            // the original as the auto-return target.
                            if cfg.auto_return_from_fallback
                                && name != current_server
                                && let Some(prev_name) = current_server.clone()
                            {
                                return_target = Some((prev_name, backend_addr));
                            }
                            current_server = name;
                            // Only the connected addr clears its
                            // restarting mark (10.1): limbo leaves the
                            // original backend's mark in place.
                            state.clear_backend_restarting(addr);
                            backend_addr = addr;
                            requeue_hold_controls(&control_tx, queued);
                            preconnected_backend = Some(stream);
                            client_state = WireState::Configuration;
                            pending_chat = Some(rad_core::i18n::translate(
                                player_lang.effective(),
                                rad_core::i18n::ClientMsg::Reconnected,
                            ));
                            continue;
                        }
                        HoldResult::ClientClosed => break,
                        HoldResult::Timeout { limbo_failed } => {
                            warn!(%peer_addr, username = %identity.username, %backend_addr, "seamless restart timed out");
                            // Not final yet: a fallback switch below
                            // may still save the session. The reason
                            // is only sent if the session actually
                            // ends here (final disconnect below).
                            hold_timeout_reason = Some(if limbo_failed {
                                "Backend unreachable, please rejoin later."
                            } else {
                                "Backend restarting, please rejoin."
                            });
                        }
                    }
                }
                if let Some((fb_name, fb_addr)) = find_fallback_server(
                    &identity.username,
                    current_server.as_deref(),
                    backend_addr,
                    cfg,
                ) {
                    let can_switch = match client_state {
                        WireState::Play => {
                            if begin_server_switch(
                                &mut client,
                                &mut read_buf,
                                client_compression,
                                cfg,
                                handshake.protocol_version.0,
                            )
                            .await
                            .is_ok()
                            {
                                client_state = WireState::Configuration;
                                true
                            } else {
                                false
                            }
                        }
                        WireState::Configuration | WireState::Login => true,
                    };
                    if can_switch {
                        state
                            .metrics
                            .server_switches
                            .fetch_add(1, Ordering::Relaxed);
                        warn!(%peer_addr, username = %identity.username, fallback = %fb_name, %fb_addr, ?kick_reason, "backend disconnected, moving player to fallback server");
                        if let Some(reason) = kick_reason {
                            let reason_text = super::play::format_nbt_reason(&reason);
                            pending_chat = Some(format!(
                                "Disconnected from previous server ({reason_text}); moved to {fb_name}."
                            ));
                        }
                        if cfg.auto_return_from_fallback
                            && let Some(prev_name) = current_server.clone()
                            && prev_name != fb_name
                        {
                            return_target = Some((prev_name, backend_addr));
                        }
                        current_server = Some(fb_name);
                        backend_addr = fb_addr;
                        continue;
                    }
                }
                if let Some(reason) = kick_reason {
                    send_component_disconnect_for_state(
                        &mut client,
                        client_state,
                        client_compression,
                        handshake.protocol_version.0,
                        reason,
                    )
                    .await;
                } else if let Some(reason) = hold_timeout_reason {
                    // Final exit after a restart-hold timeout: send a
                    // clear disconnect instead of dropping the socket
                    // silently.
                    send_hold_disconnect(
                        &mut client,
                        client_state,
                        client_compression,
                        handshake.protocol_version.0,
                        reason,
                    )
                    .await;
                }
                break;
            }
            ProxyExit::Closed => break,
            ProxyExit::HotUpgradeExport { backend_buf } => {
                // Drain retained encrypted output before exporting cipher
                // state: encrypt_iv already advanced past pending bytes.
                match tokio::time::timeout(std::time::Duration::from_secs(5), client.flush()).await
                {
                    Ok(Ok(())) if client.pending_is_empty() => {}
                    _ => {
                        tracing::warn!(username = %identity.username, "hot-upgrade export aborted: encrypted output could not be flushed");
                        return;
                    }
                }
                let client_cipher = client.cipher_state();
                let client_std = client.into_inner().into_std().ok();
                let backend_std = backend.into_std().ok();
                if let (Some(c_stream), Some(b_stream)) = (client_std, backend_std) {
                    #[cfg(unix)]
                    let (
                        client_fd,
                        backend_fd,
                        client_wsa_protocol_info,
                        backend_wsa_protocol_info,
                    ) = {
                        use std::os::unix::io::AsRawFd;
                        let c_fd = c_stream.as_raw_fd();
                        let b_fd = b_stream.as_raw_fd();
                        let _ = super::upgrade::clear_cloexec(c_fd);
                        let _ = super::upgrade::clear_cloexec(b_fd);
                        (i64::from(c_fd), i64::from(b_fd), Vec::new(), Vec::new())
                    };
                    #[cfg(windows)]
                    let (
                        client_fd,
                        backend_fd,
                        client_wsa_protocol_info,
                        backend_wsa_protocol_info,
                    ) = {
                        use std::os::windows::io::AsRawSocket;
                        (
                            c_stream.as_raw_socket() as i64,
                            b_stream.as_raw_socket() as i64,
                            Vec::new(),
                            Vec::new(),
                        )
                    };
                    let sent = state.send_upgrade_session(super::upgrade::SessionSnapshot {
                        peer_addr,
                        username: identity.username.clone(),
                        uuid: *identity.uuid.as_bytes(),
                        target_server: current_server.clone(),
                        protocol_version: handshake.protocol_version.into(),
                        client_compression_threshold: client_compression
                            .map(|c| c.threshold as i32),
                        backend_compression_threshold: backend_compression
                            .map(|c| c.threshold as i32),
                        client_cipher,
                        backend_cipher: None,
                        properties: identity.properties.clone(),
                        client_buf: read_buf.to_vec(),
                        backend_buf: backend_buf.to_vec(),
                        client_fd,
                        backend_fd,
                        client_wsa_protocol_info,
                        backend_wsa_protocol_info,
                        client_state: wire_state_code(client_state),
                        backend_state: wire_state_code(backend_state),
                        last_pos_x: last_pos.x,
                        last_pos_y: last_pos.y,
                        last_pos_z: last_pos.z,
                        last_pos_yaw: last_pos.yaw,
                        last_pos_pitch: last_pos.pitch,
                        last_pos_valid: last_pos.valid,
                        pending_chat: pending_chat.clone(),
                        return_target: return_target.clone(),
                        handshake_host: handshake.server_address.clone(),
                        handshake_port: handshake.server_port,
                    });
                    if sent {
                        std::mem::forget(c_stream);
                        std::mem::forget(b_stream);
                    } else {
                        tracing::warn!(username = %identity.username, "hot-upgrade snapshot send failed; closing session sockets");
                    }
                }
                return;
            }
        }
    }

    state.unregister_player(&identity.username, &control_tx);
    state.online_players.fetch_sub(1, Ordering::Relaxed);
    if cfg.log_player_connections {
        info!(%peer_addr, username = %identity.username, "player disconnected");
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct PlayerLocaleState {
    pub detected: rad_core::i18n::ClientLang,
    pub override_lang: Option<rad_core::i18n::ClientLang>,
}

impl PlayerLocaleState {
    #[must_use]
    pub fn effective(&self) -> rad_core::i18n::ClientLang {
        self.override_lang.unwrap_or(self.detected)
    }
}

pub(super) enum ProxyExit {
    Closed,
    BackendClosed { kick_reason: Option<NbtTag> },
    Switch { name: String, addr: SocketAddr },
    HotUpgradeExport { backend_buf: BytesMut },
}

pub(super) enum ProxyCommand<'a> {
    ServerList,
    ServerSwitch(&'a str),
    Glist,
    Find(&'a str),
    Send { target: &'a str, server: &'a str },
    Alert(&'a str),
    Kick { target: &'a str, reason: &'a str },
    Ban(&'a str),
    Unban(&'a str),
    BanIp(&'a str),
    UnbanIp(&'a str),
    Whitelist(&'a str),
    RadProxy(&'a str),
    Lang(&'a str),
}

pub(super) enum StackFrame {
    Ready {
        id: i32,
        payload_start: usize,
        frame_end: usize,
    },
    TooLarge,
    Eof,
}

#[cfg(test)]
mod disconnect_component_tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn disconnect_keeps_original_coloured_component() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (server, _) = listener.accept().await.unwrap();
        let mut stream = EncryptedStream::new(server);
        let reason = NbtTag::Compound(std::collections::BTreeMap::from([
            ("text".into(), NbtTag::String("Вас забанено".into())),
            ("color".into(), NbtTag::String("#FF2A85".into())),
            (
                "extra".into(),
                NbtTag::List(vec![NbtTag::String("!".into())]),
            ),
        ]));
        send_component_disconnect_for_state(
            &mut stream,
            WireState::Play,
            None,
            rad_core::PROTOCOL_VERSION,
            reason.clone(),
        )
        .await;
        let packet = read_next_frame(&mut client, &mut BytesMut::new(), 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<PlayDisconnect>()
            .unwrap();
        assert_eq!(packet.reason, reason);
        assert_eq!(
            super::super::play::format_nbt_reason(&reason),
            "Вас забанено!"
        );
    }
}
