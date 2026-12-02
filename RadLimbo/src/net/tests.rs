use super::*;
use rad_core::crypto::offline_player_uuid;
use rad_core::forwarding::{ForwardingData, encode_velocity_forwarding};
use tokio::net::TcpListener;

fn test_limbo_config(mode: LimboForwardingMode) -> LimboConfig {
    LimboConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        tcp_fast_open: false,
        forwarding_mode: mode,
        forwarding_secret: b"limbo-test-secret".to_vec(),
        motd: "Limbo Test".into(),
        favicon: None,
        max_players: 100,
        view_distance: 2,
        game_mode: 3,
        spawn_x: 0.5,
        spawn_y: 64.0,
        spawn_z: 0.5,
        brand: "RadLimbo".into(),
        welcome_message: Some("Welcome to Limbo!".into()),
        reconnect_server: Some("lobby".into()),
        keep_alive_interval: Duration::from_secs(30),
        max_packet_size: DEFAULT_MAX_PACKET_SIZE,
        metrics_bind_addr: None,
        title: String::new(),
        subtitle: String::new(),
        actionbar: String::new(),
        bossbar_text: String::new(),
        bossbar_color: "yellow".into(),
        bossbar_style: "progress".into(),
        chat_messages: Vec::new(),
        chat_interval_secs: 15,
        schematic_path: String::new(),
    }
}

#[tokio::test]
async fn e2e_limbo_status_and_ping() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = Arc::new(LimboState::new(test_limbo_config(
        LimboForwardingMode::None,
    )));
    let server_state = Arc::clone(&state);
    tokio::spawn(async move {
        let (sock, peer) = listener.accept().await.unwrap();
        handle_connection(sock, peer, server_state).await;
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
    assert!(resp.json.contains("Limbo Test"));

    send_packet(&mut client, &PingRequest { timestamp: 42 })
        .await
        .unwrap();
    let pong: PongResponse = read_typed_packet(&mut client, &mut buf, 65536)
        .await
        .unwrap();
    assert_eq!(pong.timestamp, 42);
}

#[tokio::test]
async fn e2e_limbo_rejects_invalid_modern_forwarding() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = Arc::new(LimboState::with_registry_provider(
        test_limbo_config(LimboForwardingMode::Modern),
        Some(Arc::new(
            rad_core::registry_provider::SyntheticFixtureRegistryProvider::minimal_valid(),
        )),
    ));
    let server_state = Arc::clone(&state);
    tokio::spawn(async move {
        let (sock, peer) = listener.accept().await.unwrap();
        handle_connection(sock, peer, server_state).await;
    });

    let mut client = TcpStream::connect(addr).await.unwrap();
    let uuid = offline_player_uuid("BadProxy");
    send_packet(
        &mut client,
        &Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "localhost".into(),
            server_port: addr.port(),
            next_state: ConnectionState::Login,
        },
    )
    .await
    .unwrap();
    send_packet(
        &mut client,
        &LoginStart {
            username: "BadProxy".into(),
            player_uuid: uuid,
        },
    )
    .await
    .unwrap();

    let mut buf = BytesMut::new();
    let req: LoginPluginRequest = read_typed_packet(&mut client, &mut buf, 65536)
        .await
        .unwrap();
    let bad_payload = encode_velocity_forwarding(
        &ForwardingData {
            address: "127.0.0.1".into(),
            uuid,
            username: "BadProxy".into(),
            properties: Vec::new(),
        },
        b"wrong-secret",
    )
    .unwrap();
    send_packet(
        &mut client,
        &LoginPluginResponse {
            message_id: req.message_id,
            successful: true,
            data: bad_payload,
        },
    )
    .await
    .unwrap();

    let disconnect: LoginDisconnect = read_typed_packet(&mut client, &mut buf, 65536)
        .await
        .unwrap();
    assert!(
        disconnect
            .reason_json
            .contains("Invalid Velocity forwarding")
    );
}

#[test]
fn limbo_configuration_tags_work_with_synthetic_provider() {
    use rad_core::packet::configuration::{ConfigUpdateTags, RegistryData};
    use rad_core::registry_provider::SyntheticFixtureRegistryProvider;

    let provider = SyntheticFixtureRegistryProvider::minimal_valid();
    let registries = RegistryData::minimal_vanilla_26_3();
    let tags = ConfigUpdateTags::for_registries_with_provider(&registries, &provider)
        .expect("synthetic provider should build ConfigUpdateTags");
    assert!(
        tags.registries
            .iter()
            .any(|r| r.registry == "minecraft:block")
    );
}

