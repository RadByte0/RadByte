//! Silent Configuration Replay: reconnect a held player to a restarted
//! backend without ever sending `StartConfiguration`, by replaying the
//! recorded client replies from the previous Configuration exchange and
//! verifying the new backend's deterministic configuration hash matches
//! the transcript byte-for-byte. Any mismatch, unknown challenge, or
//! backend error falls back to the accelerated fast-reconfigure path —
//! the player is never kicked for a silent-replay failure.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::time::Duration;

use bytes::{Buf, BytesMut};
use rad_core::codec::{
    CompressionConfig, encode_frame_with_compression, encode_frame_with_compression_level,
    encode_packet_with_compression,
};
use rad_core::packet::Packet as _;
use rad_core::packet::configuration::AcknowledgeFinishConfiguration;
use rad_core::packet::handshake::Handshake;
use rad_core::packet::play::KeepAliveClientbound;
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::time::{Instant, interval, timeout};
use tracing::debug;

use crate::config::ProxyConfig;
use crate::net::stream::EncryptedStream;

use super::super::play::{FramePeek, peek_frame_status};
use super::super::{PlayerIdentity, read_next_frame_with_compression, write_all_deadline};
use super::fast_reconfig::{begin_backend_login, complete_backend_login_for_switch};
use super::protocol_ids::ProtocolReconnectIds;
use super::transcript::ConfigTranscript;
use super::ui_tracker::PlayUiTracker;

/// Why a silent replay gave up and fast-reconfigure should take over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SilentFallbackReason {
    /// Deterministic configuration (registries, packs, plugin payloads)
    /// differs from the recorded transcript.
    HashMismatch,
    /// The backend issued a challenge with no recorded reply (cookie,
    /// known-packs, resource-pack UUID).
    UnknownChallenge,
    /// Connect/login/write failure or deadline expiry.
    BackendError,
}

/// Outcome of [`try_silent_reconnect`].
pub enum SilentReconnectResult {
    /// Backend is in `Play` (finish acknowledged); the client never left
    /// `Play`, so `Login (Play)` flows straight through the play loop.
    ReadyForPlay {
        backend: TcpStream,
        backend_compression: Option<CompressionConfig>,
        backend_buf: BytesMut,
    },
    Fallback(SilentFallbackReason),
    ClientClosed,
}

/// Reads the VarInt-length string prefix of a serverbound payload.
fn read_string_prefix(payload: &[u8]) -> Option<String> {
    let mut buf = payload;
    rad_core::types::read_string(&mut buf, 32_767).ok()
}

/// Writes one raw `(packet_id, payload)` frame honouring compression.
async fn write_raw_frame(
    backend: &mut TcpStream,
    id: i32,
    payload: &[u8],
    compression: Option<CompressionConfig>,
) -> bool {
    let mut out = BytesMut::with_capacity(payload.len() + 8);
    if encode_frame_with_compression(id, payload, &mut out, compression.map(|c| c.threshold))
        .is_err()
    {
        return false;
    }
    write_all_deadline(backend, &out).await.is_ok()
}

