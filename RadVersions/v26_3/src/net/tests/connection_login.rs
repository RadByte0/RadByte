use super::*;

#[tokio::test]
async fn per_state_frame_limits_reject_before_buffering_the_body() {
    use rad_core::packet::limits::FrameLimits;
    use rad_core::types::Encode;

    // Exactly at the status limit (32 B) decodes.
    let mut at = BytesMut::new();
    rad_core::codec::encode_frame(0x00, &[0u8; 31], &mut at).unwrap();
    let mut reader: &[u8] = &at;
    let mut buf = BytesMut::new();
    assert!(
        read_limited_frame(
            &mut reader,
            &mut buf,
            FrameLimits::status_serverbound(),
            None
        )
        .await
        .is_some()
    );

    // 33 bytes is rejected.
    let mut over = BytesMut::new();
    rad_core::codec::encode_frame(0x00, &[0u8; 32], &mut over).unwrap();
    let mut reader: &[u8] = &over;
    let mut buf = BytesMut::new();
    assert!(
        read_limited_frame(
            &mut reader,
            &mut buf,
            FrameLimits::status_serverbound(),
            None
        )
        .await
        .is_none()
    );

    // A prefix claiming more than the state limit is rejected from the
    // prefix alone, with no body bytes available.
    let mut claimed = BytesMut::new();
    VarInt((FrameLimits::login().max_frame + 1) as i32)
        .encode(&mut claimed)
        .unwrap();
    let mut reader: &[u8] = &claimed;
    let mut buf = BytesMut::new();
    assert!(
        read_limited_frame(&mut reader, &mut buf, FrameLimits::login(), None)
            .await
            .is_none()
    );

    // A non-minimal four-byte prefix is rejected even though the codec's
    // generic VarInt would decode it.
    let mut four = BytesMut::from(&[0x81u8, 0x80, 0x80, 0x00][..]);
    four.extend_from_slice(&[0u8; 8]);
    let mut reader: &[u8] = &four;
    let mut buf = BytesMut::new();
    assert!(
        read_limited_frame(&mut reader, &mut buf, FrameLimits::login(), None)
            .await
            .is_none()
    );

    // Configuration limit: 128 KiB accepted, one byte above rejected.
    let mut config_at = BytesMut::new();
    VarInt(FrameLimits::configuration().max_frame as i32)
        .encode(&mut config_at)
        .unwrap();
    config_at.extend_from_slice(&vec![0u8; FrameLimits::configuration().max_frame]);
    let mut reader: &[u8] = &config_at;
    let mut buf = BytesMut::new();
    assert!(
        read_limited_frame(&mut reader, &mut buf, FrameLimits::configuration(), None)
            .await
            .is_some()
    );
    let mut config_over = BytesMut::new();
    VarInt((FrameLimits::configuration().max_frame + 1) as i32)
        .encode(&mut config_over)
        .unwrap();
    let mut reader: &[u8] = &config_over;
    let mut buf = BytesMut::new();
    assert!(
        read_limited_frame(&mut reader, &mut buf, FrameLimits::configuration(), None)
            .await
            .is_none()
    );
}

#[tokio::test]
async fn e2e_server_status_and_ping() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = Arc::new(test_state(test_server_config(ServerForwardingMode::None)));
    let st = Arc::clone(&state);
    tokio::spawn(async move {
        let (sock, peer) = listener.accept().await.unwrap();
        handle_connection(sock, peer, st).await;
    });

    let mut client = TcpStream::connect(addr).await.unwrap();
    send_packet(
        &mut client,
        &Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "localhost".into(),
            server_port: addr.port(),
            next_state: ConnectionState::Status,
        },
    )
    .await
    .unwrap();
    send_packet(&mut client, &StatusRequest).await.unwrap();

    let mut buf = BytesMut::new();
    let resp: StatusResponse = read_typed_packet(&mut client, &mut buf, 65536)
        .await
        .unwrap();
    assert!(resp.json.contains("RadServer Test"));
    send_packet(&mut client, &PingRequest { timestamp: 99 })
        .await
        .unwrap();
    let pong: PongResponse = read_typed_packet(&mut client, &mut buf, 65536)
        .await
        .unwrap();
    assert_eq!(pong.timestamp, 99);
}

