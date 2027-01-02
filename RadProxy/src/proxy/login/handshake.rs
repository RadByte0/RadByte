//! Handshake validation, online-mode authentication, initial backend
//! login negotiation (compatibility forwarding), status-ping probes,
//! and state-aware disconnect packets.

use super::super::*;
use super::*;

/// Single generic disconnect reason for every online-mode verify-token /
/// shared-secret failure, so the RSA phase cannot be used as an oracle
/// distinguishing decrypt failure, token mismatch, and bad secret size.
pub(crate) const LOGIN_VERIFY_FAILED_MESSAGE: &str = "Failed to verify login";

fn login_verify_failed() -> TextComponent {
    TextComponent::text(LOGIN_VERIFY_FAILED_MESSAGE).color("red")
}

/// Validates handshake and `LoginStart` fields before RSA decryption or Mojang API calls.
///
/// `max_address_utf16` is the host cap (255 normally, 32 767 when forwarding
/// data or a handshake listener may occupy the host); `allow_nul_host` allows
/// the NUL separators legacy forwarding embeds in the host.
pub(crate) fn validate_login_pre_auth(
    handshake: &Handshake,
    login: &LoginStart,
    max_address_utf16: usize,
    allow_nul_host: bool,
) -> std::result::Result<(), &'static str> {
    if handshake.protocol_version.0 <= 0 {
        return Err("Invalid protocol version.");
    }
    let host_units = handshake.server_address.encode_utf16().count();
    if handshake.server_address.is_empty()
        || host_units > max_address_utf16
        || handshake
            .server_address
            .chars()
            .any(|c| c.is_control() && !(allow_nul_host && c == '\0'))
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

pub(super) async fn probe_status_ping(addr: SocketAddr) -> bool {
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
            read_next_frame(&mut stream, &mut buf, FrameLimits::status_clientbound()),
        )
        .await,
        Ok(Ok(Some(pkt))) if pkt.id == StatusResponse::ID
    )
}

/// Resolves a Mojang-verified profile into the proxy identity, sharing
/// the profile-cache persistence between the RSA (<=777) and X25519
/// (778/779) online-mode flows.
async fn resolve_online_profile(
    state: &ProxyState,
    cfg: &ProxyConfig,
    login: &LoginStart,
    peer_addr: SocketAddr,
    server_hash: &str,
) -> std::result::Result<PlayerIdentity, TextComponent> {
    let client_ip = cfg.prevent_client_proxy_connections.then(|| peer_addr.ip());
    let mut profile = verify_mojang_session(state.http_client(), &login.username, server_hash, client_ip)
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

/// Performs `EncryptionRequest` / `EncryptionResponse` + Mojang `hasJoined` verification
/// and activates `AES-128-CFB8` on `client` (26.4+ dispatches to the
/// X25519 flow in [`authenticate_online_client_264`]).
pub(crate) async fn authenticate_online_client(
    client: &mut EncryptedStream,
    read_buf: &mut BytesMut,
    login: &LoginStart,
    peer_addr: SocketAddr,
    state: &ProxyState,
    cfg: &ProxyConfig,
    protocol_version: i32,
) -> std::result::Result<PlayerIdentity, TextComponent> {
    if matches!(protocol_version, 778 | 779) {
        return authenticate_online_client_264(
            client,
            read_buf,
            login,
            peer_addr,
            state,
            cfg,
            protocol_version,
        )
        .await;
    }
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
        read_next_frame(client, read_buf, FrameLimits::login()),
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
        // Bound concurrent RSA work and its wall-clock time: a login flood
        // must not monopolize the blocking pool, and a stalled decrypt must
        // fail the login at the handshake deadline. The permit is moved into
        // the blocking task so a timed-out task still counts against the
        // bound until it actually finishes.
        let Ok(Ok(permit)) = timeout(
            cfg.handshake_timeout,
            std::sync::Arc::clone(&state.rsa_permits).acquire_owned(),
        )
        .await
        else {
            return Err(login_verify_failed());
        };
        let keypair_clone = std::sync::Arc::clone(keypair);
        let verify_ciphertext = enc_resp.verify_token.clone();
        let secret_ciphertext = enc_resp.shared_secret.clone();
        let task = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            (
                keypair_clone.decrypt(&verify_ciphertext),
                keypair_clone.decrypt(&secret_ciphertext),
            )
        });
        match timeout(cfg.handshake_timeout, task).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => (
                Err(rad_core::error::Error::Crypto(
                    "rsa decrypt task panicked".into(),
                )),
                Err(rad_core::error::Error::Crypto(
                    "rsa decrypt task panicked".into(),
                )),
            ),
            Err(_) => return Err(login_verify_failed()),
        }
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
    // Frames read into `read_buf` after the EncryptionResponse were already
    // sent encrypted by the peer but arrived before this side enabled its
    // cipher: decrypt them in place so they are not double-consumed as
    // plaintext.
    if !read_buf.is_empty() {
        client.decrypt_buffered(read_buf);
    }

    let server_hash = mojang_server_hash("", &secret, &keypair.public_key_der);
    resolve_online_profile(state, cfg, login, peer_addr, &server_hash).await
}