/// Attempts a silent (no `StartConfiguration`) reconnect to a restarted
/// backend at `backend_addr`, replaying `transcript` replies.
///
/// `backend_stream`, when present, is a bare TCP connection (the hold
/// probe); otherwise a new connection is opened. See the module docs
/// for the fallback contract.
#[allow(clippy::too_many_arguments)]
pub async fn try_silent_reconnect(
    client: &mut EncryptedStream,
    client_buf: &mut BytesMut,
    client_compression: Option<CompressionConfig>,
    backend_stream: Option<TcpStream>,
    backend_addr: SocketAddr,
    handshake: &Handshake,
    peer_addr: SocketAddr,
    identity: &PlayerIdentity,
    cfg: &ProxyConfig,
    legacy_protocol: bool,
    protocol: i32,
    transcript: &ConfigTranscript,
    ui_tracker: &mut PlayUiTracker,
) -> SilentReconnectResult {
    let Some(ids) = ProtocolReconnectIds::for_version(protocol) else {
        return SilentReconnectResult::Fallback(SilentFallbackReason::UnknownChallenge);
    };

    // 1. Backend login (Handshake + LoginStart + switch login completion).
    let mut backend = match backend_stream {
        Some(stream) => stream,
        None => {
            let connect_timeout = cfg.connect_timeout.max(Duration::from_millis(1));
            match timeout(connect_timeout, TcpStream::connect(backend_addr)).await {
                Ok(Ok(stream)) => stream,
                _ => return SilentReconnectResult::Fallback(SilentFallbackReason::BackendError),
            }
        }
    };
    let _ = backend.set_nodelay(true);
    if begin_backend_login(
        &mut backend,
        handshake,
        peer_addr,
        identity,
        cfg,
        legacy_protocol,
    )
    .await
    .is_err()
    {
        return SilentReconnectResult::Fallback(SilentFallbackReason::BackendError);
    }
    let Some((backend_compression, mut backend_buf)) =
        complete_backend_login_for_switch(&mut backend, peer_addr, identity, cfg, protocol).await
    else {
        return SilentReconnectResult::Fallback(SilentFallbackReason::BackendError);
    };

    // 2. Replay the recorded Client Information / brand before the
    //    backend's first Configuration packet is processed.
    {
        let mut replay = BytesMut::with_capacity(512);
        let mut replay_failed = false;
        for (id, payload) in [
            (ids.sb_client_info, transcript.client_info.as_deref()),
            (ids.sb_plugin_message, transcript.client_brand.as_deref()),
        ] {
            if let Some(payload) = payload
                && encode_frame_with_compression(
                    id,
                    payload,
                    &mut replay,
                    backend_compression.map(|c| c.threshold),
                )
                .is_err()
            {
                replay_failed = true;
            }
        }
        if replay_failed
            || (!replay.is_empty() && write_all_deadline(&mut backend, &replay).await.is_err())
        {
            return SilentReconnectResult::Fallback(SilentFallbackReason::BackendError);
        }
    }

    // 3. Replay pump until FinishConfiguration.
    let mut hasher = Sha256::new();
    let deadline = Instant::now() + cfg.handshake_timeout;
    let mut keepalive_tick = interval(Duration::from_secs(5));
    keepalive_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut ka_id: i64 = 0;
    let mut used_custom: HashSet<usize> = HashSet::new();
    let expected_hash = transcript.server_config_hash;

    let finish_outcome: Result<(), SilentReconnectResult> = 'pump: loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break 'pump Err(SilentReconnectResult::Fallback(
                SilentFallbackReason::BackendError,
            ));
        }
        tokio::select! {
            frame_res = timeout(
                remaining,
                read_next_frame_with_compression(
                    &mut backend,
                    &mut backend_buf,
                    cfg.max_packet_size,
                    backend_compression,
                ),
            ) => {
                let frame = match frame_res {
                    Ok(Ok(Some(frame))) => frame,
                    _ => break 'pump Err(SilentReconnectResult::Fallback(
                        SilentFallbackReason::BackendError,
                    )),
                };
                let id = frame.id;
                if id == ids.cb_disconnect || id == ids.cb_transfer {
                    break 'pump Err(SilentReconnectResult::Fallback(
                        SilentFallbackReason::BackendError,
                    ));
                }
                if id == ids.cb_finish_config {
                    break 'pump Ok(());
                } else if id == ids.cb_keep_alive {
                    if !write_raw_frame(&mut backend, ids.sb_keep_alive, &frame.payload, backend_compression).await {
                        break 'pump Err(SilentReconnectResult::Fallback(
                            SilentFallbackReason::BackendError,
                        ));
                    }
                } else if id == ids.cb_ping {
                    if !write_raw_frame(&mut backend, ids.sb_pong, &frame.payload, backend_compression).await {
                        break 'pump Err(SilentReconnectResult::Fallback(
                            SilentFallbackReason::BackendError,
                        ));
                    }
                } else if id == ids.cb_known_packs {
                    match transcript.known_packs_reply.as_deref() {
                        Some(payload) => {
                            if !write_raw_frame(&mut backend, ids.sb_known_packs, payload, backend_compression).await {
                                break 'pump Err(SilentReconnectResult::Fallback(
                                    SilentFallbackReason::BackendError,
                                ));
                            }
                        }
                        None => break 'pump Err(SilentReconnectResult::Fallback(
                            SilentFallbackReason::UnknownChallenge,
                        )),
                    }
                } else if id == ids.cb_cookie_request {
                    let key = read_string_prefix(&frame.payload);
                    let reply = key.as_deref().and_then(|key| {
                        transcript
                            .cookie_replies
                            .iter()
                            .find(|(stored, _)| stored.as_ref() == key)
                            .map(|(_, payload)| payload.as_ref())
                    });
                    match reply {
                        Some(payload) => {
                            if !write_raw_frame(&mut backend, ids.sb_cookie_response, payload, backend_compression).await {
                                break 'pump Err(SilentReconnectResult::Fallback(
                                    SilentFallbackReason::BackendError,
                                ));
                            }
                        }
                        None => break 'pump Err(SilentReconnectResult::Fallback(
                            SilentFallbackReason::UnknownChallenge,
                        )),
                    }
                } else if ids.is_deterministic_config_packet(id) {
                    hasher.update(id.to_be_bytes());
                    hasher.update(u32::try_from(frame.payload.len()).unwrap_or(u32::MAX).to_be_bytes());
                    hasher.update(&frame.payload);
                    if id == ids.cb_add_resource_pack {
                        let uuid: Option<[u8; 16]> = (frame.payload.len() >= 16).then(|| {
                            let mut uuid = [0u8; 16];
                            uuid.copy_from_slice(&frame.payload[..16]);
                            uuid
                        });
                        let replies = uuid.and_then(|uuid| {
                            transcript
                                .resource_pack_replies
                                .iter()
                                .find(|(stored, _)| *stored == uuid)
                                .map(|(_, payloads)| payloads)
                        });
                        match replies {
                            Some(payloads) => {
                                for payload in payloads {
                                    if !write_raw_frame(&mut backend, ids.sb_resource_pack_response, payload, backend_compression).await {
                                        break 'pump Err(SilentReconnectResult::Fallback(
                                            SilentFallbackReason::BackendError,
                                        ));
                                    }
                                }
                            }
                            None => break 'pump Err(SilentReconnectResult::Fallback(
                                SilentFallbackReason::HashMismatch,
                            )),
                        }
                    } else if id == ids.cb_plugin_message
                        && let Some(channel) = read_string_prefix(&frame.payload)
                        && let Some(idx) = transcript
                            .custom_payload_replies
                            .iter()
                            .enumerate()
                            .find(|(idx, (stored, _))| {
                                stored.as_ref() == channel.as_str() && !used_custom.contains(idx)
                            })
                            .map(|(idx, _)| idx)
                    {
                        used_custom.insert(idx);
                        let payload: &[u8] = &transcript.custom_payload_replies[idx].1;
                        if !write_raw_frame(&mut backend, ids.sb_plugin_message, payload, backend_compression).await {
                            break 'pump Err(SilentReconnectResult::Fallback(
                                SilentFallbackReason::BackendError,
                            ));
                        }
                        // No recorded reply: the hash comparison decides
                        // (a backend awaiting a reply hits the deadline
                        // and falls back with BackendError).
                    }
                }
                // Non-deterministic, non-challenge packets are dropped.
            },
            res = client.read_buf(client_buf) => {
                match res {
                    Ok(0) | Err(_) => break 'pump Err(SilentReconnectResult::ClientClosed),
                    Ok(_) => {
                        // Drain complete Play frames (discarded): the
                        // client stays in Play throughout the replay.
                        let mut consumed = 0usize;
                        while let FramePeek::Ready(rel_end) =
                            peek_frame_status(&client_buf[consumed..], cfg.max_packet_size)
                        {
                            consumed += rel_end;
                        }
                        client_buf.advance(consumed);
                        if matches!(
                            peek_frame_status(client_buf, cfg.max_packet_size),
                            FramePeek::Invalid
                        ) || client_buf.len() > cfg.max_packet_size.saturating_add(3)
                        {
                            break 'pump Err(SilentReconnectResult::ClientClosed);
                        }
                    }
                }
            },
            _ = keepalive_tick.tick() => {
                ka_id = ka_id.wrapping_add(1);
                let ka = KeepAliveClientbound { id: ka_id };
                let mut ka_body = BytesMut::new();
                let mut out = BytesMut::new();
                let ka_encoded = ka.encode_body(&mut ka_body).and_then(|()| {
                    encode_frame_with_compression_level(
                        super::super::play::PlayClientboundIds::for_protocol(protocol)
                            .keep_alive,
                        &ka_body,
                        &mut out,
                        client_compression.map(|c| c.threshold),
                        None,
                    )
                });
                if ka_encoded.is_err()
                    || write_all_deadline(client, &out).await.is_err()
                {
                    break 'pump Err(SilentReconnectResult::ClientClosed);
                }
            },
        }
    };

    if let Err(outcome) = finish_outcome {
        return outcome;
    }

    // 4. Hash verification, then acknowledge and clean up stale UI.
    let mut new_hash = [0u8; 32];
    new_hash.copy_from_slice(&hasher.finalize());
    if new_hash != expected_hash {
        debug!("silent reconnect: configuration hash mismatch; falling back to fast_reconfigure");
        return SilentReconnectResult::Fallback(SilentFallbackReason::HashMismatch);
    }

    let mut ack = BytesMut::new();
    if encode_packet_with_compression(
        &AcknowledgeFinishConfiguration,
        &mut ack,
        backend_compression.map(|c| c.threshold),
    )
    .is_err()
        || write_all_deadline(&mut backend, &ack).await.is_err()
    {
        return SilentReconnectResult::Fallback(SilentFallbackReason::BackendError);
    }

    let mut cleanup_out = BytesMut::new();
    if ui_tracker
        .emit_cleanup_packets(&mut cleanup_out, client_compression.map(|c| c.threshold))
        .is_err()
    {
        debug!("silent reconnect: UI cleanup emission failed; continuing without it");
        cleanup_out.clear();
    }
    if !cleanup_out.is_empty() && write_all_deadline(client, &cleanup_out).await.is_err() {
        return SilentReconnectResult::ClientClosed;
    }

    SilentReconnectResult::ReadyForPlay {
        backend,
        backend_compression,
        backend_buf,
    }
}
