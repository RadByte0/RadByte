//! Handshake, forwarding verification, and Configuration phase for `RadServer`.

use super::*;

use rad_core::packet::limits::FrameLimits;

/// Reads one frame under explicit per-state wire/decompressed limits.
///
/// Lives here (rather than in `net/mod.rs`) so limit enforcement travels with
/// the login/configuration code: the length prefix (at most three bytes,
/// positive, within the state cap) is validated before the body is buffered.
pub(super) async fn read_limited_frame<R: AsyncReadExt + Unpin>(
    stream: &mut R,
    buf: &mut BytesMut,
    limits: FrameLimits,
    compression: Option<CompressionConfig>,
) -> Option<rad_core::codec::RawPacket> {
    let max_buf = limits
        .max_frame
        .saturating_add(rad_core::packet::limits::MAX_FRAME_LENGTH_PREFIX_BYTES);
    loop {
        if buf.len() >= rad_core::packet::limits::MAX_FRAME_LENGTH_PREFIX_BYTES
            && limits.check_prefix(buf).is_err()
        {
            return None;
        }
        match decode_frame_with_compression(buf, limits.max_frame, compression) {
            Ok(Some(frame)) => return Some(frame),
            Ok(None) => {}
            Err(_) => return None,
        }
        if buf.len() >= max_buf {
            return None;
        }
        match stream.read_buf(buf).await {
            Ok(0) | Err(_) => return None,
            Ok(_) => {}
        }
    }
}

/// Reads and decodes one typed packet under explicit per-state limits.
pub(super) async fn read_limited_packet<P: Packet>(
    stream: &mut TcpStream,
    buf: &mut BytesMut,
    limits: FrameLimits,
) -> Option<P> {
    read_limited_frame(stream, buf, limits, None)
        .await?
        .decode_as::<P>()
        .ok()
}

/// Generic disconnect reason for pre-auth login failures against
/// unauthenticated (untrusted) peers (plan 2.9).
///
/// Choice: identity from `verify_forwarding` is only *trusted* in
/// forwarding modes (Legacy/BungeeGuard/Modern). In `None`/offline
/// direct mode the username is self-asserted, so distinct ban /
/// whitelist / server-full reasons would be an enumeration oracle for
/// arbitrary names. Those peers therefore all receive this one reason;
/// the specific reason is still logged server-side. Trusted
/// (proxy-verified) identities keep the specific vanilla messages.
pub(super) const LOGIN_FAILED_REASON: &str = "Login failed.";

/// Constant-time byte-slice equality for secrets (plan 2.8).
/// Length mismatch returns `false` immediately (token lengths are not
/// secret); equal-length inputs are compared without early exit.
pub(super) fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