#[tokio::test]
async fn e2e_server_empty_known_packs_sends_nbt_registries() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = Arc::new(test_state(test_server_config(ServerForwardingMode::None)));
    let st = Arc::clone(&state);
    tokio::spawn(async move {
        let (sock, peer) = listener.accept().await.unwrap();
        handle_connection(sock, peer, st).await;
    });

    let mut client = TcpStream::connect(addr).await.unwrap();
    let mut buf = BytesMut::new();
    send_packet(
        &mut client,
        &Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "127.0.0.1".into(),
            server_port: addr.port(),
            next_state: ConnectionState::Login,
        },
    )
    .await
    .unwrap();
    send_packet(
        &mut client,
        &LoginStart {
            username: "NoPacks".into(),
            player_uuid: Uuid::from_u128(1),
        },
    )
    .await
    .unwrap();
    let _success: LoginSuccess = read_typed_packet(&mut client, &mut buf, 1024 * 1024)
        .await
        .unwrap();
    send_packet(&mut client, &LoginAcknowledged).await.unwrap();

    // Reply with empty ServerboundKnownPacks -> server must send inline NBT RegistryData
    let mut saw_nbt_registry = false;
    loop {
        let frame = read_raw_frame(&mut client, &mut buf, 1024 * 1024)
            .await
            .unwrap();
        if frame.id == ClientboundKnownPacks::ID {
            let _ = frame.decode_as::<ClientboundKnownPacks>().unwrap();
            send_packet(
                &mut client,
                &rad_core::packet::configuration::ServerboundKnownPacks { packs: Vec::new() },
            )
            .await
            .unwrap();
        } else if frame.id == RegistryData::ID {
            let reg = frame.decode_as::<RegistryData>().unwrap();
            if reg.entries.iter().any(|e| e.data.is_some()) {
                saw_nbt_registry = true;
            }
        } else if frame.id == FinishConfiguration::ID {
            break;
        }
    }
    assert!(saw_nbt_registry, "expected fallback inline NBT registries");
}

#[tokio::test]
async fn outbound_channel_enforces_byte_budget_and_triggers_unified_cancel() {
    let (tx, mut rx, mut cancel_rx) = outbound_channel(16, 100);
    assert!(!tx.is_cancelled());
    assert!(tx.try_send(Bytes::from(vec![1u8; 60])));
    assert!(rx.recv().await.is_some());

    // After dequeue, byte budget is freed and another 60 bytes fit.
    assert!(tx.try_send(Bytes::from(vec![2u8; 60])));
    // Exceeding byte budget (60 + 50 > 100) must reject and trigger unified cancellation!
    assert!(!tx.try_send(Bytes::from(vec![3u8; 50])));
    assert!(tx.is_cancelled());
    assert!(*cancel_rx.borrow_and_update());
}

#[tokio::test]
async fn step_keep_alive_sends_single_id_and_disconnects_timed_out_session() {
    let mut cfg = test_server_config(ServerForwardingMode::Modern);
    cfg.difficulty = 2; // Normal: starvation damages down to 1.0 HP
    let state = test_state(cfg);
    let (tx, mut rx, _cancel_rx) = outbound_channel(16, MAX_PLAYER_OUTBOUND_BYTES);
    state.players.write().insert(
        1,
        PlayerSession {
            entity_id: 1,
            uuid: Uuid::from_u128(1),
            username: "TimeoutUser".into(),
            properties: Vec::new(),
            x: 0.0,
            y: 64.0,
            z: 0.0,
            yaw: 0.0,
            pitch: 0.0,
            hp: 20.0,
            food: 20,
            saturation: 5.0,
            on_ground: true,
            fall_start_y: None,
            dead: false,
            game_mode: 0,
            dimension: crate::world::worldgen::DimensionId::Overworld,
            pending_keep_alive: None,
            last_activity: AtomicU64::new(epoch_secs_now()),
            inventory: Vec::new(),
            selected_hotbar: 0,
            open_chest: None,
            chest_sync_tx: None,
            pending_teleport_id: None,
            tx: tx.clone(),
            xp: crate::gameplay::xp::PlayerXpState::default(),
            chunk_batch_state: ChunkBatchState::default(),
            pending_chunks: std::collections::VecDeque::new(),
        },
    );

    // First keep-alive sends ID 10.
    step_keep_alive(&state, 10, Duration::from_millis(40)).await;
    assert!(rx.recv().await.is_some());

    // Second call before timeout must NOT send ID 11 (single outstanding ID).
    step_keep_alive(&state, 11, Duration::from_millis(40)).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(10), rx.recv())
            .await
            .is_err()
    );

    // After timeout elapses, the transport is cancelled but the session
    // stays registered: the play loop owns removal + playerdata saving
    // on disconnect (removing here would lose unsaved progress).
    tokio::time::sleep(Duration::from_millis(50)).await;
    step_keep_alive(&state, 12, Duration::from_millis(40)).await;
    assert!(state.players.read().contains_key(&1));
    assert!(tx.is_cancelled());
}

