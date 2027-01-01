//! BungeeCord channel dispatch for the Play relay loop.

use super::*;

#[allow(clippy::too_many_arguments)]
pub(in crate::proxy) async fn dispatch_bungee_request(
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
    protocol_version: i32,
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

pub(super) async fn send_transfer_for_state(
    client: &mut EncryptedStream,
    state: WireState,
    compression: Option<CompressionConfig>,
    host: &str,
    port: u16,
    protocol_version: i32,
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
        WireState::Play => {
            let pkt = rad_core::packet::play::PlayTransfer {
                host: host.to_owned(),
                port: VarInt(i32::from(port)),
            };
            let mut body = BytesMut::new();
            match pkt.encode_body(&mut body) {
                Ok(()) => encode_frame_with_compression_level(
                    super::PlayClientboundIds::for_protocol(protocol_version).play_transfer,
                    &body,
                    &mut out,
                    compression.map(|c| c.threshold),
                    None,
                ),
                Err(e) => Err(e),
            }
        }
        _ => return,
    };
    if res.is_ok() {
        let _ = super::write_all_deadline(client, &out).await;
    }
}

pub(in crate::proxy) async fn send_bungee_reply(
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