pub(super) async fn handle_login_and_play(
    mut stream: TcpStream,
    mut read_buf: BytesMut,
    peer_addr: SocketAddr,
    hs: &Handshake,
    state: Arc<ServerState>,
    login_permit: Option<tokio::sync::OwnedSemaphorePermit>,
) {
    let cfg = &state.config;
    let login_start = match timeout(
        Duration::from_secs(cfg.login_timeout_secs),
        read_limited_packet::<LoginStart>(&mut stream, &mut read_buf, FrameLimits::login()),
    )
    .await
    {
        Ok(Some(pkt)) => pkt,
        _ => return,
    };

    let expected_proto = state.version_package.protocol_version();
    if hs.protocol_version.0 != expected_proto {
        let reason = format!(
            "Unsupported Minecraft protocol {} (server requires {} / protocol {})",
            hs.protocol_version.0,
            state.version_package.game_version(),
            expected_proto
        );
        warn!(%peer_addr, client_protocol = hs.protocol_version.0, expected_proto, "rejected unsupported protocol");
        if let Ok(dc) = LoginDisconnect::from_text(&TextComponent::text(reason)) {
            let _ = send_packet(&mut stream, &dc).await;
        }
        return;
    }

    let (player_uuid, username, properties) =
        match verify_forwarding(&mut stream, &mut read_buf, peer_addr, hs, &login_start, cfg).await
        {
            Ok(identity) => identity,
            Err(reason) => {
                warn!(%peer_addr, player = %login_start.username, %reason, "rejected server login");
                let json_reason = TextComponent::text(reason)
                    .to_json()
                    .unwrap_or_else(|_| format!(r#"{{"text":"{reason}"}}"#));
                let _ = send_packet(
                    &mut stream,
                    &LoginDisconnect {
                        reason_json: json_reason,
                    },
                )
                .await;
                return;
            }
        };
    let (properties, result) =
        state
            .profile_cache
            .resolve_verified(player_uuid, &username, properties);
    if let Err(error) = result {
        warn!(%peer_addr, player = %username, %error, "could not persist profile cache");
    }

    {
        let trusted = state.trusts_forwarded_identity();
        let online_count = state.players.read().len();
        let max_players = usize::try_from(cfg.max_players).unwrap_or(usize::MAX);
        let (deny_reason, _is_op) = {
            let mut access = state.access.write();
            let key = username.to_ascii_lowercase();
            let perm_level = if state.config.admins.contains(&key) {
                4
            } else {
                access.op_level_for_identity(&username, Some(player_uuid), trusted)
            };
            let is_op = perm_level > 0;
            let deny_reason = if access.is_banned(&username) {
                Some("You are banned from this server.")
            } else if !access.is_allowed_by_whitelist_identity(
                &username,
                Some(player_uuid),
                is_op,
                trusted,
            ) {
                Some("You are not white-listed on this server!")
            } else if online_count >= max_players && !is_op {
                Some("The server is full!")
            } else {
                if trusted {
                    access.record_verified_identity(player_uuid, &username);
                }
                None
            };
            (deny_reason, is_op)
        };
        if let Some(specific_reason) = deny_reason {
            warn!(%peer_addr, player = %username, reason = %specific_reason, "rejected server login by access control");
            // Untrusted peers get the generic reason (2.9); trusted
            // identities keep the specific vanilla message.
            let reason = if trusted {
                specific_reason
            } else {
                LOGIN_FAILED_REASON
            };
            let json_reason = TextComponent::text(reason)
                .to_json()
                .unwrap_or_else(|_| format!(r#"{{"text":"{reason}"}}"#));
            let _ = send_packet(
                &mut stream,
                &LoginDisconnect {
                    reason_json: json_reason,
                },
            )
            .await;
            return;
        }
    }

    // Compression negotiation (plan 8.9): `SetCompression` is sent
    // uncompressed immediately before `LoginSuccess`; every packet after
    // it on this connection (either direction) uses compressed framing
    // with the server-wide threshold. Fronting proxies read the
    // backend's `SetCompression` dynamically and transcode each leg with
    // its own threshold, so this is the correct/backend-authoritative
    // packet for direct and proxied hops alike.
    let compression = cfg.compression_config();
    if compression.is_some()
        && send_packet(
            &mut stream,
            &SetCompression {
                threshold: VarInt(cfg.compression_threshold),
            },
        )
        .await
        .is_err()
    {
        return;
    }

    if send_packet_with_compression(
        &mut stream,
        &LoginSuccess {
            uuid: player_uuid,
            username: username.clone(),
            properties: properties.clone(),
            session_id: state.server_session_id,
        },
        compression,
    )
    .await
    .is_err()
    {
        return;
    }

    // Instant join: proceed immediately after LoginSuccess without waiting for
    // LoginAcknowledged. The client may send it alongside configuration packets;
    // we drain it non-blockingly in the configuration read loop if present.
    let Some(client_view_distance) = run_configuration(
        &mut stream,
        &mut read_buf,
        cfg,
        state.registries.provider().as_ref(),
        compression,
    )
    .await
    else {
        return;
    };

    run_play(
        stream,
        read_buf,
        peer_addr,
        player_uuid,
        username,
        properties,
        client_view_distance,
        state,
        login_permit,
    )
    .await;
}

pub(super) async fn verify_forwarding(
    stream: &mut TcpStream,
    read_buf: &mut BytesMut,
    peer_addr: std::net::SocketAddr,
    hs: &Handshake,
    login_start: &LoginStart,
    cfg: &ServerConfig,
) -> Result<(Uuid, String, Vec<GameProfileProperty>), &'static str> {
    validate_player_name(&login_start.username)?;
    match cfg.forwarding_mode {
        ServerForwardingMode::None => Ok((
            rad_core::crypto::offline_player_uuid(&login_start.username),
            login_start.username.clone(),
            Vec::new(),
        )),
        ServerForwardingMode::Legacy => parse_legacy_identity(&hs.server_address, None)
            .map(|(uuid, properties)| (uuid, login_start.username.clone(), properties)),
        ServerForwardingMode::BungeeGuard => {
            let token = std::str::from_utf8(&cfg.forwarding_secret).unwrap_or("");
            parse_legacy_identity(&hs.server_address, Some(token))
                .map(|(uuid, properties)| (uuid, login_start.username.clone(), properties))
        }
        ServerForwardingMode::Modern => {
            let req = LoginPluginRequest {
                message_id: VarInt(1),
                channel: VELOCITY_FORWARDING_CHANNEL.into(),
                data: Vec::new(),
            };
            if send_packet(stream, &req).await.is_err() {
                return Err("Failed to send Velocity forwarding request");
            }
            let resp = timeout(
                Duration::from_secs(cfg.forwarding_timeout_secs),
                read_limited_packet::<LoginPluginResponse>(stream, read_buf, FrameLimits::login()),
            )
            .await
            .ok()
            .flatten()
            .ok_or("Timed out waiting for Velocity forwarding response")?;
            if !resp.successful || resp.message_id.0 != 1 {
                // Direct-login fallback is an explicit opt-in for local
                // development only: loopback peers, never LAN/private
                // addresses (a forwarded/NATed source can look private).
                // IPv4-mapped IPv6 loopback (::ffff:127.0.0.1) counts.
                let peer_ip = match peer_addr.ip() {
                    std::net::IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
                        Some(v4) => std::net::IpAddr::V4(v4),
                        None => std::net::IpAddr::V6(v6),
                    },
                    v4 => v4,
                };
                if cfg.allow_direct_lan && peer_ip.is_loopback() {
                    return Ok((
                        rad_core::crypto::offline_player_uuid(&login_start.username),
                        login_start.username.clone(),
                        Vec::new(),
                    ));
                }
                return Err("Proxy did not provide Velocity forwarding data");
            }
            let fwd = decode_velocity_forwarding(&resp.data, &cfg.forwarding_secret)
                .map_err(|_| "Invalid Velocity forwarding signature")?;
            validate_forwarded_name(&login_start.username, &fwd.username)?;
            Ok((fwd.uuid, fwd.username, fwd.properties))
        }
    }
}

fn validate_player_name(name: &str) -> Result<(), &'static str> {
    // Same rule as RadProxy's pre-auth validation: 1..=16 ASCII
    // alphanumerics or '_'. This rejects spaces, '.', '-', '§', and any
    // non-ASCII/unicode name. (Case is unrestricted: "ALL" is a valid
    // name as far as character validation is concerned.)
    if name.is_empty()
        || name.len() > 16
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err("Invalid player name");
    }
    Ok(())
}

