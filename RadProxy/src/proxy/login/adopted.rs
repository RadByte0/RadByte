//! `WireState` tracking helpers and resumption of hot-upgrade
//! adopted sessions.

use super::super::*;
use super::*;

/// Current Minecraft protocol wire state for a connection half (`Login` -> `Configuration` -> `Play`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WireState {
    Login,
    Configuration,
    Play,
}

pub(crate) fn wire_state_code(state: WireState) -> u8 {
    match state {
        WireState::Login => 0,
        WireState::Configuration => 1,
        WireState::Play => 2,
    }
}

pub(crate) fn wire_state_from_code(code: u8) -> WireState {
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
                sess.protocol_version,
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
                        sess.protocol_version,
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
                                sess.protocol_version,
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
                                    let mut pending_b_comp: Option<CompressionConfig> = None;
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
                                            let comp = (sc.threshold.0 >= 0).then_some(
                                                CompressionConfig {
                                                    threshold: sc.threshold.0 as usize,
                                                    max_uncompressed_size: live_cfg.max_packet_size,
                                                },
                                            );
                                            if matches!(sess.protocol_version, 778 | 779) {
                                                pending_b_comp = comp;
                                            } else {
                                                b_comp = comp;
                                            }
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
                                            let ack_comp =
                                                if matches!(sess.protocol_version, 778 | 779) {
                                                    None
                                                } else {
                                                    b_comp
                                                };
                                            if encode_packet_with_compression(
                                                &LoginAcknowledged,
                                                &mut ack_out,
                                                ack_comp.map(|c| c.threshold),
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
                                                if matches!(sess.protocol_version, 778 | 779) {
                                                    b_comp = pending_b_comp;
                                                }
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
                                        sess.protocol_version,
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
