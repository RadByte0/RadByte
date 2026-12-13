//! Login, Mojang authentication, and Velocity forwarding for `RadProxy`.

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
            state.kick_player(&identity.username, "You logged in from another location.");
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
    let mut claimed: Option<(
        mpsc::UnboundedReceiver<PlayerControl>,
        mpsc::UnboundedSender<PlayerControl>,
    )> = None;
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
        let (control_tx, control_rx) = mpsc::unbounded_channel();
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
                    state.kick_player(&identity.username, "You logged in from another location.");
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
        let _ = control_tx.send(PlayerControl::SystemChat(notice));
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
                    JoinHoldResult::Connected(name, addr, stream) => {
                        current_server = name;
                        backend_addr = addr;
                        preconnected_backend = Some(stream);
                        continue;
                    }
                    JoinHoldResult::ClientClosed => break,
                    JoinHoldResult::Timeout => {}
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

        // Replay Handshake + LoginStart to the backend (with optional Legacy/BungeeGuard forwarding).
        let forwarded_handshake = format_forwarded_handshake(handshake, peer_addr, &identity, cfg);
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
                Ok(()) => {
                    encode_frame_with_compression(LoginStart::ID, &payload, &mut initial_out, None)
                }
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

        let (backend_compression, initial_backend_buf, mut backend_state) = if client_state
            == WireState::Configuration
        {
            let Some((backend_comp, buf)) =
                complete_backend_login_for_switch(&mut backend, peer_addr, &identity, cfg).await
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
        };

        if let Some(ref server_name) = current_server {
            state.increment_server_player(server_name);
        }

        info!(%peer_addr, username = %identity.username, %backend_addr, server = ?current_server, "proxying connection");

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
                    )
                    .await
                    {
                        HoldResult::Reconnected(stream) => {
                            preconnected_backend = Some(stream);
                            client_state = WireState::Configuration;
                            pending_chat = Some(rad_core::i18n::translate(
                                player_lang.effective(),
                                rad_core::i18n::ClientMsg::Reconnected,
                            ));
                            continue;
                        }
                        HoldResult::ClientClosed => break,
                        HoldResult::Timeout => {
                            warn!(%peer_addr, username = %identity.username, %backend_addr, "seamless restart timed out");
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
    Reconnected(TcpStream),
    Timeout,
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

/// Share only in-flight checks, so a mass disconnect doesn't open one probe per player.
/// Completed results are not cached: the backend can stop or return at any time.
#[derive(Default)]
pub(super) struct BackendProbes {
    pending: std::sync::Arc<
        std::sync::Mutex<
            std::collections::HashMap<SocketAddr, tokio::sync::watch::Receiver<Option<bool>>>,
        >,
    >,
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
    /// per player per poll.
    async fn probe_ready(&self, addr: SocketAddr) -> bool {
        self.check_with(addr, probe_status_ping(addr)).await
    }

    async fn stopped_accepting(&self, addr: SocketAddr) -> bool {
        if self.is_marked_restarting(addr) {
            return true;
        }
        self.check_with(addr, async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            !probe_status_ping(addr).await
        })
        .await
    }

    async fn check_with<F>(&self, addr: SocketAddr, probe: F) -> bool
    where
        F: std::future::Future<Output = bool> + Send + 'static,
    {
        let mut rx = {
            let mut pending = super::lock_recover(&self.pending, "backend probes");
            if let Some(rx) = pending.get(&addr) {
                rx.clone()
            } else {
                let (tx, rx) = tokio::sync::watch::channel(None);
                pending.insert(addr, rx.clone());
                let pending = std::sync::Arc::clone(&self.pending);
                tokio::spawn(async move {
                    let result = probe.await;
                    let mut pending = super::lock_recover(&pending, "backend probes");
                    pending.remove(&addr);
                    let _ = tx.send(Some(result));
                });
                rx
            }
        };
        loop {
            if let Some(result) = *rx.borrow_and_update() {
                return result;
            }
            if rx.changed().await.is_err() {
                return true;
            }
        }
    }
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

enum JoinHoldResult {
    Connected(Option<String>, SocketAddr, TcpStream),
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
    control_rx: &mut mpsc::UnboundedReceiver<PlayerControl>,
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
    let deadline = now + Duration::from_secs(hold_timeout_secs);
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

    loop {
        if tokio::time::Instant::now() >= deadline {
            return JoinHoldResult::Timeout;
        }
        tokio::select! {
            ctrl = control_rx.recv() => {
                if matches!(ctrl, Some(PlayerControl::Kick(_))) {
                    return JoinHoldResult::ClientClosed;
                }
            }
            _ = poll_tick.tick() => {
                if tokio::time::Instant::now() < cooldown_until {
                    continue;
                }
                let ready = if poll_ms >= 200 {
                    if probes.probe_ready(backend_addr).await {
                        consecutive_ready = consecutive_ready.saturating_add(1);
                        consecutive_ready >= 2
                    } else {
                        consecutive_ready = 0;
                        false
                    }
                } else {
                    true
                };
                if !ready {
                    continue;
                }
                if let Some((name, addr, stream)) = connect_with_fallback(
                    username,
                    current_server,
                    backend_addr,
                    cfg,
                )
                .await
                {
                    return JoinHoldResult::Connected(name, addr, stream);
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
    control_rx: &mut mpsc::UnboundedReceiver<PlayerControl>,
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
    let mut consecutive_ready: u8 = 0;
    let mut poll_tick = tokio::time::interval(Duration::from_millis(cfg.seamless_restart_poll_ms));
    poll_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut keepalive_tick = tokio::time::interval(Duration::from_secs(2));
    keepalive_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut ka_id = 1i64;

    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            if cfg.seamless_restart_bossbar {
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
            return HoldResult::Timeout;
        }
        tokio::select! {
            ctrl = control_rx.recv() => {
                if matches!(ctrl, Some(PlayerControl::Kick(_))) {
                    return HoldResult::ClientClosed;
                }
            }
            _ = poll_tick.tick() => {
                if tokio::time::Instant::now() < cooldown_until {
                    continue;
                }
                let ready = if cfg.seamless_restart_poll_ms >= 200 {
                    if probes.probe_ready(backend_addr).await {
                        consecutive_ready = consecutive_ready.saturating_add(1);
                        consecutive_ready >= 2
                    } else {
                        consecutive_ready = 0;
                        false
                    }
                } else {
                    true
                };
                if !ready {
                    continue;
                }
                if let Ok(Ok(probe)) = tokio::time::timeout(
                    Duration::from_millis(400),
                    TcpStream::connect(backend_addr),
                ).await {
                    if cfg.seamless_restart_bossbar {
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
                    if begin_server_switch(client, read_buf, client_compression, cfg).await.is_ok() {
                        return HoldResult::Reconnected(probe);
                    }
                    return HoldResult::ClientClosed;
                }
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
        let (control_tx, mut control_rx) = mpsc::unbounded_channel();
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
                            )
                            .await
                            {
                                HoldResult::Reconnected(mut new_stream) => {
                                    let _ = new_stream.set_nodelay(true);
                                    let hs = Handshake {
                                        protocol_version: VarInt(sess.protocol_version),
                                        server_address: b_addr.ip().to_string(),
                                        server_port: b_addr.port(),
                                        next_state: ConnectionState::Login,
                                    };
                                    let ls = LoginStart {
                                        username: sess.username.clone(),
                                        player_uuid: uuid,
                                    };
                                    let mut init_out = BytesMut::new();
                                    if encode_packet(&hs, &mut init_out).is_err()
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
                                        let Ok(Some(pkt)) = read_next_frame_with_compression(
                                            &mut new_stream,
                                            &mut b_buf,
                                            live_cfg.max_packet_size,
                                            b_comp,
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
                                HoldResult::ClientClosed | HoldResult::Timeout => break,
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

/// Completes the Login phase with a new backend on behalf of a client that is
/// already in `Configuration` state (after [`begin_server_switch`]).
///
/// Consumes the backend's `LoginSuccess`, sends `LoginAcknowledged` to the backend,
/// and returns the backend's negotiated compression state plus any buffered Configuration bytes
/// without leaking `Login`-state packets to the `Configuration`-state client.
async fn complete_backend_login_for_switch(
    backend: &mut TcpStream,
    peer_addr: SocketAddr,
    identity: &PlayerIdentity,
    cfg: &ProxyConfig,
) -> Option<(Option<CompressionConfig>, BytesMut)> {
    let mut backend_buf = BytesMut::with_capacity(2048);
    let mut backend_compression: Option<CompressionConfig> = None;
    let deadline = tokio::time::Instant::now() + cfg.handshake_timeout;

    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let frame = timeout(
            remaining,
            read_next_frame_with_compression(
                backend,
                &mut backend_buf,
                cfg.max_packet_size,
                backend_compression,
            ),
        )
        .await
        .ok()?
        .ok()??;

        match frame.id {
            LoginPluginRequest::ID => {
                let Ok(req) = frame.decode_as::<LoginPluginRequest>() else {
                    return None;
                };
                let (successful, data) = if cfg.forwarding_mode == ForwardingMode::Modern
                    && req.channel == VELOCITY_FORWARDING_CHANNEL
                {
                    let data = ForwardingData {
                        address: peer_addr.ip().to_string(),
                        uuid: identity.uuid,
                        username: identity.username.clone(),
                        properties: identity.properties.clone(),
                    };
                    let Ok(signed) = encode_velocity_forwarding(&data, &cfg.forwarding_secret)
                    else {
                        return None;
                    };
                    (true, signed)
                } else {
                    (false, Vec::new())
                };
                let resp = LoginPluginResponse {
                    message_id: req.message_id,
                    successful,
                    data,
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
            }
            SetCompression::ID => {
                let Ok(pkt) = frame.decode_as::<SetCompression>() else {
                    return None;
                };
                if pkt.threshold.0 >= 0 {
                    backend_compression = Some(compression_config(
                        pkt.threshold.0 as usize,
                        cfg.max_packet_size,
                    ));
                }
            }
            LoginSuccess::ID => {
                let mut out = BytesMut::new();
                if encode_packet_with_compression(
                    &LoginAcknowledged,
                    &mut out,
                    backend_compression.map(|c| c.threshold),
                )
                .is_err()
                    || super::write_all_deadline(backend, &out).await.is_err()
                {
                    return None;
                }
                return Some((backend_compression, backend_buf));
            }
            LoginDisconnect::ID => return None,
            EncryptionRequest::ID => {
                warn!(
                    %peer_addr,
                    player = %identity.username,
                    "backend server sent EncryptionRequest; backend servers behind RadProxy must have online-mode=false"
                );
                return None;
            }
            _ => {}
        }
    }
}

/// Transitions an active `Play` client back to `Configuration` state using
/// [`StartConfiguration`] so `RadProxy` can connect them to a new backend server.
#[allow(dead_code)]
pub async fn begin_server_switch(
    client: &mut EncryptedStream,
    client_buf: &mut BytesMut,
    compression: Option<CompressionConfig>,
    config: &ProxyConfig,
) -> Result<()> {
    let mut out = BytesMut::new();
    encode_packet_with_compression(
        &StartConfiguration,
        &mut out,
        compression.map(|c| c.threshold),
    )?;
    super::write_all_deadline(client, &out).await?;

    // Wait for client's Play `ConfigurationAcknowledged` (`0x10` in 777), ignoring any
    // in-flight Play packets sent by the client before it processed `StartConfiguration`.
    let deadline = tokio::time::Instant::now() + config.handshake_timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(Error::InvalidString("server switch timed out".into()));
        }
        let frame = timeout(
            remaining,
            read_next_frame_with_compression(
                client,
                client_buf,
                config.max_packet_size,
                compression,
            ),
        )
        .await
        .map_err(|_| Error::InvalidString("server switch timed out".into()))??
        .ok_or(Error::UnexpectedEof { needed: 1 })?;

        if frame.id == ConfigurationAcknowledged::ID {
            return Ok(());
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
                    .check_with(addr, async move {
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
            assert!(result.unwrap());
        }
        assert!(!probes.check_with(addr, async { false }).await);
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