#[tokio::test]
async fn step_idle_timeouts_disconnects_only_idle_players() {
    let mut cfg = test_server_config(ServerForwardingMode::Modern);
    cfg.player_idle_timeout = 1;
    let state = Arc::new(test_state(cfg));

    let (tx_idle, mut rx_idle, _cancel_idle) = outbound_channel(16, MAX_PLAYER_OUTBOUND_BYTES);
    let (tx_active, mut rx_active, _cancel_active) =
        outbound_channel(16, MAX_PLAYER_OUTBOUND_BYTES);
    {
        let mut players = state.players.write();
        players.insert(
            1,
            PlayerSession {
                entity_id: 1,
                uuid: Uuid::from_u128(101),
                username: "IdlePlayer".into(),
                properties: Vec::new(),
                x: 0.0,
                y: 64.0,
                z: 0.0,
                yaw: 0.0,
                pitch: 0.0,
                hp: 20.0,
                food: 20,
                saturation: 5.0,
                on_ground: true,
                fall_start_y: None,
                dead: false,
                game_mode: 0,
                dimension: crate::world::worldgen::DimensionId::Overworld,
                open_chest: None,
                chest_sync_tx: None,
                pending_teleport_id: None,
                pending_keep_alive: None,
                last_activity: AtomicU64::new(epoch_secs_now().saturating_sub(120)),
                inventory: Vec::new(),
                selected_hotbar: 0,
                tx: tx_idle,
                xp: crate::gameplay::xp::PlayerXpState::default(),
                chunk_batch_state: ChunkBatchState::default(),
                pending_chunks: std::collections::VecDeque::new(),
            },
        );
        players.insert(
            2,
            PlayerSession {
                entity_id: 2,
                uuid: Uuid::from_u128(102),
                username: "ActivePlayer".into(),
                properties: Vec::new(),
                x: 0.0,
                y: 64.0,
                z: 0.0,
                yaw: 0.0,
                pitch: 0.0,
                hp: 20.0,
                food: 20,
                saturation: 5.0,
                on_ground: true,
                fall_start_y: None,
                dead: false,
                game_mode: 0,
                dimension: crate::world::worldgen::DimensionId::Overworld,
                open_chest: None,
                chest_sync_tx: None,
                pending_teleport_id: None,
                pending_keep_alive: None,
                last_activity: AtomicU64::new(epoch_secs_now()),
                inventory: Vec::new(),
                selected_hotbar: 0,
                tx: tx_active,
                xp: crate::gameplay::xp::PlayerXpState::default(),
                chunk_batch_state: ChunkBatchState::default(),
                pending_chunks: std::collections::VecDeque::new(),
            },
        );
    }

    step_idle_timeouts(&state, Duration::from_secs(60)).await;

    // Capture registration state, then drop the read guard before any
    // further awaits (holding it across them trips clippy and could
    // contend with the play-loop writers in a real runtime).
    let (idle_registered, active_registered) = {
        let players = state.players.read();
        (players.contains_key(&1), players.contains_key(&2))
    };
    // Session stays registered (play-loop cleanup removes + saves it);
    // only the transport is dropped here.
    assert!(
        idle_registered,
        "idle player stays registered for play-loop cleanup"
    );
    assert!(active_registered, "active player must remain");
    assert!(
        tokio::time::timeout(Duration::from_secs(2), rx_idle.recv())
            .await
            .is_ok_and(|frame| frame.is_some()),
        "idle player should receive PlayDisconnect"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), rx_active.recv())
            .await
            .is_err(),
        "active player should not receive disconnect"
    );
}