fn validate_forwarded_name(requested: &str, forwarded: &str) -> Result<(), &'static str> {
    validate_player_name(forwarded)?;
    if !requested.eq_ignore_ascii_case(forwarded) {
        return Err("Forwarded player name does not match login");
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn parse_legacy_handshake(
    server_address: &str,
    required_bungeeguard_token: Option<&str>,
) -> Result<Uuid, &'static str> {
    parse_legacy_identity(server_address, required_bungeeguard_token).map(|(uuid, _)| uuid)
}

fn parse_legacy_identity(
    server_address: &str,
    required_bungeeguard_token: Option<&str>,
) -> Result<(Uuid, Vec<GameProfileProperty>), &'static str> {
    /// Per-property caps; the whole host is already bounded by the
    /// handshake frame limit.
    const MAX_PROPERTY_NAME: usize = 256;
    const MAX_PROPERTY_VALUE: usize = 32 * 1024;
    const MAX_PROPERTY_SIGNATURE: usize = 8 * 1024;
    const MAX_PROPERTIES: usize = 64;

    let parts: Vec<&str> = server_address.split('\0').collect();
    if !(3..=4).contains(&parts.len()) {
        return Err("Missing legacy forwarding data in Handshake");
    }
    parts[1]
        .parse::<std::net::IpAddr>()
        .map_err(|_| "Invalid forwarded IP address")?;
    let uuid = Uuid::parse_str(parts[2]).map_err(|_| "Invalid forwarded UUID")?;
    let mut properties = Vec::new();
    if let Some(raw_properties) = parts.get(3) {
        #[derive(serde::Deserialize)]
        struct ForwardedProperty {
            name: String,
            value: String,
            #[serde(default)]
            signature: Option<String>,
        }
        let parsed: Vec<ForwardedProperty> =
            serde_json::from_str(raw_properties).map_err(|_| "Invalid forwarded properties")?;
        if parsed.len() > MAX_PROPERTIES {
            return Err("Too many forwarded profile properties");
        }
        if parsed.iter().any(|property| {
            property.name.len() > MAX_PROPERTY_NAME
                || property.value.len() > MAX_PROPERTY_VALUE
                || property
                    .signature
                    .as_ref()
                    .is_some_and(|signature| signature.len() > MAX_PROPERTY_SIGNATURE)
        }) {
            return Err("Forwarded profile property too large");
        }
        if let Some(expected_token) = required_bungeeguard_token {
            if expected_token.is_empty() {
                return Err("BungeeGuard token must not be empty");
            }
            // Exactly one token property: duplicates are ambiguous and
            // must not let an attacker add a second matching token.
            let mut tokens = parsed
                .iter()
                .filter(|property| property.name == "bungeeguard-token");
            let matches = tokens
                .next()
                .is_some_and(|token| ct_eq(token.value.as_bytes(), expected_token.as_bytes()));
            if !matches || tokens.next().is_some() {
                return Err("Invalid BungeeGuard token");
            }
        }
        properties = parsed
            .into_iter()
            .filter(|property| property.name != "bungeeguard-token")
            .map(|property| GameProfileProperty {
                name: property.name,
                value: property.value,
                signature: property.signature,
            })
            .collect();
    } else if required_bungeeguard_token.is_some() {
        return Err("Missing BungeeGuard properties");
    }
    Ok((uuid, properties))
}

