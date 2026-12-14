//! Login, Mojang authentication, and Velocity forwarding for `RadProxy`.

pub(super) use super::reconnect::fast_reconfig::{
    begin_server_switch, complete_backend_login_for_switch,
};
use super::*;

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

/// Single generic disconnect reason for every online-mode verify-token /
/// shared-secret failure, so the RSA phase cannot be used as an oracle
/// distinguishing decrypt failure, token mismatch, and bad secret size.
pub(super) const LOGIN_VERIFY_FAILED_MESSAGE: &str = "Failed to verify login";

fn login_verify_failed() -> TextComponent {
    TextComponent::text(LOGIN_VERIFY_FAILED_MESSAGE).color("red")
}

/// Validates handshake and `LoginStart` fields before RSA decryption or Mojang API calls.
pub(crate) fn validate_login_pre_auth(
    handshake: &Handshake,
    login: &LoginStart,
) -> std::result::Result<(), &'static str> {
    if handshake.protocol_version.0 <= 0 {
        return Err("Invalid protocol version.");
    }
    if handshake.server_address.is_empty()
        || handshake.server_address.len() > 255
        || handshake.server_address.chars().any(|c| c.is_control())
    {
        return Err("Invalid handshake server address.");
    }
    if !matches!(handshake.next_state, ConnectionState::Login) {
        return Err("Invalid handshake next state.");
    }
    let name = login.username.as_str();
    if name.is_empty()
        || name.len() > 16
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err("Invalid Minecraft username.");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_login(
    mut client: EncryptedStream,
    mut read_buf: BytesMut,
    peer_addr: SocketAddr,
    handshake: &Handshake,
    mut target_backend: Option<SocketAddr>,
    state: &Arc<ProxyState>,
    cfg: &ProxyConfig,
    radons: &RadonManager,
) {
    read_buf.reserve(4096);
    let login_frame = match timeout(
        cfg.handshake_timeout,
        read_next_frame(&mut client, &mut read_buf, cfg.max_packet_size),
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

    if let Err(msg) = validate_login_pre_auth(handshake, &login) {
        let reason = TextComponent::text(msg).color("red");
        send_login_disconnect(&mut client, &reason, None).await;
        return;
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

    // Perform online-mode RSA + AES-128-CFB8 + Mojang session authentication if enabled.
    let identity = if cfg.online_mode {
        match authenticate_online_client(&mut client, &mut read_buf, &login, peer_addr, state, cfg)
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
                if encode_packet(&forwarded_handshake, &mut initial_out).is_err() {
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
                    let Some((backend_comp, buf)) =
                        complete_backend_login_for_switch(&mut backend, peer_addr, &identity, cfg)
                            .await
                    else {
                        break;
                    };
                    (backend_comp, buf, WireState::Configuration)
                } else {
                    let Some((client_comp, backend_comp, buf)) = negotiate_initial_backend_login(
                        &mut client,
                        &mut backend,
                        peer_addr,
                        &identity,
                        cfg,
                    )
                    .await
                    else {
                        break;
                    };
                    client_compression = client_comp;
                    if legacy_protocol {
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
                    && handshake.protocol_version.0 == rad_core::PROTOCOL_VERSION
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
                        reason,
                    )
                    .await;
                } else if let Some(reason) = hold_timeout_reason {
                    // Final exit after a restart-hold timeout: send a
                    // clear disconnect instead of dropping the socket
                    // silently.
                    send_hold_disconnect(&mut client, client_state, client_compression, reason)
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

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct PlayerHoldPos {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub yaw: f32,
    pub pitch: f32,
    pub valid: bool,
}

enum HoldResult {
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
pub(super) enum ProbeKind {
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
pub(super) struct BackendProbes {
    pending: PendingProbes,
    restarting:
        std::sync::Arc<std::sync::Mutex<std::collections::HashMap<SocketAddr, std::time::Instant>>>,
}

fn strip_formatting_and_tags(raw: &str) -> String {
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

async fn probe_status_ping(addr: SocketAddr) -> bool {
    let Ok(Ok(mut stream)) =
        tokio::time::timeout(Duration::from_millis(75), TcpStream::connect(addr)).await
    else {
        return false;
    };
    let hs = Handshake {
        protocol_version: VarInt(rad_core::PROTOCOL_VERSION),
        server_address: addr.ip().to_string(),
        server_port: addr.port(),
        next_state: rad_core::state::ConnectionState::Status,
    };
    let mut out = BytesMut::new();
    if encode_packet_with_compression(&hs, &mut out, None).is_err()
        || encode_packet_with_compression(&StatusRequest, &mut out, None).is_err()
    {
        return false;
    }
    if tokio::time::timeout(Duration::from_millis(75), stream.write_all(&out))
        .await
        .is_err()
    {
        return false;
    }
    let mut buf = BytesMut::with_capacity(1024);
    matches!(
        tokio::time::timeout(
            Duration::from_millis(100),
            read_next_frame(&mut stream, &mut buf, 65_536),
        )
        .await,
        Ok(Ok(Some(pkt))) if pkt.id == StatusResponse::ID
    )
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
pub(super) enum ProbeOutcome {
    /// Probe completed and reported the backend ready (for
    /// `stopped_accepting`'s inverted probe: reported stopped).
    Ready,
    /// Probe completed and reported the backend not ready.
    NotReady,
    /// Probe infrastructure failed before any answer was delivered.
    Unknown,
}

impl BackendProbes {
    pub(super) fn mark_restarting(&self, addr: SocketAddr) {
        super::lock_recover(&self.restarting, "restarting backends")
            .insert(addr, std::time::Instant::now());
    }

    pub(super) fn is_marked_restarting(&self, addr: SocketAddr) -> bool {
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
    pub(super) async fn probe_ready(&self, addr: SocketAddr) -> bool {
        matches!(
            self.check_with(addr, ProbeKind::Ready, probe_status_ping(addr))
                .await,
            ProbeOutcome::Ready
        )
    }

    async fn stopped_accepting(&self, addr: SocketAddr) -> bool {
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
async fn send_hold_disconnect(
    client: &mut EncryptedStream,
    state: WireState,
    compression: Option<CompressionConfig>,
    reason: &str,
) {
    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        send_disconnect_for_state(client, state, compression, reason),
    )
    .await;
}

async fn send_hold_chat(
    client: &mut EncryptedStream,
    compression: Option<CompressionConfig>,
    text: &str,
    overlay: bool,
) -> Result<()> {
    let pkt = SystemChatMessage {
        content: NbtTag::String(text.to_owned()),
        overlay,
    };
    let mut out = BytesMut::new();
    encode_packet_with_compression(&pkt, &mut out, compression.map(|c| c.threshold))?;
    super::write_all_deadline(client, &out).await?;
    Ok(())
}

async fn send_freeze_position(
    client: &mut EncryptedStream,
    compression: Option<CompressionConfig>,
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
    let mut out = BytesMut::new();
    encode_packet_with_compression(&pkt, &mut out, compression.map(|c| c.threshold))?;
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
pub(super) const HOLD_CONTROL_QUEUE_CAPACITY: usize = 16;

/// Queues one non-Kick control message received during a hold onto
/// `queue`, or counts/drops it when the queue is full (plan 10.2).
/// Returns `true` when the message arrived during the hold (the hold
/// loop must then continue, not exit); `Kick` is handled by callers
/// before this is consulted.
pub(super) fn queue_hold_control(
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
/// [`super::try_send_control`].
fn requeue_hold_controls(
    tx: &PlayerControlSender,
    queued: std::collections::VecDeque<PlayerControl>,
) {
    for msg in queued {
        let _ = super::try_send_control(tx, msg);
    }
}

enum JoinHoldResult {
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
async fn hold_joining_player_until_backend_ready(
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
                        send_hold_disconnect(client, client_state, client_compression, &reason)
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
    bossbar_id: uuid::Uuid,
) {
    let mut out = BytesMut::new();
    let _ = encode_packet_with_compression(
        &rad_core::packet::play::BossBar {
            uuid: bossbar_id,
            action: rad_core::packet::play::BossBarAction::Remove,
        },
        &mut out,
        client_compression.map(|c| c.threshold),
    );
    let _ = super::write_all_deadline(client, &out).await;
}

#[allow(clippy::too_many_arguments)]
async fn hold_player_during_restart(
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
    if send_hold_chat(client, client_compression, hold_msg, false)
        .await
        .is_err()
    {
        return HoldResult::ClientClosed;
    }
    let mut tp_id = 900_000i32;
    if freeze
        && send_freeze_position(client, client_compression, last_pos, tp_id)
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
        let mut out = BytesMut::new();
        if encode_packet_with_compression(&pkt, &mut out, client_compression.map(|c| c.threshold))
            .is_err()
            || super::write_all_deadline(client, &out).await.is_err()
        {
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
                remove_hold_bossbar(client, client_compression, bossbar_id).await;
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
                        send_hold_disconnect(client, WireState::Play, client_compression, &reason)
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
                                    remove_hold_bossbar(client, client_compression, bossbar_id)
                                        .await;
                                }
                                if begin_server_switch(client, read_buf, client_compression, cfg)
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
                        remove_hold_bossbar(client, client_compression, bossbar_id).await;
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
                let mut out = BytesMut::new();
                if encode_packet_with_compression(
                    &KeepAliveClientbound { id: ka_id },
                    &mut out,
                    client_compression.map(|c| c.threshold),
                ).is_err() || super::write_all_deadline(client, &out).await.is_err() {
                    return HoldResult::ClientClosed;
                }
                let _ = send_hold_chat(client, client_compression, &cfg.seamless_restart_message, true).await;
                if cfg.seamless_restart_bossbar {
                    let total = cfg.seamless_restart_timeout_secs.max(1) as f32;
                    let rem = deadline.saturating_duration_since(tokio::time::Instant::now()).as_secs_f32();
                    let health = (rem / total).clamp(0.0, 1.0);
                    let mut bar_out = BytesMut::new();
                    if encode_packet_with_compression(
                        &rad_core::packet::play::BossBar {
                            uuid: bossbar_id,
                            action: rad_core::packet::play::BossBarAction::UpdateHealth { health },
                        },
                        &mut bar_out,
                        client_compression.map(|c| c.threshold),
                    )
                    .is_ok()
                    {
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
                                if send_freeze_position(client, client_compression, last_pos, tp_id).await.is_err() {
                                    return HoldResult::ClientClosed;
                                }
                            }
                            consumed = frame_end;
                        }
                        read_buf.advance(consumed);
                        // Bound the residue: an endless partial frame
                        // must not grow the buffer for the whole hold.
                        if matches!(
                            peek_frame_status(read_buf, cfg.max_packet_size),
                            FramePeek::Invalid
                        ) || read_buf.len() > cfg.max_packet_size.saturating_add(5)
                        {
                            return HoldResult::ClientClosed;
                        }
                    }
                }
            }
        }
    }
}

/// Current Minecraft protocol wire state for a connection half (`Login` -> `Configuration` -> `Play`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WireState {
    Login,
    Configuration,
    Play,
}

fn wire_state_code(state: WireState) -> u8 {
    match state {
        WireState::Login => 0,
        WireState::Configuration => 1,
        WireState::Play => 2,
    }
}

fn wire_state_from_code(code: u8) -> WireState {
    match code {
        0 => WireState::Login,
        1 => WireState::Configuration,
        _ => WireState::Play,
    }
}

/// Reconstructs and immediately resumes an adopted `Play` session from a hot-upgrade snapshot.
pub async fn resume_adopted_session(sess: super::upgrade::SessionSnapshot, state: Arc<ProxyState>) {
    #[cfg(unix)]
    let (client_std, backend_std) = {
        use std::os::unix::io::{FromRawFd, RawFd};
        let c = unsafe { std::net::TcpStream::from_raw_fd(sess.client_fd as RawFd) };
        let b = unsafe { std::net::TcpStream::from_raw_fd(sess.backend_fd as RawFd) };
        (c, b)
    };
    #[cfg(windows)]
    let (client_std, backend_std) = {
        use std::os::windows::io::FromRawSocket;
        let Ok(c_raw) = super::upgrade::adopt_wsa_socket(&sess.client_wsa_protocol_info) else {
            return;
        };
        let Ok(b_raw) = super::upgrade::adopt_wsa_socket(&sess.backend_wsa_protocol_info) else {
            return;
        };
        let c = unsafe { std::net::TcpStream::from_raw_socket(c_raw) };
        let b = unsafe { std::net::TcpStream::from_raw_socket(b_raw) };
        (c, b)
    };
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (sess, state);
        return;
    }
    #[cfg(any(unix, windows))]
    {
        let _ = client_std.set_nonblocking(true);
        let _ = backend_std.set_nonblocking(true);
        let Ok(client_tokio) = TcpStream::from_std(client_std) else {
            return;
        };
        let Ok(mut backend) = TcpStream::from_std(backend_std) else {
            return;
        };
        let mut client = EncryptedStream::from_cipher_state(client_tokio, sess.client_cipher);
        let mut client_buf = BytesMut::from(&sess.client_buf[..]);
        let backend_buf = BytesMut::from(&sess.backend_buf[..]);
        let cfg = state.config.load();
        let client_compression = sess
            .client_compression_threshold
            .and_then(|t| usize::try_from(t).ok())
            .map(|threshold| CompressionConfig {
                threshold,
                max_uncompressed_size: cfg.max_packet_size,
            });
        let mut backend_compression = sess
            .backend_compression_threshold
            .and_then(|t| usize::try_from(t).ok())
            .map(|threshold| CompressionConfig {
                threshold,
                max_uncompressed_size: cfg.max_packet_size,
            });
        let uuid = Uuid::from_bytes(sess.uuid);
        let lower_name = sess.username.to_ascii_lowercase();

        // Re-check access gates against the LIVE config before adopting the
        // session: bans/maintenance/whitelist may have changed in the new
        // process (or during the handoff), and an adopted socket must not
        // bypass them. Reasons mirror the normal login path.
        let live_cfg = state.current_config();
        let is_admin = live_cfg.admins.contains(&lower_name);
        let refuse_reason: Option<String> = if live_cfg
            .banned_ips
            .contains(&crate::config::canonical_ip(sess.peer_addr.ip()))
        {
            Some("Your IP address is banned from this proxy.".to_owned())
        } else if live_cfg.banned_players.contains(&lower_name) {
            Some("You are banned from this proxy.".to_owned())
        } else if live_cfg.maintenance_mode && !is_admin {
            Some(live_cfg.maintenance_kick_message.clone())
        } else if live_cfg.whitelist_enabled
            && !is_admin
            && !live_cfg.whitelist.contains(&lower_name)
        {
            Some("You are not whitelisted on this server.".to_owned())
        } else {
            None
        };
        if let Some(reason) = refuse_reason {
            info!(
                peer_addr = %sess.peer_addr,
                username = %sess.username,
                reason,
                "refusing adopted session: access denied by live config"
            );
            send_disconnect_for_state(
                &mut client,
                wire_state_from_code(sess.client_state),
                client_compression,
                &reason,
            )
            .await;
            return;
        }

        let (control_tx, mut control_rx) = mpsc::channel(super::PLAYER_CONTROL_CHANNEL_CAPACITY);
        state.register_player(
            sess.username.clone(),
            uuid,
            sess.target_server.clone(),
            sess.protocol_version,
            sess.handshake_host.clone(),
            sess.handshake_port,
            sess.peer_addr,
            control_tx.clone(),
        );
        state.online_players.fetch_add(1, Ordering::Relaxed);
        if let Some(ref server_name) = sess.target_server {
            state.increment_server_player(server_name);
        }

        let mut backend_addr = backend.peer_addr().ok().or_else(|| {
            sess.target_server
                .as_deref()
                .and_then(|s| cfg.servers.get(s).copied())
        });
        let mut current_server = sess.target_server.clone();
        let mut return_target = sess.return_target.clone();
        let mut client_state = wire_state_from_code(sess.client_state);
        let mut backend_state = wire_state_from_code(sess.backend_state);
        let mut last_pos = PlayerHoldPos {
            x: sess.last_pos_x,
            y: sess.last_pos_y,
            z: sess.last_pos_z,
            yaw: sess.last_pos_yaw,
            pitch: sess.last_pos_pitch,
            valid: sess.last_pos_valid,
        };
        let mut player_lang = PlayerLocaleState::default();
        let mut backend_buf_cur = backend_buf;
        // Adopted sessions start with no Configuration transcript (the
        // binary snapshot format is unchanged): silent replay becomes
        // available only after a fresh Configuration phase records one.
        let mut reconnect_transcript: Option<super::reconnect::transcript::ConfigTranscript> = None;
        let mut ui_tracker = super::reconnect::ui_tracker::PlayUiTracker::new(
            live_cfg.reconnect_mode == crate::config::ReconnectMode::Seamless,
            super::reconnect::protocol_ids::ProtocolReconnectIds::for_version(
                sess.protocol_version,
            ),
        );
        let mut pending_chat: Option<String> = sess.pending_chat.clone().or_else(|| {
            if cfg
                .admins
                .iter()
                .any(|a| a.eq_ignore_ascii_case(&sess.username))
            {
                state.available_update_notice()
            } else {
                None
            }
        });

        loop {
            let live_cfg = state.config.load();
            ui_tracker
                .set_enabled(live_cfg.reconnect_mode == crate::config::ReconnectMode::Seamless);
            let exit = super::play::proxy_with_server_switch(
                &mut client,
                &mut backend,
                &mut client_buf,
                backend_buf_cur,
                &mut client_state,
                &mut backend_state,
                client_compression,
                backend_compression,
                &mut pending_chat,
                &state,
                sess.peer_addr,
                &sess.username,
                current_server.as_deref(),
                &mut control_rx,
                &mut last_pos,
                &mut player_lang,
                sess.protocol_version < 764,
                sess.protocol_version,
                return_target.as_ref(),
                &live_cfg,
                &mut reconnect_transcript,
                &mut ui_tracker,
            )
            .await;

            if let Some(ref server_name) = current_server {
                state.decrement_server_player(server_name);
            }
            match exit {
                ProxyExit::Switch { name, addr } => {
                    state
                        .metrics
                        .server_switches
                        .fetch_add(1, Ordering::Relaxed);
                    info!(peer_addr = %sess.peer_addr, username = %sess.username, %addr, server = %name, "switching backend server");
                    return_target = None;
                    client_state = WireState::Configuration;
                    let Some((conn_name, conn_addr, mut new_backend)) =
                        connect_with_fallback(&sess.username, Some(&name), addr, &live_cfg).await
                    else {
                        break;
                    };
                    current_server = conn_name;
                    backend_addr = Some(conn_addr);
                    state.update_player_server(&sess.username, current_server.clone());
                    let _ = new_backend.set_nodelay(true);
                    let identity = PlayerIdentity {
                        uuid,
                        username: sess.username.clone(),
                        properties: sess.properties.clone(),
                    };
                    let hs = Handshake {
                        protocol_version: VarInt(sess.protocol_version),
                        server_address: conn_addr.ip().to_string(),
                        server_port: conn_addr.port(),
                        next_state: ConnectionState::Login,
                    };
                    let forwarded =
                        format_forwarded_handshake(&hs, sess.peer_addr, &identity, &live_cfg);
                    let ls = LoginStart {
                        username: sess.username.clone(),
                        player_uuid: uuid,
                    };
                    let mut init_out = BytesMut::with_capacity(256);
                    if encode_packet(&forwarded, &mut init_out).is_err()
                        || encode_packet(&ls, &mut init_out).is_err()
                        || super::write_all_deadline(&mut new_backend, &init_out)
                            .await
                            .is_err()
                    {
                        break;
                    }
                    let Some((comp, buf)) = complete_backend_login_for_switch(
                        &mut new_backend,
                        sess.peer_addr,
                        &identity,
                        &live_cfg,
                    )
                    .await
                    else {
                        break;
                    };
                    backend = new_backend;
                    backend_compression = comp;
                    backend_buf_cur = buf;
                    backend_state = WireState::Configuration;
                    if let Some(ref server_name) = current_server {
                        state.increment_server_player(server_name);
                    }
                }
                ProxyExit::BackendClosed { kick_reason } if live_cfg.seamless_restart => {
                    if let Some(b_addr) = backend_addr {
                        let reason_matches = kick_reason.as_ref().is_some_and(|r| {
                            let plain = super::play::format_nbt_reason(r);
                            let s = strip_formatting_and_tags(&plain).to_lowercase();
                            live_cfg
                                .restart_disconnect_reasons
                                .iter()
                                .any(|pat| !pat.is_empty() && s.contains(&pat.to_lowercase()))
                        });
                        let unexpected_eof =
                            kick_reason.is_none() && live_cfg.hold_on_unexpected_eof;
                        let backend_down = reason_matches
                            || unexpected_eof
                            || state.backend_probes.stopped_accepting(b_addr).await;
                        if backend_down {
                            info!(
                                peer_addr = %sess.peer_addr,
                                username = %sess.username,
                                server = sess.target_server.as_deref().unwrap_or("direct"),
                                backend_addr = %b_addr,
                                timeout_secs = live_cfg.seamless_restart_timeout_secs,
                                "Backend closed during play; holding player for seamless restart"
                            );
                            match hold_player_during_restart(
                                &mut client,
                                &mut client_buf,
                                client_compression,
                                b_addr,
                                last_pos,
                                &live_cfg,
                                &state.backend_probes,
                                &state.metrics,
                                &mut control_rx,
                                &sess.username,
                            )
                            .await
                            {
                                HoldResult::Reconnected {
                                    name: reconnected_name,
                                    addr: reconnected_addr,
                                    stream: mut new_stream,
                                    queued,
                                } => {
                                    let _ = new_stream.set_nodelay(true);
                                    if reconnected_name.is_none() {
                                        // Same-backend restart with the
                                        // client still in Play: run the
                                        // reconnect engine (silent replay
                                        // when a transcript was recorded
                                        // in this process, else parallel
                                        // fast-reconfigure).
                                        let identity = PlayerIdentity {
                                            uuid,
                                            username: sess.username.clone(),
                                            properties: sess.properties.clone(),
                                        };
                                        let hs = Handshake {
                                            protocol_version: VarInt(sess.protocol_version),
                                            server_address: reconnected_addr.ip().to_string(),
                                            server_port: reconnected_addr.port(),
                                            next_state: ConnectionState::Login,
                                        };
                                        match super::reconnect::execute_reconnect(
                                            &mut client,
                                            &mut client_buf,
                                            client_compression,
                                            Some(new_stream),
                                            reconnected_addr,
                                            &hs,
                                            sess.peer_addr,
                                            &identity,
                                            &live_cfg,
                                            sess.protocol_version < 764,
                                            sess.protocol_version,
                                            reconnect_transcript.as_ref(),
                                            &mut ui_tracker,
                                            &state.metrics,
                                        )
                                        .await
                                        {
                                            super::reconnect::ReconnectOutcome::Play {
                                                backend: b,
                                                backend_compression: bc,
                                                backend_buf: bb,
                                            } => {
                                                backend = b;
                                                backend_compression = bc;
                                                backend_buf_cur = bb;
                                                client_state = WireState::Play;
                                                backend_state = WireState::Play;
                                            }
                                            super::reconnect::ReconnectOutcome::Configuration {
                                                backend: b,
                                                backend_compression: bc,
                                                backend_buf: bb,
                                            } => {
                                                backend = b;
                                                backend_compression = bc;
                                                backend_buf_cur = bb;
                                                client_state = WireState::Configuration;
                                                backend_state = WireState::Configuration;
                                                pending_chat = Some(rad_core::i18n::translate(
                                                    player_lang.effective(),
                                                    rad_core::i18n::ClientMsg::Reconnected,
                                                ));
                                            }
                                            super::reconnect::ReconnectOutcome::ClientClosed => {
                                                break;
                                            }
                                        }
                                        state.clear_backend_restarting(reconnected_addr);
                                        requeue_hold_controls(&control_tx, queued);
                                        if let Some(ref server_name) = current_server {
                                            state.increment_server_player(server_name);
                                        }
                                        continue;
                                    }
                                    // Limbo escalation (10.1/10.2) in
                                    // the resumed-session path: track
                                    // the new server + auto-return.
                                    if reconnected_name.is_some() {
                                        if let Some(prev_name) = current_server.clone() {
                                            return_target = Some((prev_name, b_addr));
                                        }
                                        current_server = reconnected_name;
                                        backend_addr = Some(reconnected_addr);
                                    }
                                    // Only the connected addr clears
                                    // its restarting mark (10.1).
                                    state.clear_backend_restarting(reconnected_addr);
                                    requeue_hold_controls(&control_tx, queued);
                                    let hs = Handshake {
                                        protocol_version: VarInt(sess.protocol_version),
                                        server_address: reconnected_addr.ip().to_string(),
                                        server_port: reconnected_addr.port(),
                                        next_state: ConnectionState::Login,
                                    };
                                    // Mirror the normal initial-login
                                    // path: the backend replay must use
                                    // the forwarding-mode handshake
                                    // (Legacy/BungeeGuard embed the
                                    // real IP/UUID in server_address).
                                    let identity = PlayerIdentity {
                                        uuid,
                                        username: sess.username.clone(),
                                        properties: sess.properties.clone(),
                                    };
                                    let forwarded = format_forwarded_handshake(
                                        &hs,
                                        sess.peer_addr,
                                        &identity,
                                        &live_cfg,
                                    );
                                    let ls = LoginStart {
                                        username: sess.username.clone(),
                                        player_uuid: uuid,
                                    };
                                    let mut init_out = BytesMut::new();
                                    if encode_packet(&forwarded, &mut init_out).is_err()
                                        || encode_packet(&ls, &mut init_out).is_err()
                                        || super::write_all_deadline(&mut new_stream, &init_out)
                                            .await
                                            .is_err()
                                    {
                                        break;
                                    }
                                    let mut b_buf = BytesMut::new();
                                    let mut b_comp: Option<CompressionConfig> = None;
                                    let mut login_ok = false;
                                    loop {
                                        let Ok(Ok(Some(pkt))) = tokio::time::timeout(
                                            live_cfg.handshake_timeout,
                                            read_next_frame_with_compression(
                                                &mut new_stream,
                                                &mut b_buf,
                                                live_cfg.max_packet_size,
                                                b_comp,
                                            ),
                                        )
                                        .await
                                        else {
                                            break;
                                        };
                                        if pkt.id == SetCompression::ID
                                            && let Ok(sc) =
                                                SetCompression::decode_body(&mut &pkt.payload[..])
                                        {
                                            b_comp = (sc.threshold.0 >= 0).then_some(
                                                CompressionConfig {
                                                    threshold: sc.threshold.0 as usize,
                                                    max_uncompressed_size: live_cfg.max_packet_size,
                                                },
                                            );
                                        } else if pkt.id == LoginPluginRequest::ID
                                            && let Ok(req) = LoginPluginRequest::decode_body(
                                                &mut &pkt.payload[..],
                                            )
                                        {
                                            let data = if req.channel == "velocity:player_info"
                                                && live_cfg.forwarding_mode
                                                    == ForwardingMode::Modern
                                            {
                                                rad_core::security::forwarding::encode_velocity_forwarding(
                                                    &rad_core::security::forwarding::ForwardingData {
                                                        address: sess.peer_addr.ip().to_string(),
                                                        uuid,
                                                        username: sess.username.clone(),
                                                        properties: sess.properties.clone(),
                                                    },
                                                    &live_cfg.forwarding_secret,
                                                )
                                                .ok()
                                            } else {
                                                None
                                            };
                                            let resp = LoginPluginResponse {
                                                message_id: req.message_id,
                                                successful: data.is_some(),
                                                data: data.unwrap_or_default(),
                                            };
                                            let mut r_out = BytesMut::new();
                                            if encode_packet_with_compression(
                                                &resp,
                                                &mut r_out,
                                                b_comp.map(|c| c.threshold),
                                            )
                                            .is_err()
                                                || super::write_all_deadline(
                                                    &mut new_stream,
                                                    &r_out,
                                                )
                                                .await
                                                .is_err()
                                            {
                                                break;
                                            }
                                        } else if pkt.id == LoginSuccess::ID {
                                            let mut ack_out = BytesMut::new();
                                            if encode_packet_with_compression(
                                                &LoginAcknowledged,
                                                &mut ack_out,
                                                b_comp.map(|c| c.threshold),
                                            )
                                            .is_ok()
                                                && super::write_all_deadline(
                                                    &mut new_stream,
                                                    &ack_out,
                                                )
                                                .await
                                                .is_ok()
                                            {
                                                login_ok = true;
                                            }
                                            break;
                                        }
                                    }
                                    if !login_ok {
                                        break;
                                    }
                                    backend = new_stream;
                                    backend_compression = b_comp;
                                    client_state = WireState::Configuration;
                                    backend_state = WireState::Configuration;
                                    backend_buf_cur = b_buf;
                                    pending_chat = Some(rad_core::i18n::translate(
                                        player_lang.effective(),
                                        rad_core::i18n::ClientMsg::Reconnected,
                                    ));
                                    if let Some(ref server_name) = current_server {
                                        state.increment_server_player(server_name);
                                    }
                                    continue;
                                }
                                HoldResult::ClientClosed => break,
                                HoldResult::Timeout { limbo_failed } => {
                                    // Final exit in the resumed path:
                                    // tell the client why instead of
                                    // dropping the socket silently.
                                    send_hold_disconnect(
                                        &mut client,
                                        client_state,
                                        client_compression,
                                        if limbo_failed {
                                            "Backend unreachable, please rejoin later."
                                        } else {
                                            "Backend restarting, please rejoin."
                                        },
                                    )
                                    .await;
                                    break;
                                }
                            }
                        }
                    }
                    break;
                }
                ProxyExit::HotUpgradeExport { backend_buf } => {
                    match tokio::time::timeout(std::time::Duration::from_secs(5), client.flush())
                        .await
                    {
                        Ok(Ok(())) if client.pending_is_empty() => {}
                        _ => {
                            tracing::warn!(username = %sess.username, "hot-upgrade export aborted: encrypted output could not be flushed");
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
                            peer_addr: sess.peer_addr,
                            username: sess.username.clone(),
                            uuid: sess.uuid,
                            target_server: current_server.clone(),
                            protocol_version: sess.protocol_version,
                            client_compression_threshold: sess.client_compression_threshold,
                            backend_compression_threshold: backend_compression
                                .map(|c| c.threshold as i32),
                            client_cipher,
                            backend_cipher: None,
                            properties: sess.properties.clone(),
                            client_buf: client_buf.to_vec(),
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
                            handshake_host: sess.handshake_host.clone(),
                            handshake_port: sess.handshake_port,
                        });
                        if sent {
                            std::mem::forget(c_stream);
                            std::mem::forget(b_stream);
                        } else {
                            tracing::warn!(username = %sess.username, "hot-upgrade snapshot send failed; closing session sockets");
                        }
                    }
                    return;
                }
                _ => break,
            }
        }
        state.unregister_player(&sess.username, &control_tx);
        state.online_players.fetch_sub(1, Ordering::Relaxed);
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

/// Performs `EncryptionRequest` / `EncryptionResponse` + Mojang `hasJoined` verification
/// and activates `AES-128-CFB8` on `client`.
pub(super) async fn authenticate_online_client(
    client: &mut EncryptedStream,
    read_buf: &mut BytesMut,
    login: &LoginStart,
    peer_addr: SocketAddr,
    state: &ProxyState,
    cfg: &ProxyConfig,
) -> std::result::Result<PlayerIdentity, TextComponent> {
    let keypair = state
        .keypair
        .as_ref()
        .ok_or_else(|| TextComponent::text("Proxy RSA keypair not initialized.").color("red"))?;

    let mut verify_token = [0u8; 4];
    rand::thread_rng().fill_bytes(&mut verify_token);

    let enc_req = EncryptionRequest {
        server_id: String::new(),
        public_key: keypair.public_key_der.clone(),
        verify_token: verify_token.to_vec(),
        should_authenticate: true,
    };

    let mut out = BytesMut::new();
    if encode_packet(&enc_req, &mut out).is_err()
        || super::write_all_deadline(client, &out).await.is_err()
    {
        return Err(TextComponent::text("Failed to send encryption request.").color("red"));
    }

    let resp_frame = match timeout(
        cfg.handshake_timeout,
        read_next_frame(client, read_buf, cfg.max_packet_size),
    )
    .await
    {
        Ok(Ok(Some(f))) if f.id == EncryptionResponse::ID => f,
        _ => return Err(TextComponent::text("Encryption response timed out.").color("red")),
    };

    let enc_resp = resp_frame
        .decode_as::<EncryptionResponse>()
        .map_err(|_| TextComponent::text("Malformed encryption response.").color("red"))?;

    // RSA PKCS#1 decrypts on the blocking pool so a login flood cannot
    // stall the connection's core thread. `keypair` is an
    // `Arc<ProxyKeypair>`, so this clone is a refcount bump, not a deep
    // copy of the private key.
    let (token_result, secret_result) = {
        let keypair_clone = std::sync::Arc::clone(keypair);
        let verify_ciphertext = enc_resp.verify_token.clone();
        let secret_ciphertext = enc_resp.shared_secret.clone();
        tokio::task::spawn_blocking(move || {
            (
                keypair_clone.decrypt(&verify_ciphertext),
                keypair_clone.decrypt(&secret_ciphertext),
            )
        })
        .await
        .unwrap_or_else(|_| {
            (
                Err(rad_core::error::Error::Crypto(
                    "rsa decrypt task panicked".into(),
                )),
                Err(rad_core::error::Error::Crypto(
                    "rsa decrypt task panicked".into(),
                )),
            )
        })
    };
    // Every decrypt/token failure returns the same generic reason and
    // the token comparison is constant-time: distinct messages would
    // let an unauthenticated peer oracle-probe the RSA phase.
    let decrypted_token = token_result.map_err(|_| login_verify_failed())?;
    if !constant_time_eq(&decrypted_token, &verify_token) {
        return Err(login_verify_failed());
    }

    let decrypted_secret = secret_result.map_err(|_| login_verify_failed())?;
    let secret: [u8; 16] = decrypted_secret
        .try_into()
        .map_err(|_| login_verify_failed())?;

    client.enable_encryption(&secret);

    let server_hash = mojang_server_hash("", &secret, &keypair.public_key_der);
    let client_ip = cfg.prevent_client_proxy_connections.then(|| peer_addr.ip());
    let mut profile = verify_mojang_session(&state.http, &login.username, &server_hash, client_ip)
        .await
        .map_err(|error| {
            warn!(
                player = %login.username,
                %error,
                "Rejecting player: invalid Mojang session (set online_mode = false in rad.properties only for offline/proxy clients)"
            );
            TextComponent::text("Failed to verify username with Mojang.").color("red")
        })?;

    let (properties, cache_result) = state.profile_cache.resolve_verified(
        profile.uuid,
        &profile.name,
        std::mem::take(&mut profile.properties),
    );
    if let Err(error) = cache_result {
        warn!(username = %profile.name, %error, "could not persist authenticated profile cache");
    }
    profile.properties = properties;

    Ok(PlayerIdentity {
        uuid: profile.uuid,
        username: profile.name,
        properties: profile.properties,
    })
}

/// Negotiates initial Login with the backend for all forwarding modes (`None`, `Legacy`,
/// `BungeeGuard`, and `Modern`), tracking `SetCompression` until `LoginSuccess` or `LoginDisconnect`.
///
/// Returns `Some((client_compression, backend_compression, leftover_backend_buf))` on `LoginSuccess`, or `None` if login failed.
pub(super) async fn negotiate_initial_backend_login(
    client: &mut EncryptedStream,
    backend: &mut TcpStream,
    peer_addr: SocketAddr,
    identity: &PlayerIdentity,
    config: &ProxyConfig,
) -> Option<(
    Option<CompressionConfig>,
    Option<CompressionConfig>,
    BytesMut,
)> {
    let mut backend_buf = BytesMut::with_capacity(1024);
    let mut client_compression: Option<CompressionConfig> = None;
    let mut backend_compression: Option<CompressionConfig> = None;

    loop {
        let frame = match timeout(
            config.handshake_timeout,
            read_next_frame_with_compression(
                backend,
                &mut backend_buf,
                config.max_packet_size,
                backend_compression,
            ),
        )
        .await
        {
            Ok(Ok(Some(frame))) => frame,
            _ => return None,
        };

        match frame.id {
            LoginPluginRequest::ID => {
                let Ok(req) = frame.decode_as::<LoginPluginRequest>() else {
                    return None;
                };
                if config.forwarding_mode == ForwardingMode::Modern
                    && req.channel == VELOCITY_FORWARDING_CHANNEL
                {
                    let data = ForwardingData {
                        address: peer_addr.ip().to_string(),
                        uuid: identity.uuid,
                        username: identity.username.clone(),
                        properties: identity.properties.clone(),
                    };
                    let Ok(signed) = encode_velocity_forwarding(&data, &config.forwarding_secret)
                    else {
                        return None;
                    };
                    let resp = LoginPluginResponse {
                        message_id: req.message_id,
                        successful: true,
                        data: signed,
                    };
                    let mut out = BytesMut::new();
                    if encode_packet_with_compression(
                        &resp,
                        &mut out,
                        backend_compression.map(|c| c.threshold),
                    )
                    .is_err()
                        || super::write_all_deadline(backend, &out).await.is_err()
                    {
                        return None;
                    }
                    debug!(%peer_addr, username = %identity.username, "sent Velocity Modern Forwarding payload");
                } else {
                    let mut out = BytesMut::new();
                    if encode_frame_with_compression(
                        frame.id,
                        &frame.payload,
                        &mut out,
                        client_compression.map(|c| c.threshold),
                    )
                    .is_err()
                        || super::write_all_deadline(client, &out).await.is_err()
                    {
                        return None;
                    }
                }
            }
            SetCompression::ID => {
                let Ok(pkt) = frame.decode_as::<SetCompression>() else {
                    return None;
                };
                let mut out = BytesMut::new();
                if encode_packet_with_compression(
                    &pkt,
                    &mut out,
                    client_compression.map(|c| c.threshold),
                )
                .is_err()
                    || super::write_all_deadline(client, &out).await.is_err()
                {
                    return None;
                }
                if pkt.threshold.0 >= 0 {
                    let comp = Some(compression_config(
                        pkt.threshold.0 as usize,
                        config.max_packet_size,
                    ));
                    backend_compression = comp;
                    client_compression = comp;
                }
            }
            LoginSuccess::ID | LoginDisconnect::ID => {
                let is_disconnect = frame.id == LoginDisconnect::ID;
                if !is_disconnect
                    && client_compression.is_none()
                    && config.compression_threshold >= 0
                {
                    let thresh = config.compression_threshold;
                    let mut comp_out = BytesMut::new();
                    if encode_packet(
                        &SetCompression {
                            threshold: VarInt(thresh),
                        },
                        &mut comp_out,
                    )
                    .is_err()
                        || super::write_all_deadline(client, &comp_out).await.is_err()
                    {
                        return None;
                    }
                    client_compression =
                        Some(compression_config(thresh as usize, config.max_packet_size));
                }
                let mut out = BytesMut::new();
                if encode_frame_with_compression(
                    frame.id,
                    &frame.payload,
                    &mut out,
                    client_compression.map(|c| c.threshold),
                )
                .is_err()
                    || super::write_all_deadline(client, &out).await.is_err()
                {
                    return None;
                }
                return (!is_disconnect).then_some((
                    client_compression,
                    backend_compression,
                    backend_buf,
                ));
            }
            EncryptionRequest::ID => {
                warn!(
                    %peer_addr,
                    player = %identity.username,
                    "backend server sent EncryptionRequest; backend servers behind RadProxy must have online-mode=false"
                );
                let reason = TextComponent::text(
                    "Backend server has online-mode=true. Set online-mode=false on the backend server.",
                )
                .color("red");
                send_login_disconnect(client, &reason, client_compression.map(|c| c.threshold))
                    .await;
                return None;
            }
            _ => {
                let mut out = BytesMut::new();
                if encode_frame_with_compression(
                    frame.id,
                    &frame.payload,
                    &mut out,
                    client_compression.map(|c| c.threshold),
                )
                .is_err()
                    || super::write_all_deadline(client, &out).await.is_err()
                {
                    return None;
                }
            }
        }
    }
}

pub(super) async fn send_login_disconnect(
    client: &mut EncryptedStream,
    reason: &TextComponent,
    compression_threshold: Option<usize>,
) {
    if let Ok(pkt) = LoginDisconnect::from_text(reason) {
        let mut out = BytesMut::new();
        if encode_packet_with_compression(&pkt, &mut out, compression_threshold).is_ok() {
            let _ = super::write_all_deadline(client, &out).await;
        }
    }
}

pub(super) async fn send_disconnect_for_state(
    client: &mut EncryptedStream,
    state: WireState,
    compression: Option<CompressionConfig>,
    reason: &str,
) {
    let mut out = BytesMut::new();
    let encoded = match state {
        WireState::Login => LoginDisconnect::from_text(&TextComponent::text(reason).color("red"))
            .and_then(|pkt| {
                encode_packet_with_compression(&pkt, &mut out, compression.map(|c| c.threshold))
            }),
        WireState::Configuration => {
            let pkt = ConfigurationDisconnect {
                reason: NbtTag::String(reason.to_owned()),
            };
            encode_packet_with_compression(&pkt, &mut out, compression.map(|c| c.threshold))
        }
        WireState::Play => {
            let pkt = PlayDisconnect {
                reason: NbtTag::String(reason.to_owned()),
            };
            encode_packet_with_compression(&pkt, &mut out, compression.map(|c| c.threshold))
        }
    };
    if encoded.is_ok() {
        let _ = super::write_all_deadline(client, &out).await;
    }
}

async fn send_component_disconnect_for_state(
    client: &mut EncryptedStream,
    state: WireState,
    compression: Option<CompressionConfig>,
    reason: NbtTag,
) {
    let mut out = BytesMut::new();
    let encoded = match state {
        WireState::Login => LoginDisconnect::from_text(&TextComponent::text(
            super::play::format_nbt_reason(&reason),
        ))
        .and_then(|pkt| {
            encode_packet_with_compression(&pkt, &mut out, compression.map(|c| c.threshold))
        }),
        WireState::Configuration => encode_packet_with_compression(
            &ConfigurationDisconnect { reason },
            &mut out,
            compression.map(|c| c.threshold),
        ),
        WireState::Play => encode_packet_with_compression(
            &PlayDisconnect { reason },
            &mut out,
            compression.map(|c| c.threshold),
        ),
    };
    if encoded.is_ok() {
        let _ = super::write_all_deadline(client, &out).await;
    }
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
            super::super::lock_recover(&probes.pending, "backend probes").insert((addr, kind), rx);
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
        send_component_disconnect_for_state(&mut stream, WireState::Play, None, reason.clone())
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
