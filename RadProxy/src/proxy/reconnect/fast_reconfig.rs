//! Accelerated `StartConfiguration` reconnect: the client's
//! `ConfigurationAcknowledged` wait and the backend's
//! `Handshake -> Login` exchange run concurrently (`tokio::try_join!`)
//! instead of sequentially, so a reconnect costs roughly the slower of
//! the two round-trips rather than their sum.

use std::net::SocketAddr;

use bytes::BytesMut;
use rad_core::codec::{
    CompressionConfig, decode_raw_frame_slice, encode_frame_with_compression,
    encode_frame_with_compression_level, encode_packet, encode_packet_with_compression,
};
use rad_core::error::{Error, Result};
use rad_core::packet::Packet as _;
use rad_core::packet::handshake::Handshake;
use rad_core::packet::login::{
    EncryptionRequest, LoginAcknowledged, LoginDisconnect, LoginPluginRequest, LoginPluginResponse,
    LoginStart, LoginSuccess, SetCompression,
};
use rad_core::packet::play::{ConfigurationAcknowledged, StartConfiguration};
use rad_core::security::forwarding::{
    ForwardingData, VELOCITY_FORWARDING_CHANNEL, encode_velocity_forwarding,
};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tracing::warn;

use crate::config::{ForwardingMode, ProxyConfig};
use crate::net::stream::EncryptedStream;

use super::super::login::compression_config;
use super::super::play::{FramePeek, peek_frame_status};
use super::super::{PlayerIdentity, read_next_frame_with_compression};