pub(super) async fn run_configuration(
    stream: &mut TcpStream,
    read_buf: &mut BytesMut,
    cfg: &ServerConfig,
    provider: &dyn rad_core::registry_provider::RegistryProvider,
    compression: Option<CompressionConfig>,
) -> Option<Option<i32>> {
    let threshold = compression.map(|c| c.threshold);
    // Inbound configuration frames are capped at the configuration-state
    // limit, including the decompressed size.
    let frame_limits = FrameLimits::configuration();
    let read_compression = compression.map(|c| frame_limits.compression(c.threshold));
    let mut client_view_distance: Option<i32> = None;
    let mut batch = BytesMut::with_capacity(1024);

    let mut brand_payload = BytesMut::new();
    if write_string(&mut brand_payload, &cfg.brand, 32_767).is_err() {
        return None;
    }
    if encode_packet_with_compression(
        &ConfigClientboundPluginMessage {
            channel: "minecraft:brand".into(),
            data: brand_payload.to_vec(),
        },
        &mut batch,
        threshold,
    )
    .is_err()
    {
        return None;
    }

    if encode_packet_with_compression(
        &ClientboundKnownPacks {
            packs: vec![KnownPack {
                namespace: "minecraft".into(),
                id: "core".into(),
                version: MINECRAFT_VERSION.into(),
            }],
        },
        &mut batch,
        threshold,
    )
    .is_err()
    {
        return None;
    }

    if stream.write_all(&batch).await.is_err() {
        return None;
    }
    batch.clear();

    let deadline =
        tokio::time::Instant::now() + Duration::from_secs(cfg.configuration_timeout_secs);
    let client_has_core = loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let frame = match timeout(
            remaining,
            read_limited_frame(stream, read_buf, frame_limits, read_compression),
        )
        .await
        {
            Ok(Some(frame)) => frame,
            _ => return None,
        };
        if frame.id == 0x00
            && let Some(vd) = decode_client_view_distance(&frame.payload)
        {
            client_view_distance = Some(vd);
        } else if frame.id == rad_core::packet::configuration::ServerboundKnownPacks::ID {
            let Ok(known) =
                frame.decode_as::<rad_core::packet::configuration::ServerboundKnownPacks>()
            else {
                return None;
            };
            break known.packs.iter().any(|p| {
                p.namespace == "minecraft" && p.id == "core" && p.version == MINECRAFT_VERSION
            });
        }
    };

    let biome_names = provider.biome_names();
    let registries = if client_has_core {
        RegistryData::vanilla_26_3_with_biomes(biome_names.as_deref(), false)
    } else {
        RegistryData::vanilla_26_3_with_biomes(biome_names.as_deref(), true)
    };
    for reg in &registries {
        if encode_packet_with_compression(reg, &mut batch, threshold).is_err() {
            return None;
        }
    }

    let tags_pkt =
        match rad_core::packet::configuration::ConfigUpdateTags::for_registries_with_provider(
            &registries,
            provider,
        ) {
            Ok(tags) => tags,
            Err(rad_core::registry_provider::RegistryProviderError::MissingData(reason)) => {
                tracing::warn!(
                    reason = %reason,
                    "configuration tags not packaged in version data; sending minimal fallback update_tags"
                );
                super::fallback_tags::minimal_fallback_update_tags()
            }
            Err(err) => {
                tracing::error!(error = %err, "configuration tags invalid; refusing configuration");
                return None;
            }
        };
    if encode_packet_with_compression(&tags_pkt, &mut batch, threshold).is_err() {
        return None;
    }

    if encode_packet_with_compression(&FinishConfiguration, &mut batch, threshold).is_err() {
        return None;
    }

    if stream.write_all(&batch).await.is_err() {
        return None;
    }

    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let frame = match timeout(
            remaining,
            read_limited_frame(stream, read_buf, frame_limits, read_compression),
        )
        .await
        {
            Ok(Some(frame)) => frame,
            _ => return None,
        };
        if frame.id == 0x00
            && let Some(vd) = decode_client_view_distance(&frame.payload)
        {
            client_view_distance = Some(vd);
        } else if frame.id == AcknowledgeFinishConfiguration::ID {
            return Some(client_view_distance);
        } else if frame.id == rad_core::packet::login::LoginAcknowledged::ID {
            // Client sent LoginAcknowledged early (instant join); consume it
            // and keep waiting for AcknowledgeFinishConfiguration.
        }
    }
}