#[tokio::test]
async fn headless_client_status_play_and_unsupported_protocol_rejection() {
    use rad_core::client::{ClientConfig, ClientError, HeadlessClient};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut cfg = test_server_config(ServerForwardingMode::None);
    // Exercise the compressed path permanently: the RadCore
    // HeadlessClient negotiates SetCompression like a real client
    // (plan 8.9), unlike the hand-rolled raw test clients.
    cfg.compression_threshold = 256;
    let state = Arc::new(test_state(cfg));
    spawn_tick_loop(Arc::clone(&state));

    let accept_state = Arc::clone(&state);
    let server_task = tokio::spawn(async move {
        loop {
            let Ok((sock, peer)) = listener.accept().await else {
                break;
            };
            let st = Arc::clone(&accept_state);
            tokio::spawn(async move {
                handle_connection(sock, peer, st).await;
            });
        }
    });

    let ok_cfg = ClientConfig::default();
    let status = tokio::task::spawn_blocking(move || {
        HeadlessClient::fetch_status(addr, "127.0.0.1", addr.port(), &ok_cfg)
    })
    .await
    .unwrap()
    .unwrap();
    assert!(status.ping_echoed);
    assert!(status.json.contains("777"));

    let ok_cfg2 = ClientConfig::default();
    let mut session = tokio::task::spawn_blocking(move || {
        HeadlessClient::connect_play(addr, "127.0.0.1", addr.port(), "HeadlessTester", &ok_cfg2)
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(session.username, "HeadlessTester");
    // Poll initial Play packets (e.g. SynchronizePlayerPosition / KeepAlive) without error.
    let _ = tokio::task::spawn_blocking(move || session.poll_event())
        .await
        .unwrap()
        .unwrap();

    // Unsupported protocol version must be rejected cleanly with Disconnected (never decoded as 777).
    let bad_cfg = ClientConfig {
        protocol_version: 999,
        ..ClientConfig::default()
    };
    let err = tokio::task::spawn_blocking(move || {
        HeadlessClient::connect_play(addr, "127.0.0.1", addr.port(), "BadProto", &bad_cfg)
    })
    .await
    .unwrap()
    .err()
    .expect("unsupported protocol must be rejected");
    assert!(
        matches!(err, ClientError::Disconnected(_)),
        "expected clean Disconnect, got {err:?}"
    );

    server_task.abort();
}

#[tokio::test]
async fn transfer_intent_is_refused_without_acceptance_and_accepted_with_it() {
    /// Returns the first frame's `(id, LoginDisconnect reason)`; the reason
    /// is `None` for non-disconnect frames.
    async fn run(allow_direct: bool) -> Option<(i32, Option<String>)> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut cfg = test_server_config(ServerForwardingMode::None);
        cfg.allow_direct_lan = allow_direct;
        let state = Arc::new(test_state(cfg));
        tokio::spawn(async move {
            let (sock, peer) = listener.accept().await.unwrap();
            handle_connection(sock, peer, state).await;
        });

        let mut client = TcpStream::connect(addr).await.unwrap();
        let hs = Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "127.0.0.1".into(),
            server_port: addr.port(),
            next_state: ConnectionState::Login,
        };
        let mut wire = BytesMut::new();
        hs.encode_with_intent(
            rad_core::packet::handshake::HandshakeIntent::Transfer,
            Handshake::MAX_ADDRESS_LEN,
            &mut wire,
        )
        .unwrap();
        client.write_all(&wire).await.unwrap();
        send_packet(
            &mut client,
            &LoginStart {
                username: "TransferUser".into(),
                player_uuid: Uuid::from_u128(7),
            },
        )
        .await
        .unwrap();

        let mut buf = BytesMut::new();
        let frame = read_raw_frame(&mut client, &mut buf, 1024 * 1024).await?;
        let reason = if frame.id == rad_core::packet::login::LoginDisconnect::ID {
            frame
                .decode_as::<rad_core::packet::login::LoginDisconnect>()
                .ok()
                .map(|dc| dc.reason_json)
        } else {
            None
        };
        Some((frame.id, reason))
    }

    let (refused_id, refused_reason) = run(false)
        .await
        .expect("transfer without acceptance must send a disconnect");
    assert_eq!(
        refused_id,
        rad_core::packet::login::LoginDisconnect::ID,
        "transfer without acceptance must be refused"
    );
    let reason = refused_reason.expect("the refusal carries a LoginDisconnect reason");
    assert!(
        reason.contains("Transfer is not enabled on this server."),
        "unexpected transfer refusal reason: {reason}"
    );
    assert_eq!(
        run(true).await.map(|(id, _)| id),
        Some(rad_core::packet::login::LoginSuccess::ID),
        "accepted transfer proceeds through login"
    );
}

#[tokio::test]
async fn legacy_forwarded_host_longer_than_255_units_reaches_login() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = Arc::new(test_state(test_server_config(ServerForwardingMode::Legacy)));
    tokio::spawn(async move {
        let (sock, peer) = listener.accept().await.unwrap();
        handle_connection(sock, peer, state).await;
    });

    let mut client = TcpStream::connect(addr).await.unwrap();
    let host = format!(
        "{}\0{}\0{}\0[]",
        "a".repeat(300),
        "127.0.0.1",
        Uuid::from_u128(9)
    );
    assert!(host.encode_utf16().count() > 255);
    let hs = Handshake {
        protocol_version: VarInt(PROTOCOL_VERSION),
        server_address: host,
        server_port: addr.port(),
        next_state: ConnectionState::Login,
    };
    let mut wire = BytesMut::new();
    hs.encode_with_intent(
        rad_core::packet::handshake::HandshakeIntent::Login,
        Handshake::MAX_FORWARDED_ADDRESS_LEN,
        &mut wire,
    )
    .unwrap();
    client.write_all(&wire).await.unwrap();
    send_packet(
        &mut client,
        &LoginStart {
            username: "ForwardedHost".into(),
            player_uuid: Uuid::from_u128(9),
        },
    )
    .await
    .unwrap();

    let mut buf = BytesMut::new();
    let frame = read_raw_frame(&mut client, &mut buf, 1024 * 1024)
        .await
        .expect("login must proceed with a forwarded host over 255 units");
    assert_eq!(frame.id, rad_core::packet::login::LoginSuccess::ID);
}