/// Completes the Login phase with a new backend on behalf of a client that is
/// already in `Configuration` state (after [`begin_server_switch`]).
///
/// Consumes the backend's `LoginSuccess`, sends `LoginAcknowledged` to the backend,
/// and returns the backend's negotiated compression state plus any buffered Configuration bytes
/// without leaking `Login`-state packets to the `Configuration`-state client.
pub(crate) async fn complete_backend_login_for_switch(
    backend: &mut TcpStream,
    peer_addr: SocketAddr,
    identity: &PlayerIdentity,
    cfg: &ProxyConfig,
    protocol_version: i32,
) -> Option<(Option<CompressionConfig>, BytesMut)> {
    let is_264 = matches!(protocol_version, 778 | 779);
    let mut backend_buf = BytesMut::with_capacity(2048);
    let mut backend_compression: Option<CompressionConfig> = None;
    let mut pending_backend_compression: Option<CompressionConfig> = None;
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
                    || super::super::write_all_deadline(backend, &out)
                        .await
                        .is_err()
                {
                    return None;
                }
            }
            SetCompression::ID => {
                let Ok(pkt) = frame.decode_as::<SetCompression>() else {
                    return None;
                };
                if pkt.threshold.0 >= 0 {
                    let comp = Some(compression_config(
                        pkt.threshold.0 as usize,
                        cfg.max_packet_size,
                    ));
                    if is_264 {
                        // 26.4+: compression starts only after our
                        // acknowledgement, so LoginFinished still arrives
                        // uncompressed. Hold it in pending.
                        pending_backend_compression = comp;
                    } else {
                        backend_compression = comp;
                    }
                }
            }
            LoginSuccess::ID => {
                let mut out = BytesMut::new();
                // 26.4+: the acknowledgement itself is uncompressed; the
                // pending compression activates right after it.
                let ack_compression = if is_264 { None } else { backend_compression };
                if encode_packet_with_compression(
                    &LoginAcknowledged,
                    &mut out,
                    ack_compression.map(|c| c.threshold),
                )
                .is_err()
                    || super::super::write_all_deadline(backend, &out)
                        .await
                        .is_err()
                {
                    return None;
                }
                return Some((
                    if is_264 {
                        pending_backend_compression
                    } else {
                        backend_compression
                    },
                    backend_buf,
                ));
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

/// Drops complete frames already buffered past the client's
/// `ConfigurationAcknowledged` whose IDs cannot be Configuration
/// serverbound (vanilla `0x00..=0x09`): Play-state traffic queued by mods
/// before the client processed `StartConfiguration`. Valid frames and a
/// trailing partial frame stay buffered for the play-loop entry. Returns
/// the dropped packet IDs.
fn filter_leftover_configuration_frames(
    buf: &mut BytesMut,
    compression: Option<CompressionConfig>,
    max_packet_size: usize,
) -> Vec<i32> {
    let mut kept = BytesMut::new();
    let mut dropped = Vec::new();
    let mut consumed = 0usize;
    while let FramePeek::Ready(rel_end) = peek_frame_status(&buf[consumed..], max_packet_size) {
        let frame_end = consumed + rel_end;
        let Ok(pkt) =
            decode_raw_frame_slice(&buf[consumed..frame_end], max_packet_size, compression)
        else {
            break;
        };
        if (0..=9).contains(&pkt.id) {
            kept.extend_from_slice(&buf[consumed..frame_end]);
        } else {
            dropped.push(pkt.id);
        }
        consumed = frame_end;
    }
    if consumed > 0 {
        kept.extend_from_slice(&buf[consumed..]);
        buf.clear();
        buf.extend_from_slice(&kept);
    }
    dropped
}

/// Transitions an active `Play` client back to `Configuration` state using
/// [`StartConfiguration`] so `RadProxy` can connect them to a new backend server.
pub(crate) async fn begin_server_switch(
    client: &mut EncryptedStream,
    client_buf: &mut BytesMut,
    compression: Option<CompressionConfig>,
    config: &ProxyConfig,
    protocol_version: i32,
) -> Result<()> {
    let mut body = BytesMut::new();
    StartConfiguration.encode_body(&mut body)?;
    let mut out = BytesMut::new();
    // 778/779 shifted the clientbound Play IDs by +1, including
    // StartConfiguration (777 ID 0x78 -> 0x79 on 26.4+).
    encode_frame_with_compression_level(
        super::super::play::PlayClientboundIds::for_protocol(protocol_version).start_configuration,
        &body,
        &mut out,
        compression.map(|c| c.threshold),
        None,
    )?;
    super::super::write_all_deadline(client, &out).await?;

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
            // Frames the client queued past its ack (read into the same
            // chunk) can still be Play-state mod traffic (e.g. voice
            // `custom_payload` 22) sent before it processed
            // `StartConfiguration`: the next backend is in Configuration
            // and rejects them with "unknown packet id N". Drop them here,
            // with a full decode (authoritative IDs), before the switch.
            let dropped = filter_leftover_configuration_frames(
                client_buf,
                compression,
                config.max_packet_size,
            );
            if !dropped.is_empty() {
                warn!(
                    ?dropped,
                    "dropped leftover non-Configuration frames buffered past the switch ack"
                );
            }
            return Ok(());
        }
    }
}

/// Sends the forwarded `Handshake` + verified `LoginStart` (the identity
/// established at proxy login, never client-supplied fields) to a fresh
/// backend connection.
pub(crate) async fn begin_backend_login(
    backend: &mut TcpStream,
    handshake: &Handshake,
    peer_addr: SocketAddr,
    identity: &PlayerIdentity,
    cfg: &ProxyConfig,
    legacy_protocol: bool,
) -> Result<()> {
    let forwarded =
        super::super::routing::format_forwarded_handshake(handshake, peer_addr, identity, cfg);
    let mut out = BytesMut::with_capacity(256);
    encode_packet(&forwarded, &mut out)?;
    let verified = LoginStart {
        username: identity.username.clone(),
        player_uuid: identity.uuid,
    };
    if legacy_protocol {
        let mut payload = BytesMut::new();
        rad_core::types::write_string(
            &mut payload,
            &verified.username,
            LoginStart::MAX_USERNAME_LEN,
        )?;
        encode_frame_with_compression(LoginStart::ID, &payload, &mut out, None)?;
    } else {
        encode_packet(&verified, &mut out)?;
    }
    super::super::write_all_deadline(backend, &out).await?;
    Ok(())
}