#[cfg(test)]
mod identity_validation_tests {
    use super::*;

    #[test]
    fn username_validation_matches_proxy_rule_ascii_alnum_underscore_16() {
        // Valid: 1..=16 ASCII alphanumerics or '_'. "ALL" is ASCII-valid
        // (character validation only; it is an allowed name here).
        for name in ["A", "Steve", "Player_123", "abcdefghijklmnop", "ALL", "_"] {
            assert!(
                validate_player_name(name).is_ok(),
                "expected valid: {name:?}"
            );
        }
        // Invalid: empty, oversized, whitespace/control, punctuation,
        // section sign, and non-ASCII/unicode names.
        for name in [
            "",
            "abcdefghijklmnopq",
            "has space",
            " leading",
            "trailing ",
            "User\nAdmin",
            "User\0Admin",
            "..",
            "a.b",
            "a-b",
            "name!",
            "\u{00a7}Steve",
            "\u{00e9}clair",
            "\u{0418}\u{0433}\u{0440}\u{043e}\u{043a}",
            "\u{1f600}player",
        ] {
            assert!(
                validate_player_name(name).is_err(),
                "expected invalid: {name:?}"
            );
        }
    }

    #[test]
    fn forwarded_name_must_match_login_but_may_change_case() {
        assert!(validate_forwarded_name("player", "Player").is_ok());
        assert!(validate_forwarded_name("Player", "OtherPlayer").is_err());
        assert!(validate_forwarded_name("Player", "Player\n").is_err());
    }