#[tokio::test]
async fn e2e_limbo_refuses_configuration_without_real_tags() {
    use rad_core::packet::configuration::{ConfigUpdateTags, RegistryData};
    use rad_core::registry_provider::{
        BlockRegistryEntry, RegistryProvider, RegistryProviderError, RegistryTagSet, TagDefinition,
        VersionMetadata,
    };

    struct NoTagsProvider;
    impl RegistryProvider for NoTagsProvider {
        fn metadata(&self) -> VersionMetadata {
            VersionMetadata {
                game_version: "0.0-synthetic".into(),
                protocol_version: 0,
                world_data_version: 0,
                source: "synthetic-test".into(),
                is_synthetic_fixture: true,
            }
        }
        fn block_by_name(&self, _name: &str) -> Option<BlockRegistryEntry> {
            None
        }
        fn block_by_state(&self, _state: u16) -> Option<BlockRegistryEntry> {
            None
        }
        fn item_by_name(&self, _name: &str) -> Option<i32> {
            None
        }
        fn item_name_by_id(&self, _id: i32) -> Option<&str> {
            None
        }
        fn entity_by_name(&self, _name: &str) -> Option<i32> {
            None
        }
        fn menu_by_name(&self, _name: &str) -> Option<i32> {
            None
        }
        fn block_tags(&self) -> Result<Vec<TagDefinition>, RegistryProviderError> {
            Err(RegistryProviderError::MissingData(
                "block tags not packaged".into(),
            ))
        }
        fn item_tags(&self) -> Result<Vec<TagDefinition>, RegistryProviderError> {
            Err(RegistryProviderError::MissingData(
                "item tags not packaged".into(),
            ))
        }
        fn core_registry_tags(&self) -> Result<Vec<RegistryTagSet>, RegistryProviderError> {
            Err(RegistryProviderError::MissingData(
                "core tags not packaged".into(),
            ))
        }
    }

    let registries = RegistryData::minimal_vanilla_26_3();
    let err =
        ConfigUpdateTags::for_registries_with_provider(&registries, &NoTagsProvider).unwrap_err();
    assert!(matches!(err, RegistryProviderError::MissingData(_)));
}

#[tokio::test]
async fn e2e_limbo_malformed_frame_and_reload() {
    use rad_core::prelude::Encode;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = Arc::new(LimboState::new(test_limbo_config(
        LimboForwardingMode::None,
    )));
    let server_state = Arc::clone(&state);
    tokio::spawn(async move {
        loop {
            let Ok((sock, peer)) = listener.accept().await else {
                break;
            };
            let st = Arc::clone(&server_state);
            tokio::spawn(async move {
                handle_connection(sock, peer, st).await;
            });
        }
    });

    // 1. Send malformed oversized frame length -> server closes cleanly.
    let mut bad_client = TcpStream::connect(addr).await.unwrap();
    let mut bad_bytes = BytesMut::new();
    VarInt(999_999_999).encode(&mut bad_bytes).unwrap();
    bad_client.write_all(&bad_bytes).await.unwrap();
    let mut drain = [0u8; 64];
    let n = bad_client.read(&mut drain).await.unwrap();
    assert_eq!(n, 0);

    // 2. Reload config from disk -> new MOTD is served on next status ping.
    let dir = std::env::temp_dir().join("radlimbo_reload_e2e");
    let _ = std::fs::create_dir_all(&dir);
    let cfg_path = dir.join("limbo.properties");
    std::fs::write(&cfg_path, "motd=Reloaded Limbo!\nmax-players=42\n").unwrap();
    state.reload_from_disk(&cfg_path).unwrap();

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
    assert!(resp.json.contains("Reloaded Limbo!"));

    let _ = std::fs::remove_file(&cfg_path);
    let _ = std::fs::remove_dir(&dir);
}

#[test]
fn rich_waiting_config_parses_with_defaults() {
    let file = crate::config::LimboConfigFile::default();
    assert_eq!(file.bossbar_color, "yellow");
    assert_eq!(file.bossbar_style, "progress");
    assert_eq!(file.chat_interval_secs, 15);
    assert!(file.schematic_path.is_empty());
}

#[test]
fn prebaked_chunk_cache_stores_and_reuses_encoded_chunks() {
    let cache = PrebakedChunkCache::default();
    assert!(cache.is_empty());
    cache.insert(0, 0, bytes::Bytes::from_static(b"chunk-0-0"));
    assert_eq!(cache.len(), 1);
    assert_eq!(
        cache.get(0, 0),
        Some(bytes::Bytes::from_static(b"chunk-0-0"))
    );
    assert_eq!(cache.get(1, 0), None);
}

#[test]
fn limbo_radon_gate_blocks_until_authenticated() {
    assert_eq!(
        LimboRadonGate::capabilities(),
        rad_api::v1::capabilities::LIMBO
    );
    let gate = LimboRadonGate::default();
    assert!(!gate.is_authenticated("PI3AHUHA"));
    gate.mark_authenticated("pi3ahuha");
    assert!(gate.is_authenticated("PI3AHUHA"));
}