/// Runs the client-side `StartConfiguration` handshake and the backend
/// `Handshake -> Login` exchange concurrently and returns the backend
/// stream already in `WireState::Configuration` (client side too).
///
/// `backend_stream` is a bare TCP connection (e.g. the hold-loop probe);
/// when `None`, a new connection to `backend_addr` is opened inside the
/// backend branch. `None` is returned when either branch fails (the
/// caller closes/falls back; a half-open backend stream is dropped).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn parallel_switch_to_backend(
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
    protocol_version: i32,
) -> Option<(TcpStream, Option<CompressionConfig>, BytesMut)> {
    let backend_fut = async {
        let mut stream = match backend_stream {
            Some(stream) => stream,
            None => {
                let connect_timeout = cfg.connect_timeout.max(std::time::Duration::from_millis(1));
                timeout(connect_timeout, TcpStream::connect(backend_addr))
                    .await
                    .ok()?
                    .ok()?
            }
        };
        let _ = stream.set_nodelay(true);
        begin_backend_login(
            &mut stream,
            handshake,
            peer_addr,
            identity,
            cfg,
            legacy_protocol,
        )
        .await
        .ok()?;
        let (compression, buf) = complete_backend_login_for_switch(
            &mut stream,
            peer_addr,
            identity,
            cfg,
            handshake.protocol_version.0,
        )
        .await?;
        Some((stream, compression, buf))
    };
    let client_fut = begin_server_switch(
        client,
        client_buf,
        client_compression,
        cfg,
        protocol_version,
    );
    // `tokio::join!` runs both branches concurrently (the client
    // `ConfigurationAcknowledged` wait overlaps the backend login);
    // `try_join!` is unusable here because the branches have different
    // error types.
    let (client_res, backend_res) = tokio::join!(client_fut, backend_fut);
    match (client_res, backend_res) {
        (Ok(()), Some(backend)) => Some(backend),
        _ => None,
    }
}

#[cfg(test)]
mod leftover_filter_tests {
    use super::*;

    fn frame(buf: &mut BytesMut, id: i32, payload: &[u8]) {
        encode_frame_with_compression(id, payload, buf, None).unwrap();
    }

    fn remaining_ids(buf: &BytesMut) -> Vec<i32> {
        let mut ids = Vec::new();
        let mut consumed = 0usize;
        while let FramePeek::Ready(rel_end) = peek_frame_status(&buf[consumed..], 1 << 20) {
            let pkt =
                decode_raw_frame_slice(&buf[consumed..consumed + rel_end], 1 << 20, None).unwrap();
            ids.push(pkt.id);
            consumed += rel_end;
        }
        ids
    }

    #[test]
    fn drops_play_frames_past_the_ack_keeps_configuration_and_partial() {
        let mut buf = BytesMut::new();
        frame(&mut buf, 22, b"voice"); // Play custom_payload queued by a mod
        frame(&mut buf, 0, b"info"); // Configuration client information
        frame(&mut buf, 7, b"packs"); // Configuration known packs
        // Trailing partial frame (length prefix only) must be preserved.
        let mut partial = BytesMut::new();
        frame(&mut partial, 2, b"brand");
        buf.extend_from_slice(&partial[..2]);

        let dropped = filter_leftover_configuration_frames(&mut buf, None, 1 << 20);
        assert_eq!(dropped, vec![22]);
        assert_eq!(remaining_ids(&buf), vec![0, 7]);
        // Partial tail untouched at the end.
        assert!(buf.ends_with(&partial[..2]));
    }

    #[test]
    fn no_op_without_leftover_or_with_only_configuration_frames() {
        let mut buf = BytesMut::new();
        assert!(filter_leftover_configuration_frames(&mut buf, None, 1 << 20).is_empty());
        frame(&mut buf, 3, b"");
        assert!(filter_leftover_configuration_frames(&mut buf, None, 1 << 20).is_empty());
        assert_eq!(remaining_ids(&buf), vec![3]);
    }
}
