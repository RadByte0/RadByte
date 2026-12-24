//! Clientbound (client->backend) pump for the Play relay loop.

use super::*;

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

/// Serverbound Configuration packet IDs a vanilla 26.3 client may
/// send (`0x00` client information … `0x09` accept code of conduct;
/// `0x01` cookie response, `0x02` plugin message, `0x03` finish-config
/// ack, `0x04` keep alive, `0x05` pong, `0x06` resource-pack response,
/// `0x07` known packs, `0x08` custom click action). Any other ID while
/// the connection is in Configuration is a Play-state (or mod-invented)
/// frame: forwarding it makes the backend fail with
/// `DecoderException: Received unknown packet id N` (seen in
/// production with Play `custom_payload` = 22 during a long
/// resource-pack reload), so such frames are dropped and logged once
/// per session instead.
fn is_known_configuration_serverbound(id: i32) -> bool {
    (0..=9).contains(&id)
}

/// Whether a serverbound frame is impossible for the backend's current wire
/// state. While the backend is in Configuration the only Play-state frame a
/// client may still send is the `ConfigurationAcknowledged` ack: everything
/// else was sent before the client processed `StartConfiguration` and would
/// make the backend fail with `DecoderException: Received unknown packet id
/// N`.
fn is_invalid_for_backend_state(client: WireState, backend: WireState, id: i32) -> bool {
    (client == WireState::Configuration && !is_known_configuration_serverbound(id))
        || (backend == WireState::Configuration
            && client == WireState::Play
            && id != ConfigurationAcknowledged::ID)
        // Adopted/pipelined entry mismatch: the backend is already in
        // Configuration while the client still owes its Login ack. Only
        // that ack may cross; anything else (e.g. a Play custom_payload
        // queued by a mod) is unknown to the Configuration registry.
        || (backend == WireState::Configuration
            && client == WireState::Login
            && id != LoginAcknowledged::ID)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn process_client_buf(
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
    // Logs the first invalid-in-Configuration frame only (see
    // `is_known_configuration_serverbound`); further drops stay silent.
    let mut dropped_unexpected_config = false;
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
        ) || client_buf.len().saturating_sub(consumed) > cfg.max_packet_size.saturating_add(3)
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
            if is_invalid_for_backend_state(*client_state, *backend_state, peek_id) {
                if !dropped_unexpected_config {
                    dropped_unexpected_config = true;
                    warn!(
                        %username,
                        packet_id = peek_id,
                        "dropping serverbound packet that is invalid in Configuration state"
                    );
                }
                if !dirty {
                    out.extend_from_slice(&client_buf[seg_start..consumed]);
                    dirty = true;
                }
                consumed = frame_end;
                continue;
            }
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

        if is_invalid_for_backend_state(*client_state, *backend_state, pkt.id) {
            if !dropped_unexpected_config {
                dropped_unexpected_config = true;
                warn!(
                    %username,
                    packet_id = pkt.id,
                    "dropping serverbound packet that is invalid in Configuration state"
                );
            }
            if !dirty {
                out.extend_from_slice(&client_buf[seg_start..consumed]);
                dirty = true;
            }
            consumed = frame_end;
            continue;
        }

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
    ) || client_buf.len().saturating_sub(consumed) > cfg.max_packet_size.saturating_add(3)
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

#[cfg(test)]
mod keepalive_rtt_tests {
    use rad_core::packet::Packet as _;

    use super::take_keepalive_rtt;

    #[test]
    fn configuration_serverbound_set_is_vanilla_0_to_9() {
        for id in 0..=9 {
            assert!(super::is_known_configuration_serverbound(id), "{id}");
        }
        // Play-state custom_payload (22) and anything past the vanilla
        // Configuration set must be rejected.
        assert!(!super::is_known_configuration_serverbound(22));
        assert!(!super::is_known_configuration_serverbound(10));
        assert!(!super::is_known_configuration_serverbound(-1));
    }

    #[test]
    fn invalid_for_backend_state_covers_switch_windows() {
        use super::WireState;
        // Backend-initiated switch: client still in Play, backend in
        // Configuration -- only the ack may cross.
        assert!(super::is_invalid_for_backend_state(
            WireState::Play,
            WireState::Configuration,
            22
        ));
        assert!(!super::is_invalid_for_backend_state(
            WireState::Play,
            WireState::Configuration,
            super::ConfigurationAcknowledged::ID
        ));
        // Client in Configuration: Play IDs dropped, vanilla set passes.
        assert!(super::is_invalid_for_backend_state(
            WireState::Configuration,
            WireState::Configuration,
            22
        ));
        assert!(!super::is_invalid_for_backend_state(
            WireState::Configuration,
            WireState::Configuration,
            7
        ));
        // Adopted/pipelined mismatch: backend in Configuration, client
        // still owes Login ack -- only that ack may cross.
        assert!(super::is_invalid_for_backend_state(
            WireState::Login,
            WireState::Configuration,
            22
        ));
        assert!(!super::is_invalid_for_backend_state(
            WireState::Login,
            WireState::Configuration,
            super::LoginAcknowledged::ID
        ));
        // Both sides in Play/Login: nothing is invalid.
        assert!(!super::is_invalid_for_backend_state(
            WireState::Play,
            WireState::Play,
            22
        ));
        assert!(!super::is_invalid_for_backend_state(
            WireState::Login,
            WireState::Login,
            super::LoginAcknowledged::ID
        ));
    }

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