/// 26.4+ (`778`/`779`) online-mode authentication: ephemeral X25519 key
/// exchange, integrity-digest verification, Mojang `hasJoined` with the
/// Base32-hex authentication digest, then the `ApplyOptions` encryption
/// handshake with directional stream keys (vanilla order).
async fn authenticate_online_client_264(
    client: &mut EncryptedStream,
    read_buf: &mut BytesMut,
    login: &LoginStart,
    peer_addr: SocketAddr,
    state: &ProxyState,
    cfg: &ProxyConfig,
    protocol_version: i32,
) -> std::result::Result<PlayerIdentity, TextComponent> {
    let mut private_raw = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut private_raw);
    let mut salt_bytes = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut salt_bytes);
    let salt = i64::from_be_bytes(salt_bytes);
    let public_der = rad_core::crypto::x25519_public_key_der_from_private(&private_raw);

    let key_req = ClientboundKeyPacket {
        salt,
        server_id: "server".to_owned(),
        public_key: public_der.to_vec(),
        should_authenticate: true,
    };
    let mut out = BytesMut::new();
    if encode_packet(&key_req, &mut out).is_err()
        || super::write_all_deadline(client, &out).await.is_err()
    {
        return Err(TextComponent::text("Failed to send encryption request.").color("red"));
    }

    let resp_frame = match timeout(
        cfg.handshake_timeout,
        read_next_frame(client, read_buf, FrameLimits::login()),
    )
    .await
    {
        Ok(Ok(Some(f))) if f.id == ServerboundKeyPacket::ID => f,
        _ => return Err(TextComponent::text("Encryption response timed out.").color("red")),
    };
    let key_resp = resp_frame
        .decode_as::<ServerboundKeyPacket>()
        .map_err(|_| TextComponent::text("Malformed encryption response.").color("red"))?;

    // Any key-agreement/integrity failure returns the same generic reason
    // (no oracle distinguishing weak keys from signature mismatches).
    let shared_secret = rad_core::crypto::x25519_shared_secret(&private_raw, &key_resp.client_key)
        .ok_or_else(login_verify_failed)?;
    let keys = rad_core::crypto::derive_session_keys_264(
        &shared_secret,
        salt,
        protocol_version,
        true,
        "server",
        &public_der,
        &login.username,
        &key_resp.client_key,
    );
    if !constant_time_eq(&keys.integrity_digest, &key_resp.signature) {
        return Err(login_verify_failed());
    }

    let identity = resolve_online_profile(state, cfg, login, peer_addr, &keys.auth_digest).await?;

    // Encryption starts only after the client's acknowledgement, so the
    // ApplyOptions packet and its reply travel in plaintext (vanilla order).
    let mut out = BytesMut::new();
    if encode_packet(&ClientboundApplyOptionsPacket { options: 1 }, &mut out).is_err()
        || super::write_all_deadline(client, &out).await.is_err()
    {
        return Err(login_verify_failed());
    }
    let ack_frame = match timeout(
        cfg.handshake_timeout,
        read_next_frame(client, read_buf, FrameLimits::login()),
    )
    .await
    {
        Ok(Ok(Some(f))) if f.id == ServerboundOptionsAppliedPacket::ID => f,
        _ => return Err(login_verify_failed()),
    };
    let _ = ack_frame;

    client.enable_encryption_directional(
        &keys.stream_a_to_b,
        &keys.iv_server_to_client,
        &keys.stream_b_to_a,
        &keys.iv_client_to_server,
    );
    if !read_buf.is_empty() {
        client.decrypt_buffered(read_buf);
    }
    Ok(identity)
}

