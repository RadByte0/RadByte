//! Backendbound (backend->client) pump for the Play relay loop.

use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) async fn process_backend_buf(
    client: &mut EncryptedStream,
    backend: &mut TcpStream,
    client_buf: &mut BytesMut,
    backend_buf: &mut BytesMut,
    out: &mut BytesMut,
    backend_state: &mut WireState,
    client_state: WireState,
    // Set when a Configuration frame was left in `backend_buf` because the
    // client has not acknowledged `StartConfiguration` yet.
    deferred: &mut bool,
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
    let cb_ids = PlayClientboundIds::for_protocol(protocol_version);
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
        ) || backend_buf.len().saturating_sub(consumed) > cfg.max_packet_size.saturating_add(3)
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
        // A Configuration frame must not reach a client that has not yet
        // acknowledged its way into Configuration: the client still decodes
        // Play (or Login) packet ids, so e.g. a Configuration keep-alive
        // (0x04, i64) is read as `block_changed_ack` (0x04, VarInt) --
        // "found 7 bytes extra". Stop here and let the caller resume once
        // the client's ack was processed.
        if should_defer_backend_frame(client_state, *backend_state, legacy_protocol) {
            warn!(
                %username,
                client_state = ?client_state,
                "deferring backend Configuration frame(s) until the client acknowledges the switch"
            );
            *deferred = true;
            break;
        }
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
                    if id == cb_ids.custom_payload {
                        BACKEND_PEEK_PREFIX
                    } else if id == cb_ids.keep_alive {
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
            if *backend_state == WireState::Play && peek_id == cb_ids.play_login {
                saw_play_login = true;
                if matches!(protocol_version, 777..=779) && !*commands_sent {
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
                    encode_declare_commands_frame(
                        &build_proxy_declare_commands(live_is_admin),
                        out,
                        client_compression.map(|c| c.threshold),
                        (cfg.compression_level >= 0).then_some(cfg.compression_level as u32),
                        protocol_version,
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
                && peek_id == cb_ids.custom_payload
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
                && peek_id == cb_ids.keep_alive
                && matches!(protocol_version, 777..=779)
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
                || ((peek_id == cb_ids.play_disconnect || peek_id == ConfigurationDisconnect::ID)
                    && cfg.try_servers.is_empty()
                    && !cfg.seamless_restart)
                || (peek_id == cb_ids.keep_alive && !matches!(protocol_version, 777..=779));
            // Transcript/UI observation needs the decoded payload for
            // Configuration packets (recorder active) and tracked Play
            // UI packets; those bypass the raw-forward shortcut.
            let needs_observe_decode = (*backend_state == WireState::Configuration
                && recorder.is_some())
                || ui_tracker.observes_packet(peek_id);
            if !needs_observe_decode
                && (dynamically_uninspected
                    || ![
                        cb_ids.start_configuration,
                        FinishConfiguration::ID,
                        ConfigClientboundPluginMessage::ID,
                        cb_ids.synchronize_player_position,
                        cb_ids.declare_commands,
                        cb_ids.custom_payload,
                        cb_ids.play_disconnect,
                        ConfigurationDisconnect::ID,
                        cb_ids.keep_alive,
                        cb_ids.play_login,
                    ]
                    .contains(&peek_id))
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
            if *backend_state == WireState::Play && pkt.id == cb_ids.start_configuration {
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
                && pkt.id == cb_ids.synchronize_player_position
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
                && pkt.id == cb_ids.keep_alive
                && matches!(protocol_version, 777..=779)
                && let Ok(ka) = KeepAliveClientbound::decode_body(&mut &pkt.payload[..])
            {
                *last_keepalive = Some((ka.id, tokio::time::Instant::now()));
            }

            if *backend_state == WireState::Play && pkt.id == cb_ids.declare_commands {
                *commands_sent = true;
                // Live admin state (reload may have granted/revoked
                // mid-session); computed only for relevant packets.
                let live_is_admin = state
                    .current_config()
                    .admins
                    .contains(&username.to_ascii_lowercase());

                // 26.4+ trees contain rich argument parsers the lossy struct
                // codec cannot round-trip: merge byte-faithfully so backend
                // nodes keep their exact parser properties. On any refusal
                // the original frame is forwarded verbatim below.
                let rewritten_body: Option<Vec<u8>> = if matches!(protocol_version, 778 | 779) {
                    merge_declare_commands_faithful(&pkt.payload, live_is_admin, protocol_version)
                } else if let Ok(backend_cmds) = DeclareCommands::decode_body(&mut &pkt.payload[..])
                {
                    let merged = merge_declare_commands(backend_cmds, live_is_admin);
                    let mut body = BytesMut::new();
                    merged
                        .encode_body_for_protocol(&mut body, protocol_version)
                        .ok()
                        .map(|()| body.to_vec())
                } else {
                    None
                };

                if let Some(new_body) = rewritten_body {
                    // Merged replacement breaks the segment (see brand).
                    if !dirty {
                        out.extend_from_slice(&backend_buf[seg_start..consumed]);
                        dirty = true;
                    }
                    if encode_frame_with_compression_level(
                        cb_ids.declare_commands,
                        &new_body,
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
            let plugin_channel =
                if *backend_state == WireState::Play && pkt.id == cb_ids.custom_payload {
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
                    protocol_version,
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
                    if *backend_state == WireState::Play && pkt.id == cb_ids.play_disconnect {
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
        if matches!(protocol_version, 777..=779)
            && *backend_state == WireState::Play
            && pkt.id == cb_ids.play_login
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
                encode_declare_commands_frame(
                    &build_proxy_declare_commands(live_is_admin),
                    out,
                    client_compression.map(|c| c.threshold),
                    (cfg.compression_level >= 0).then_some(cfg.compression_level as u32),
                    protocol_version,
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
    ) || backend_buf.len().saturating_sub(consumed) > cfg.max_packet_size.saturating_add(3)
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
        && send_system_chat(client, client_compression, protocol_version, msg)
            .await
            .is_err()
    {
        return Err(ProxyExit::Closed);
    }

    Ok(())
}

/// Whether a backend frame must be held because the backend is already in
/// Configuration while the client has not acknowledged its way there yet
/// (backend-initiated `StartConfiguration`, or a Login/Configuration
/// mismatch on adopted/pipelined session entry). Forwarding in that window
/// makes the client decode Configuration ids with its Play/Login registry.
fn should_defer_backend_frame(client: WireState, backend: WireState, legacy: bool) -> bool {
    !legacy && backend == WireState::Configuration && client != WireState::Configuration
}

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

#[cfg(test)]
mod defer_tests {
    use super::*;

    #[test]
    fn defers_configuration_frames_until_client_acknowledges() {
        // Backend-initiated reconfiguration: client still in Play.
        assert!(should_defer_backend_frame(
            WireState::Play,
            WireState::Configuration,
            false
        ));
        // Adopted/pipelined entry mismatch: client still in Login.
        assert!(should_defer_backend_frame(
            WireState::Login,
            WireState::Configuration,
            false
        ));
        // Client acknowledged into Configuration: forward.
        assert!(!should_defer_backend_frame(
            WireState::Configuration,
            WireState::Configuration,
            false
        ));
        // Backend still in Play/Login: nothing to defer.
        assert!(!should_defer_backend_frame(
            WireState::Play,
            WireState::Play,
            false
        ));
        assert!(!should_defer_backend_frame(
            WireState::Login,
            WireState::Login,
            false
        ));
        // Legacy protocols have no Configuration phase.
        assert!(!should_defer_backend_frame(
            WireState::Play,
            WireState::Configuration,
            true
        ));
    }
}