    #[test]
    fn ct_eq_matches_only_identical_slices() {
        assert!(ct_eq(b"", b""));
        assert!(ct_eq(b"test-key", b"test-key"));
        assert!(!ct_eq(b"test-key", b"test-keX"));
        assert!(!ct_eq(b"Xest-key", b"test-key"));
        assert!(!ct_eq(b"test-key", b"test-ke"));
        assert!(!ct_eq(b"test-ke", b"test-key"));
        assert!(!ct_eq(b"", b"x"));
    }

    #[test]
    fn legacy_forwarding_rejects_duplicate_tokens_and_oversized_properties() {
        let id = Uuid::from_u128(42);
        let valid = format!("localhost\0{}\0{id}", "127.0.0.1");

        let duplicate = serde_json::json!([
            {"name":"bungeeguard-token","value":"test-key"},
            {"name":"bungeeguard-token","value":"test-key"}
        ]);
        assert!(
            parse_legacy_handshake(&format!("{valid}\0{duplicate}"), Some("test-key")).is_err(),
            "duplicate token properties are ambiguous and must be rejected"
        );

        let oversized_value = serde_json::json!([
            {"name":"textures","value":"x".repeat(32 * 1024 + 1)}
        ]);
        assert!(parse_legacy_handshake(&format!("{valid}\0{oversized_value}"), None).is_err());

        let oversized_name = serde_json::json!([
            {"name":"n".repeat(257), "value":"v"}
        ]);
        assert!(parse_legacy_handshake(&format!("{valid}\0{oversized_name}"), None).is_err());
    }

    #[test]
    fn legacy_forwarding_requires_valid_ip_uuid_and_nonempty_guard_token() {
        let id = Uuid::from_u128(42);
        let valid = format!("localhost\0{}\0{id}", "127.0.0.1");
        assert_eq!(parse_legacy_handshake(&valid, None).unwrap(), id);
        assert!(parse_legacy_handshake(&format!("localhost\0invalid\0{id}"), None).is_err());
        assert!(parse_legacy_handshake(&format!("{valid}\0[]\0extra"), None).is_err());
        assert!(parse_legacy_handshake(&format!("{valid}\0[]"), Some("")).is_err());
        let properties = serde_json::json!([{"name":"bungeeguard-token","value":"test-key"}]);
        let guarded = format!("{valid}\0{properties}");
        assert!(parse_legacy_handshake(&guarded, Some("test-key")).is_ok());
        assert!(parse_legacy_handshake(&guarded, Some("wrong-key")).is_err());
    }

    #[test]
    fn legacy_forwarding_retains_signed_textures_but_strips_guard_token() {
        let uuid = Uuid::from_u128(42);
        let props = serde_json::json!([
            {"name":"textures", "value":"skin-value", "signature":"skin-signature"},
            {"name":"bungeeguard-token", "value":"secret"}
        ]);
        let address = format!("localhost\0127.0.0.1\0{uuid}\0{props}");
        let (received_uuid, received_props) =
            parse_legacy_identity(&address, Some("secret")).unwrap();
        assert_eq!(received_uuid, uuid);
        assert_eq!(received_props.len(), 1);
        assert_eq!(received_props[0].name, "textures");
        assert_eq!(received_props[0].value, "skin-value");
        assert_eq!(
            received_props[0].signature.as_deref(),
            Some("skin-signature")
        );
    }
}