/// Negotiates initial Login with the backend for all forwarding modes (`None`, `Legacy`,
/// `BungeeGuard`, and `Modern`), tracking `SetCompression` until `LoginSuccess` or `LoginDisconnect`.
///
/// For 26.4+ (`778`/`779`) clients compression is deferred: the backend's
/// `SetupCompression` is only declared to the client, the forwarded
/// `LoginFinished` carries the compression option flag, and this function
/// consumes the client's `LoginAcknowledged` (uncompressed), forwards it
/// to the backend (uncompressed), and only then activates compression on
/// both legs — mirroring vanilla timing. The returned `ack_consumed`
/// tells the caller the play loop must start in Configuration directly.
///
/// Returns `Some((client_compression, backend_compression, leftover_backend_buf, ack_consumed))`
/// on `LoginSuccess`, or `None` if login failed.
pub(crate) async fn negotiate_initial_backend_login(
    client: &mut EncryptedStream,
    client_read_buf: &mut BytesMut,
    backend: &mut TcpStream,
    peer_addr: SocketAddr,
    identity: &PlayerIdentity,
    config: &ProxyConfig,
    protocol_version: i32,
) -> Option<(
    Option<CompressionConfig>,
    Option<CompressionConfig>,
    BytesMut,
    bool,
)> {
    let is_264 = matches!(protocol_version, 778 | 779);
    let mut backend_buf = BytesMut::with_capacity(1024);
    let mut client_compression: Option<CompressionConfig> = None;
    let mut backend_compression: Option<CompressionConfig> = None;
    let mut pending_client_compression: Option<CompressionConfig> = None;
    let mut pending_backend_compression: Option<CompressionConfig> = None;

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
                if is_264 {
                    // Declaration only: compression starts after the
                    // client's LoginAcknowledged (handled below), so the
                    // forwarded packet is not compressed yet.
                    if pkt.threshold.0 >= 0 {
                        let comp = Some(compression_config(
                            pkt.threshold.0 as usize,
                            config.max_packet_size,
                        ));
                        pending_backend_compression = comp;
                        pending_client_compression = comp;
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
                    }
                } else {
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
            }
            LoginSuccess::ID | LoginDisconnect::ID => {
                let is_disconnect = frame.id == LoginDisconnect::ID;
                if is_disconnect {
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
                    return None;
                }
                if is_264 {
                    if pending_client_compression.is_none() && config.compression_threshold >= 0 {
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
                        pending_client_compression =
                            Some(compression_config(thresh as usize, config.max_packet_size));
                    }
                    let Ok(finished) = frame.decode_as::<LoginSuccess264>() else {
                        return None;
                    };
                    let finished = LoginSuccess264 {
                        options: if pending_client_compression.is_some() {
                            2
                        } else {
                            0
                        },
                        // Prefer proxy-verified Mojang properties (signed textures)
                        // so skins work even when the backend/forwarding mod fails
                        // to populate LoginSuccess properties.
                        properties: if identity.properties.is_empty() {
                            finished.properties
                        } else {
                            identity.properties.clone()
                        },
                        ..finished
                    };
                    let mut out = BytesMut::new();
                    if encode_packet_with_compression(
                        &finished,
                        &mut out,
                        client_compression.map(|c| c.threshold),
                    )
                    .is_err()
                        || super::write_all_deadline(client, &out).await.is_err()
                    {
                        return None;
                    }
                    // Consume the client's acknowledgement (still
                    // uncompressed), forward it to the backend, and only
                    // then activate compression on both legs.
                    let ack = match timeout(
                        config.handshake_timeout,
                        read_next_frame(client, client_read_buf, FrameLimits::login()),
                    )
                    .await
                    {
                        Ok(Ok(Some(f))) if f.id == LoginAcknowledged::ID => f,
                        _ => return None,
                    };
                    let _ = ack;
                    let mut ack_out = BytesMut::new();
                    if encode_packet(&LoginAcknowledged, &mut ack_out).is_err()
                        || super::write_all_deadline(backend, &ack_out).await.is_err()
                    {
                        return None;
                    }
                    return Some((
                        pending_client_compression,
                        pending_backend_compression,
                        backend_buf,
                        true,
                    ));
                }
                if client_compression.is_none() && config.compression_threshold >= 0 {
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
                let patched = if !identity.properties.is_empty() {
                    frame.decode_as::<LoginSuccess>().ok().map(|mut ls| {
                        ls.properties = identity.properties.clone();
                        ls
                    })
                } else {
                    None
                };
                let write_ok = if let Some(ls) = patched {
                    encode_packet_with_compression(
                        &ls,
                        &mut out,
                        client_compression.map(|c| c.threshold),
                    )
                    .is_ok()
                } else {
                    encode_frame_with_compression(
                        frame.id,
                        &frame.payload,
                        &mut out,
                        client_compression.map(|c| c.threshold),
                    )
                    .is_ok()
                };
                if !write_ok || super::write_all_deadline(client, &out).await.is_err() {
                    return None;
                }
                return Some((client_compression, backend_compression, backend_buf, false));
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

pub(crate) async fn send_login_disconnect(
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

pub(crate) async fn send_disconnect_for_state(
    client: &mut EncryptedStream,
    state: WireState,
    compression: Option<CompressionConfig>,
    protocol_version: i32,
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
            let mut body = BytesMut::new();
            match pkt.encode_body(&mut body) {
                Ok(()) => encode_frame_with_compression_level(
                    super::super::play::PlayClientboundIds::for_protocol(protocol_version)
                        .play_disconnect,
                    &body,
                    &mut out,
                    compression.map(|c| c.threshold),
                    None,
                ),
                Err(e) => Err(e),
            }
        }
    };
    if encoded.is_ok() {
        let _ = super::write_all_deadline(client, &out).await;
    }
}

pub(crate) async fn send_component_disconnect_for_state(
    client: &mut EncryptedStream,
    state: WireState,
    compression: Option<CompressionConfig>,
    protocol_version: i32,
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
        WireState::Play => {
            let pkt = PlayDisconnect { reason };
            let mut body = BytesMut::new();
            match pkt.encode_body(&mut body) {
                Ok(()) => encode_frame_with_compression_level(
                    super::super::play::PlayClientboundIds::for_protocol(protocol_version)
                        .play_disconnect,
                    &body,
                    &mut out,
                    compression.map(|c| c.threshold),
                    None,
                ),
                Err(e) => Err(e),
            }
        }
    };
    if encoded.is_ok() {
        let _ = super::write_all_deadline(client, &out).await;
    }
}
