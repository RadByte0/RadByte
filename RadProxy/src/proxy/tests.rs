use std::collections::HashMap;
use std::time::Duration;

use tokio::net::TcpListener;

use super::*;

fn test_play_login() -> rad_core::packet::play::PlayLogin {
    rad_core::packet::play::PlayLogin {
        entity_id: 1,
        is_hardcore: false,
        dimension_names: vec!["minecraft:overworld".into()],
        max_players: VarInt(20),
        view_distance: VarInt(2),
        simulation_distance: VarInt(2),
        reduced_debug_info: false,
        enable_respawn_screen: true,
        do_limited_crafting: false,
        dimension_type: VarInt(0),
        dimension_name: "minecraft:overworld".into(),
        hashed_seed: 0,
        game_mode: 0,
        previous_game_mode: -1,
        is_debug: false,
        is_flat: true,
        portal_cooldown: VarInt(0),
        sea_level: VarInt(64),
        online_mode: false,
        enforces_secure_chat: false,
    }
}

fn test_config(backend_addr: Option<SocketAddr>, forwarding_mode: ForwardingMode) -> ProxyConfig {
    ProxyConfig {
        config_version: 1,
        worker_threads: None,
        hold: Default::default(),
        ping: Default::default(),
        restart_disconnect_reasons: vec![
            "Server closed".into(),
            "Server is restarting".into(),
            "Stopping the server".into(),
            "Server shutting down".into(),
            "Proxy restarting".into(),
            "Сервер рестартится".into(),
        ],
        hold_on_unexpected_eof: true,
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        backend_addr,
        servers: HashMap::new(),
        try_servers: Vec::new(),
        forced_hosts: HashMap::new(),
        haproxy_protocol: false,
        haproxy_trusted_proxies: std::collections::HashSet::new(),
        haproxy_allow_untrusted: false,
        forwarding_mode,
        forwarding_secret: b"test-secret-key".to_vec(),
        online_mode: false,
        motd: TextComponent::text("Test Proxy"),
        motds: Vec::new(),
        favicon: None,
        max_players: 100,
        enforce_max_players: false,
        ping_passthrough: PingPassthroughMode::None,
        sample_players_in_ping: false,
        handshake_timeout: Duration::from_secs(2),
        connect_timeout: Duration::from_secs(2),
        max_packet_size: 64 * 1024,
        max_connections_per_ip: 16,
        rate_limit_per_sec: 50,
        kick_existing_players: true,
        whitelist_enabled: false,
        maintenance_mode: false,
        maintenance_motd: String::new(),
        maintenance_kick_message: String::new(),
        discord_webhook_url: String::new(),
        notify_backend_down: true,
        notify_updates: true,
        notify_rate_limit: true,
        restart_motd: String::new(),
        limbo_server: String::new(),
        limbo_after_secs: 20,
        whitelist: std::collections::HashSet::new(),
        banned_players: std::collections::HashSet::new(),
        banned_ips: std::collections::HashSet::new(),
        admins: std::collections::HashSet::new(),
        restricted_servers: HashMap::new(),
        metrics_bind_addr: None,
        metrics_token: None,
        log_player_connections: true,
        log_command_executions: true,
        radons_dir: "radons".into(),
        radonfigs_dir: "radonfigs".into(),
        load_balance_strategy: LoadBalanceStrategy::LeastPlayers,
        server_groups: HashMap::new(),
        bungeecord_messaging: true,
        backend_privileged_actions: false,
        proxy_brand: Some("RadProxy".into()),
        seamless_restart: false,
        seamless_restart_timeout_secs: 5,
        seamless_restart_poll_ms: 100,
        seamless_restart_freeze: true,
        seamless_restart_message: "Server is restarting, please wait...".into(),
        reconnect_mode: crate::config::ReconnectMode::Seamless,
        reconnect_transcript_max_bytes: 65_536,
        transfer_on_restart: false,
        transfer_host: None,
        transfer_port: None,
        auto_return_from_fallback: false,
        read_timeout: Some(Duration::from_secs(30)),
        prevent_client_proxy_connections: false,
        announce_forge: false,
        compression_threshold: -1,
        compression_level: -1,
        tcp_fast_open: false,
        query_enabled: false,
        query_port: 25577,
        query_map: "RadProxy".into(),
        query_show_plugins: false,
        seamless_restart_bossbar: true,
    }
}

#[tokio::test]
async fn e2e_status_and_ping() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = Arc::new(ProxyState::new(
        test_config(None, ForwardingMode::None),
        RadonManager::new(),
        None,
    ));

    let server_state = Arc::clone(&state);
    tokio::spawn(async move {
        let (stream, peer) = listener.accept().await.unwrap();
        handle_connection(stream, peer, server_state).await;
    });

    let mut client = TcpStream::connect(addr).await.unwrap();
    let mut out = BytesMut::new();
    encode_packet(
        &Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "localhost".into(),
            server_port: addr.port(),
            next_state: ConnectionState::Status,
        },
        &mut out,
    )
    .unwrap();
    encode_packet(&StatusRequest, &mut out).unwrap();
    encode_packet(&PingRequest { timestamp: 777_123 }, &mut out).unwrap();
    client.write_all(&out).await.unwrap();

    let mut in_buf = BytesMut::new();
    let status_frame = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap();
    let status: StatusResponse = status_frame.decode_as().unwrap();
    let payload = status.parse_payload().unwrap();
    assert_eq!(payload.version.protocol, PROTOCOL_VERSION);

    let pong_frame = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap();
    let pong: PongResponse = pong_frame.decode_as().unwrap();
    assert_eq!(pong.timestamp, 777_123);
}

#[tokio::test]
async fn e2e_velocity_modern_forwarding() {
    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();

    // Spawn mock backend that requests velocity:player_info and verifies HMAC.
    let backend_task = tokio::spawn(async move {
        let (mut sock, _) = backend_listener.accept().await.unwrap();
        let mut buf = BytesMut::new();
        let hs = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<Handshake>()
            .unwrap();
        assert_eq!(hs.next_state, ConnectionState::Login);

        let login = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<LoginStart>()
            .unwrap();
        assert_eq!(login.username, "RadTester");

        let mut out = BytesMut::new();
        encode_packet(
            &LoginPluginRequest {
                message_id: VarInt(1),
                channel: VELOCITY_FORWARDING_CHANNEL.into(),
                data: Vec::new(),
            },
            &mut out,
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();

        let resp = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<LoginPluginResponse>()
            .unwrap();
        assert!(resp.successful);
        let fwd = decode_velocity_forwarding(&resp.data, b"test-secret-key").unwrap();
        assert_eq!(fwd.username, "RadTester");
        assert_eq!(fwd.address, "127.0.0.1");

        out.clear();
        encode_packet(
            &LoginSuccess {
                uuid: fwd.uuid,
                username: fwd.username,
                properties: Vec::new(),
                session_id: Uuid::nil(),
            },
            &mut out,
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();
    });

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let state = Arc::new(ProxyState::new(
        test_config(Some(backend_addr), ForwardingMode::Modern),
        RadonManager::new(),
        None,
    ));
    let server_state = Arc::clone(&state);
    tokio::spawn(async move {
        let (stream, peer) = proxy_listener.accept().await.unwrap();
        handle_connection(stream, peer, server_state).await;
    });

    let mut client = TcpStream::connect(proxy_addr).await.unwrap();
    let mut out = BytesMut::new();
    encode_packet(
        &Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "localhost".into(),
            server_port: proxy_addr.port(),
            next_state: ConnectionState::Login,
        },
        &mut out,
    )
    .unwrap();
    encode_packet(
        &LoginStart {
            username: "RadTester".into(),
            player_uuid: offline_player_uuid("RadTester"),
        },
        &mut out,
    )
    .unwrap();
    client.write_all(&out).await.unwrap();

    let mut in_buf = BytesMut::new();
    let success = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<LoginSuccess>()
        .unwrap();
    assert_eq!(success.username, "RadTester");

    backend_task.await.unwrap();
}

#[test]
fn parses_proxy_chat_commands() {
    let mut out = BytesMut::new();
    for alias in ["rp reload", "radproxy reload"] {
        out.clear();
        encode_packet(
            &ChatCommand {
                command: alias.into(),
            },
            &mut out,
        )
        .unwrap();
        assert!(matches!(
            inspect_proxy_command(&out, None),
            Some(ProxyCommand::RadProxy("reload"))
        ));
    }
    out.clear();
    encode_packet(
        &ChatCommand {
            command: "server".into(),
        },
        &mut out,
    )
    .unwrap();
    assert!(matches!(
        inspect_proxy_command(&out, None),
        Some(ProxyCommand::ServerList)
    ));

    out.clear();
    encode_packet(
        &ChatCommand {
            command: "server survival".into(),
        },
        &mut out,
    )
    .unwrap();
    assert!(matches!(
        inspect_proxy_command(&out, None),
        Some(ProxyCommand::ServerSwitch("survival"))
    ));

    out.clear();
    encode_packet(
        &ChatCommand {
            command: "glist".into(),
        },
        &mut out,
    )
    .unwrap();
    assert!(matches!(
        inspect_proxy_command(&out, None),
        Some(ProxyCommand::Glist)
    ));
}

#[test]
fn parses_signed_chat_command_packets_only_for_proxy_commands() {
    use rad_core::types::Encode as _;

    let signed_frame = |command: &str| {
        let mut body = BytesMut::new();
        VarInt(SIGNED_CHAT_COMMAND_ID).encode(&mut body).unwrap();
        rad_core::types::write_string(&mut body, command, 32767).unwrap();
        // Timestamp, salt, empty argument signatures, last-seen update.
        body.extend_from_slice(&[0u8; 21]);
        let mut frame = BytesMut::new();
        VarInt(body.len() as i32).encode(&mut frame).unwrap();
        frame.extend_from_slice(&body);
        frame
    };

    assert!(matches!(
        inspect_proxy_command(&signed_frame("server survival"), None),
        Some(ProxyCommand::ServerSwitch("survival"))
    ));
    // Backend commands must still be forwarded untouched.
    assert!(inspect_proxy_command(&signed_frame("say hello"), None).is_none());
}

#[test]
fn resolves_initial_and_fallback_servers() {
    let mut cfg = test_config(None, ForwardingMode::None);
    let lobby: SocketAddr = "127.0.0.1:25566".parse().unwrap();
    let survival: SocketAddr = "127.0.0.1:25567".parse().unwrap();
    cfg.servers.insert("lobby".into(), lobby);
    cfg.servers.insert("survival".into(), survival);
    cfg.try_servers = vec!["lobby".into(), "survival".into()];

    let (name, addr) = resolve_initial_server("Player", None, &cfg).unwrap();
    assert_eq!(name.as_deref(), Some("lobby"));
    assert_eq!(addr, lobby);

    let fb = find_fallback_server("Player", Some("lobby"), lobby, &cfg).unwrap();
    assert_eq!(fb, ("survival".to_owned(), survival));
}

#[test]
fn resolves_forced_hosts_and_legacy_forwarding() {
    let mut cfg = test_config(None, ForwardingMode::BungeeGuard);
    let skyblock: SocketAddr = "127.0.0.1:25568".parse().unwrap();
    cfg.servers.insert("skyblock".into(), skyblock);
    cfg.forced_hosts
        .insert("sky.example.com".into(), "skyblock".into());

    let (name, addr) = resolve_forced_host("SKY.EXAMPLE.COM.:25565\0FML3", &cfg).unwrap();
    assert_eq!(name, "skyblock");
    assert_eq!(addr, skyblock);

    let hs = Handshake {
        protocol_version: VarInt(PROTOCOL_VERSION),
        server_address: "sky.example.com\0FML3".into(),
        server_port: 25565,
        next_state: ConnectionState::Login,
    };
    let identity = PlayerIdentity {
        uuid: offline_player_uuid("Steve"),
        username: "Steve".into(),
        properties: Vec::new(),
    };
    let forwarded =
        format_forwarded_handshake(&hs, "10.0.0.5:41234".parse().unwrap(), &identity, &cfg);
    assert!(forwarded.server_address.contains("10.0.0.5"));
    assert!(forwarded.server_address.contains("bungeeguard-token"));
    assert!(forwarded.server_address.contains("test-secret-key"));
}

#[test]
fn load_balances_server_groups() {
    let mut cfg = test_config(None, ForwardingMode::None);
    let l1: SocketAddr = "127.0.0.1:25566".parse().unwrap();
    let l2: SocketAddr = "127.0.0.1:25567".parse().unwrap();
    cfg.servers.insert("lobby-1".into(), l1);
    cfg.servers.insert("lobby-2".into(), l2);
    cfg.server_groups
        .insert("lobby".into(), vec!["lobby-1".into(), "lobby-2".into()]);

    let state = ProxyState::new(cfg.clone(), RadonManager::new(), None);
    state.increment_server_player("lobby-1");
    state.increment_server_player("lobby-1");
    let (picked, addr) = state.resolve_named_target("lobby", &cfg).unwrap();
    assert_eq!(picked, "lobby-2");
    assert_eq!(addr, l2);
}

#[tokio::test]
async fn e2e_play_brand_commands_and_bungeecord_switch() {
    use super::plugin_msg::{encode_brand_payload, write_bungee_utf};
    use rad_core::packet::configuration::{
        AcknowledgeFinishConfiguration, ConfigClientboundPluginMessage,
    };
    use rad_core::packet::play::{
        ConfigurationAcknowledged, DeclareCommands, PlayClientboundPluginMessage,
        StartConfiguration,
    };

    let lobby_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let lobby_addr = lobby_listener.local_addr().unwrap();
    let survival_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let survival_addr = survival_listener.local_addr().unwrap();
    let (_login_done_tx, _login_done_rx) = tokio::sync::oneshot::channel::<()>();

    let lobby_task = tokio::spawn(async move {
        let (mut sock, _) = lobby_listener.accept().await.unwrap();
        let mut buf = BytesMut::new();
        let hs = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<Handshake>()
            .unwrap();
        assert_eq!(hs.next_state, ConnectionState::Login);
        let login = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<LoginStart>()
            .unwrap();
        assert_eq!(login.username, "Switcher");

        let mut out = BytesMut::new();
        encode_packet(
            &LoginSuccess {
                uuid: login.player_uuid,
                username: login.username,
                properties: Vec::new(),
                session_id: Uuid::nil(),
            },
            &mut out,
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();

        let _ = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<rad_core::packet::login::LoginAcknowledged>()
            .unwrap();

        out.clear();
        encode_packet(
            &ConfigClientboundPluginMessage {
                channel: "minecraft:brand".into(),
                data: encode_brand_payload("vanilla"),
            },
            &mut out,
        )
        .unwrap();
        encode_packet(
            &rad_core::packet::configuration::FinishConfiguration,
            &mut out,
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();

        let ack = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<AcknowledgeFinishConfiguration>()
            .unwrap();
        out.clear();
        encode_packet_with_compression(&test_play_login(), &mut out, None).unwrap();
        sock.write_all(&out).await.unwrap();
        let _ = ack;

        let mut bungee_data = BytesMut::new();
        write_bungee_utf(&mut bungee_data, "Connect");
        write_bungee_utf(&mut bungee_data, "survival");
        out.clear();
        encode_packet(
            &PlayClientboundPluginMessage {
                channel: "bungeecord:main".into(),
                data: bungee_data.to_vec(),
            },
            &mut out,
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();
    });

    let survival_task = tokio::spawn(async move {
        let (mut sock, _) = survival_listener.accept().await.unwrap();
        let mut buf = BytesMut::new();
        let hs = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<Handshake>()
            .unwrap();
        assert_eq!(hs.next_state, ConnectionState::Login);
        let login = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<LoginStart>()
            .unwrap();
        assert_eq!(login.username, "Switcher");

        let mut out = BytesMut::new();
        encode_packet(
            &LoginSuccess {
                uuid: login.player_uuid,
                username: login.username,
                properties: Vec::new(),
                session_id: Uuid::nil(),
            },
            &mut out,
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();

        let _ = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<rad_core::packet::login::LoginAcknowledged>()
            .unwrap();
    });

    let mut cfg = test_config(Some(lobby_addr), ForwardingMode::None);
    cfg.servers.insert("survival".into(), survival_addr);
    cfg.proxy_brand = Some("RadProxy".into());

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let state = Arc::new(ProxyState::new(cfg, RadonManager::new(), None));
    let server_state = Arc::clone(&state);
    tokio::spawn(async move {
        let (stream, peer) = proxy_listener.accept().await.unwrap();
        handle_connection(stream, peer, server_state).await;
    });

    let mut client = TcpStream::connect(proxy_addr).await.unwrap();
    let mut out = BytesMut::new();
    encode_packet(
        &Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "localhost".into(),
            server_port: proxy_addr.port(),
            next_state: ConnectionState::Login,
        },
        &mut out,
    )
    .unwrap();
    encode_packet(
        &LoginStart {
            username: "Switcher".into(),
            player_uuid: offline_player_uuid("Switcher"),
        },
        &mut out,
    )
    .unwrap();
    client.write_all(&out).await.unwrap();

    let mut in_buf = BytesMut::new();
    let success = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<LoginSuccess>()
        .unwrap();
    assert_eq!(success.username, "Switcher");
    let _ = _login_done_tx.send(());

    out.clear();
    encode_packet(&rad_core::packet::login::LoginAcknowledged, &mut out).unwrap();
    client.write_all(&out).await.unwrap();

    let brand_pkt = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<ConfigClientboundPluginMessage>()
        .unwrap();
    assert_eq!(brand_pkt.channel, "minecraft:brand");
    assert_eq!(brand_pkt.data, encode_brand_payload("RadProxy"));

    let _ = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<rad_core::packet::configuration::FinishConfiguration>()
        .unwrap();

    out.clear();
    encode_packet(&AcknowledgeFinishConfiguration, &mut out).unwrap();
    client.write_all(&out).await.unwrap();

    let _ = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<rad_core::packet::play::PlayLogin>()
        .unwrap();

    let cmds = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<DeclareCommands>()
        .unwrap();
    assert!(!cmds.nodes.is_empty());

    let start_cfg = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<StartConfiguration>()
        .unwrap();
    let _ = start_cfg;

    out.clear();
    encode_packet(&ConfigurationAcknowledged, &mut out).unwrap();
    client.write_all(&out).await.unwrap();

    lobby_task.await.unwrap();
    survival_task.await.unwrap();
}

/// Boots a minimal proxy + backend, logs in `AdminUser`, sends `find AdminUser` using
/// the given serverbound command packet id, and returns the proxy's chat reply.
///
/// When `reload_admin_after_connect` is set, the admin entry is added to the config
/// file and hot-reloaded *after* the player is already in Play.
async fn admin_command_reply(packet_id: i32, reload_admin_after_connect: bool) -> Option<String> {
    use rad_core::packet::configuration::{AcknowledgeFinishConfiguration, FinishConfiguration};
    use rad_core::packet::play::{ChatCommand, PlayLogin};
    use rad_core::types::Encode as _;

    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();

    let backend_task = tokio::spawn(async move {
        let (mut sock, _) = backend_listener.accept().await.unwrap();
        let mut buf = BytesMut::new();
        let _ = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap();
        let login = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<LoginStart>()
            .unwrap();
        let mut out = BytesMut::new();
        encode_packet(
            &LoginSuccess {
                uuid: login.player_uuid,
                username: login.username,
                properties: Vec::new(),
                session_id: Uuid::nil(),
            },
            &mut out,
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();
        let _ = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap();
        out.clear();
        encode_packet(&FinishConfiguration, &mut out).unwrap();
        sock.write_all(&out).await.unwrap();
        let _ = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap();
        out.clear();
        encode_packet(&test_play_login(), &mut out).unwrap();
        sock.write_all(&out).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
    });

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let mut cfg = test_config(Some(backend_addr), ForwardingMode::None);
    if !reload_admin_after_connect {
        cfg.admins.insert("adminuser".into());
    }
    let reload_path = std::env::temp_dir().join(format!(
        "radproxy-admin-reload-{}-{}-{}.toml",
        std::process::id(),
        packet_id,
        reload_admin_after_connect
    ));
    let _ = std::fs::remove_file(&reload_path);
    let state = Arc::new(
        ProxyState::new(cfg, RadonManager::new(), None)
            .with_config_path(reload_path.to_string_lossy().into_owned()),
    );
    let server_state = Arc::clone(&state);
    tokio::spawn(async move {
        let (stream, peer) = proxy_listener.accept().await.unwrap();
        handle_connection(stream, peer, server_state).await;
    });

    let mut client = TcpStream::connect(proxy_addr).await.unwrap();
    let mut out = BytesMut::new();
    encode_packet(
        &Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "localhost".into(),
            server_port: proxy_addr.port(),
            next_state: ConnectionState::Login,
        },
        &mut out,
    )
    .unwrap();
    encode_packet(
        &LoginStart {
            username: "AdminUser".into(),
            player_uuid: offline_player_uuid("AdminUser"),
        },
        &mut out,
    )
    .unwrap();
    client.write_all(&out).await.unwrap();

    let mut in_buf = BytesMut::new();
    let _ = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<LoginSuccess>()
        .unwrap();
    out.clear();
    encode_packet(&rad_core::packet::login::LoginAcknowledged, &mut out).unwrap();
    client.write_all(&out).await.unwrap();
    let _ = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<FinishConfiguration>()
        .unwrap();
    out.clear();
    encode_packet(&AcknowledgeFinishConfiguration, &mut out).unwrap();
    client.write_all(&out).await.unwrap();
    let _ = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<PlayLogin>()
        .unwrap();
    let _ = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<DeclareCommands>()
        .unwrap();

    if reload_admin_after_connect {
        std::fs::write(
            &reload_path,
            "config_version = 2\n[network]\nserver_ip = \"127.0.0.1\"\nserver_port = 1\n[servers.server]\nip = \"127.0.0.1\"\nport = 25566\n[security]\nadmins = [\"AdminUser\"]\n",
        )
        .unwrap();
        state
            .reload(&reload_path.to_string_lossy())
            .expect("admin config reload");
        assert!(state.current_config().admins.contains("adminuser"));
    }

    out.clear();
    if packet_id == ChatCommand::ID {
        encode_packet(
            &ChatCommand {
                command: "find AdminUser".into(),
            },
            &mut out,
        )
        .unwrap();
    } else {
        // Signed command layout: command string, timestamp, salt, argument
        // signatures, last-seen update. The proxy only needs the leading string.
        let mut body = BytesMut::new();
        VarInt(packet_id).encode(&mut body).unwrap();
        rad_core::types::write_string(&mut body, "find AdminUser", 32767).unwrap();
        body.extend_from_slice(&[0u8; 21]);
        VarInt(body.len() as i32).encode(&mut out).unwrap();
        out.extend_from_slice(&body);
    }
    client.write_all(&out).await.unwrap();

    let reply = tokio::time::timeout(
        Duration::from_secs(2),
        read_next_frame(&mut client, &mut in_buf, 65536),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .flatten()
    .and_then(|frame| frame.decode_as::<SystemChatMessage>().ok())
    .map(|chat| format!("{:?}", chat.content));

    let _ = backend_task.await;
    let _ = std::fs::remove_file(&reload_path);
    reply
}

#[tokio::test]
async fn e2e_admin_command_works_for_both_command_packet_ids() {
    for packet_id in [ChatCommand::ID, SIGNED_CHAT_COMMAND_ID] {
        let reply = admin_command_reply(packet_id, false).await;
        let reply = reply.unwrap_or_else(|| {
            panic!("no proxy reply for admin command sent as packet 0x{packet_id:02X}")
        });
        assert!(
            reply.contains("AdminUser"),
            "admin /find was not handled by the proxy for packet 0x{packet_id:02X}: {reply}"
        );
        assert!(
            !reply.to_ascii_lowercase().contains("permission"),
            "admin was denied for packet 0x{packet_id:02X}: {reply}"
        );
    }
}

#[tokio::test]
async fn e2e_admin_command_works_after_config_reload() {
    let reply = admin_command_reply(ChatCommand::ID, true)
        .await
        .expect("no proxy reply for admin command after reload");
    assert!(
        reply.contains("AdminUser"),
        "admin /find was not handled after reload: {reply}"
    );
    assert!(
        !reply.to_ascii_lowercase().contains("permission"),
        "admin was denied after reload: {reply}"
    );
}

#[tokio::test]
async fn e2e_play_disconnect_moves_to_fallback() {
    use rad_core::nbt::NbtTag;
    use rad_core::packet::configuration::AcknowledgeFinishConfiguration;
    use rad_core::packet::play::{
        ConfigurationAcknowledged, DeclareCommands, PlayDisconnect, StartConfiguration,
        SystemChatMessage,
    };

    let lobby_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let lobby_addr = lobby_listener.local_addr().unwrap();
    let fallback_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fallback_addr = fallback_listener.local_addr().unwrap();

    let lobby_task = tokio::spawn(async move {
        let (mut sock, _) = lobby_listener.accept().await.unwrap();
        let mut buf = BytesMut::new();
        let _ = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<Handshake>()
            .unwrap();
        let login = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<LoginStart>()
            .unwrap();

        let mut out = BytesMut::new();
        encode_packet(
            &LoginSuccess {
                uuid: login.player_uuid,
                username: login.username,
                properties: Vec::new(),
                session_id: Uuid::nil(),
            },
            &mut out,
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();

        let _ = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<rad_core::packet::login::LoginAcknowledged>()
            .unwrap();

        out.clear();
        encode_packet(
            &rad_core::packet::configuration::FinishConfiguration,
            &mut out,
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();

        let _ = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<AcknowledgeFinishConfiguration>()
            .unwrap();
        out.clear();
        encode_packet_with_compression(&test_play_login(), &mut out, None).unwrap();
        sock.write_all(&out).await.unwrap();

        out.clear();
        encode_packet(
            &PlayDisconnect {
                reason: NbtTag::String("Maintenance".into()),
            },
            &mut out,
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();
        // The backend remains reachable and answers Status Ping: a normal kick must not trigger a restart hold.
        let deadline = tokio::time::Instant::now() + Duration::from_millis(600);
        while let Ok(Ok((mut probe_sock, _))) =
            tokio::time::timeout_at(deadline, lobby_listener.accept()).await
        {
            let mut pbuf = BytesMut::new();
            let _ = read_next_frame(&mut probe_sock, &mut pbuf, 65536).await;
            let mut pout = BytesMut::new();
            let resp = rad_core::packet::status::StatusResponse {
                json: r#"{"version":{"name":"26.3","protocol":777},"players":{"max":100,"online":0},"description":{"text":"ok"}}"#.to_owned(),
            };
            let _ = encode_packet(&resp, &mut pout);
            let _ = probe_sock.write_all(&pout).await;
        }
    });

    let fallback_task = tokio::spawn(async move {
        let (mut sock, mut buf, _hs) = loop {
            let (mut s, _) = fallback_listener.accept().await.unwrap();
            let mut b = BytesMut::new();
            if let Ok(Some(frame)) = read_next_frame(&mut s, &mut b, 65536).await
                && let Ok(hs) = frame.decode_as::<Handshake>()
            {
                break (s, b, hs);
            }
        };
        let login = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<LoginStart>()
            .unwrap();

        let mut out = BytesMut::new();
        encode_packet(
            &LoginSuccess {
                uuid: login.player_uuid,
                username: login.username,
                properties: Vec::new(),
                session_id: Uuid::nil(),
            },
            &mut out,
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();

        let _ = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<rad_core::packet::login::LoginAcknowledged>()
            .unwrap();

        out.clear();
        encode_packet(
            &rad_core::packet::configuration::FinishConfiguration,
            &mut out,
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();

        let _ = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<AcknowledgeFinishConfiguration>()
            .unwrap();
        out.clear();
        encode_packet_with_compression(&test_play_login(), &mut out, None).unwrap();
        sock.write_all(&out).await.unwrap();
    });

    let mut cfg = test_config(Some(lobby_addr), ForwardingMode::None);
    cfg.servers.insert("fallback".into(), fallback_addr);
    cfg.try_servers = vec!["lobby".into(), "fallback".into()];
    cfg.seamless_restart = true;

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let state = Arc::new(ProxyState::new(cfg, RadonManager::new(), None));
    let server_state = Arc::clone(&state);
    tokio::spawn(async move {
        let (stream, peer) = proxy_listener.accept().await.unwrap();
        handle_connection(stream, peer, server_state).await;
    });

    let mut client = TcpStream::connect(proxy_addr).await.unwrap();
    let mut out = BytesMut::new();
    encode_packet(
        &Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "localhost".into(),
            server_port: proxy_addr.port(),
            next_state: ConnectionState::Login,
        },
        &mut out,
    )
    .unwrap();
    encode_packet(
        &LoginStart {
            username: "FallbackUser".into(),
            player_uuid: offline_player_uuid("FallbackUser"),
        },
        &mut out,
    )
    .unwrap();
    client.write_all(&out).await.unwrap();

    let mut in_buf = BytesMut::new();
    let success = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<LoginSuccess>()
        .unwrap();
    assert_eq!(success.username, "FallbackUser");

    out.clear();
    encode_packet(&rad_core::packet::login::LoginAcknowledged, &mut out).unwrap();
    client.write_all(&out).await.unwrap();

    let _ = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<rad_core::packet::configuration::FinishConfiguration>()
        .unwrap();

    out.clear();
    encode_packet(&AcknowledgeFinishConfiguration, &mut out).unwrap();
    client.write_all(&out).await.unwrap();

    let _ = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<rad_core::packet::play::PlayLogin>()
        .unwrap();

    let _ = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<DeclareCommands>()
        .unwrap();

    let _ = tokio::time::timeout(
        Duration::from_millis(600),
        read_next_frame(&mut client, &mut in_buf, 65536),
    )
    .await
    .expect("an ordinary kick should switch promptly")
    .unwrap()
    .unwrap()
    .decode_as::<StartConfiguration>()
    .unwrap();

    out.clear();
    encode_packet(&ConfigurationAcknowledged, &mut out).unwrap();
    client.write_all(&out).await.unwrap();

    let _ = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<rad_core::packet::configuration::FinishConfiguration>()
        .unwrap();

    out.clear();
    encode_packet(&AcknowledgeFinishConfiguration, &mut out).unwrap();
    client.write_all(&out).await.unwrap();

    let _ = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<rad_core::packet::play::PlayLogin>()
        .unwrap();

    let _ = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<DeclareCommands>()
        .unwrap();

    let chat = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<SystemChatMessage>()
        .unwrap();
    let NbtTag::String(text) = chat.content else {
        panic!("expected string chat message, got {:?}", chat.content);
    };
    assert!(text.contains("Maintenance"), "unexpected chat text: {text}");

    lobby_task.await.unwrap();
    fallback_task.await.unwrap();
}

#[tokio::test]
async fn e2e_initial_login_acknowledged_stays_in_configuration_and_merges_commands() {
    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();

    let backend_task = tokio::spawn(async move {
        let (mut sock, _) = backend_listener.accept().await.unwrap();
        let mut buf = BytesMut::new();
        let _ = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap();
        let login = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<LoginStart>()
            .unwrap();

        let mut out = BytesMut::new();
        encode_packet(
            &LoginSuccess {
                uuid: login.player_uuid,
                username: login.username,
                properties: Vec::new(),
                session_id: Uuid::nil(),
            },
            &mut out,
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();

        let _ = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<rad_core::packet::login::LoginAcknowledged>()
            .unwrap();

        out.clear();
        encode_packet(
            &rad_core::packet::configuration::ConfigClientboundPluginMessage {
                channel: "minecraft:brand".into(),
                data: encode_brand_payload("vanilla"),
            },
            &mut out,
        )
        .unwrap();
        encode_packet(
            &rad_core::packet::configuration::FinishConfiguration,
            &mut out,
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();

        let _ = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<AcknowledgeFinishConfiguration>()
            .unwrap();

        out.clear();
        tokio::time::sleep(Duration::from_millis(150)).await;
        encode_packet(&test_play_login(), &mut out).unwrap();
        let backend_cmds = DeclareCommands {
            nodes: vec![
                rad_core::packet::play::CommandNode::root(vec![VarInt(1)]),
                rad_core::packet::play::CommandNode::literal("tps", true, vec![]),
            ],
            root_index: VarInt(0),
        };
        encode_packet(&backend_cmds, &mut out).unwrap();
        sock.write_all(&out).await.unwrap();
    });

    let mut cfg = test_config(Some(backend_addr), ForwardingMode::None);
    cfg.proxy_brand = Some("RadProxy-Test".into());
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let state = Arc::new(ProxyState::new(cfg, RadonManager::new(), None));
    let server_state = Arc::clone(&state);
    tokio::spawn(async move {
        let (stream, peer) = proxy_listener.accept().await.unwrap();
        handle_connection(stream, peer, server_state).await;
    });

    let mut client = TcpStream::connect(proxy_addr).await.unwrap();
    let mut out = BytesMut::new();
    encode_packet(
        &Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "localhost".into(),
            server_port: proxy_addr.port(),
            next_state: ConnectionState::Login,
        },
        &mut out,
    )
    .unwrap();
    encode_packet(
        &LoginStart {
            username: "ConfigCheck".into(),
            player_uuid: offline_player_uuid("ConfigCheck"),
        },
        &mut out,
    )
    .unwrap();
    client.write_all(&out).await.unwrap();

    let mut in_buf = BytesMut::new();
    let _ = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<LoginSuccess>()
        .unwrap();

    out.clear();
    encode_packet(&rad_core::packet::login::LoginAcknowledged, &mut out).unwrap();
    client.write_all(&out).await.unwrap();

    // Must receive rewritten minecraft:brand and FinishConfiguration — NOT DeclareCommands!
    let brand_pkt = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<rad_core::packet::configuration::ConfigClientboundPluginMessage>()
        .unwrap();
    assert_eq!(brand_pkt.channel, "minecraft:brand");
    assert_eq!(brand_pkt.data, encode_brand_payload("RadProxy-Test"));

    let _ = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<rad_core::packet::configuration::FinishConfiguration>()
        .unwrap();

    out.clear();
    encode_packet(&AcknowledgeFinishConfiguration, &mut out).unwrap();
    client.write_all(&out).await.unwrap();

    // The proxy must not send any Play packet until the backend sends Play Login.
    assert!(
        tokio::time::timeout(
            Duration::from_millis(50),
            read_next_frame(&mut client, &mut in_buf, 65536)
        )
        .await
        .is_err()
    );
    let _ = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<rad_core::packet::play::PlayLogin>()
        .unwrap();
    // The proxy command tree follows Play Login, then merges the backend tree.
    let mut saw_merged = false;
    for _ in 0..2 {
        let cmds = read_next_frame(&mut client, &mut in_buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<DeclareCommands>()
            .unwrap();
        let has_tps = cmds.nodes.iter().any(|n| {
            matches!(
                &n.kind,
                rad_core::packet::play::CommandNodeKind::Literal { name } if name == "tps"
            )
        });
        let has_server = cmds.nodes.iter().any(|n| {
            matches!(
                &n.kind,
                rad_core::packet::play::CommandNodeKind::Literal { name } if name == "server"
            )
        });
        if has_tps && has_server {
            saw_merged = true;
            break;
        }
    }
    assert!(
        saw_merged,
        "expected merged DeclareCommands with both tps and server"
    );

    backend_task.await.unwrap();
}

#[tokio::test]
async fn e2e_server_switch_compression_transcoding_and_fragmented_frames() {
    let srv1_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let srv1_addr = srv1_listener.local_addr().unwrap();
    let srv2_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let srv2_addr = srv2_listener.local_addr().unwrap();

    let client_comp = Some(CompressionConfig::new(8));

    let srv1_task = tokio::spawn(async move {
        let (mut sock, _) = srv1_listener.accept().await.unwrap();
        let mut buf = BytesMut::new();
        let _ = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap();
        let login = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<LoginStart>()
            .unwrap();

        let mut out = BytesMut::new();
        encode_packet(
            &SetCompression {
                threshold: VarInt(8),
            },
            &mut out,
        )
        .unwrap();
        encode_packet_with_compression(
            &LoginSuccess {
                uuid: login.player_uuid,
                username: login.username,
                properties: Vec::new(),
                session_id: Uuid::nil(),
            },
            &mut out,
            Some(8),
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();

        let _ = read_next_frame_with_compression(&mut sock, &mut buf, 65536, client_comp)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<rad_core::packet::login::LoginAcknowledged>()
            .unwrap();

        out.clear();
        encode_packet_with_compression(
            &rad_core::packet::configuration::FinishConfiguration,
            &mut out,
            Some(8),
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();

        let _ = read_next_frame_with_compression(&mut sock, &mut buf, 65536, client_comp)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<AcknowledgeFinishConfiguration>()
            .unwrap();
        out.clear();
        encode_packet_with_compression(&test_play_login(), &mut out, Some(8)).unwrap();
        sock.write_all(&out).await.unwrap();

        // Keep socket open briefly while client sends compressed `/server srv2`.
        tokio::time::sleep(Duration::from_millis(100)).await;
    });

    // Backend 2 uses NO compression (None) while client keeps threshold=8!
    let srv2_task = tokio::spawn(async move {
        let (mut sock, _) = srv2_listener.accept().await.unwrap();
        let mut buf = BytesMut::new();
        let _ = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap();
        let login = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<LoginStart>()
            .unwrap();

        let mut out = BytesMut::new();
        encode_packet(
            &LoginSuccess {
                uuid: login.player_uuid,
                username: login.username,
                properties: Vec::new(),
                session_id: Uuid::nil(),
            },
            &mut out,
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();

        let _ = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<rad_core::packet::login::LoginAcknowledged>()
            .unwrap();

        out.clear();
        encode_packet(
            &rad_core::packet::configuration::FinishConfiguration,
            &mut out,
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();

        let _ = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<AcknowledgeFinishConfiguration>()
            .unwrap();
        out.clear();
        encode_packet_with_compression(&test_play_login(), &mut out, None).unwrap();
        sock.write_all(&out).await.unwrap();

        // Send a fragmented SystemChatMessage across two TCP writes.
        out.clear();
        encode_packet(
            &SystemChatMessage {
                content: NbtTag::String("Welcome to uncompressed srv2!".into()),
                overlay: false,
            },
            &mut out,
        )
        .unwrap();
        let split = out.len() / 2;
        sock.write_all(&out[..split]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        sock.write_all(&out[split..]).await.unwrap();
    });

    let mut cfg = test_config(Some(srv1_addr), ForwardingMode::None);
    cfg.servers.insert("srv2".into(), srv2_addr);
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let state = Arc::new(ProxyState::new(cfg, RadonManager::new(), None));
    let server_state = Arc::clone(&state);
    tokio::spawn(async move {
        let (stream, peer) = proxy_listener.accept().await.unwrap();
        handle_connection(stream, peer, server_state).await;
    });

    let mut client = TcpStream::connect(proxy_addr).await.unwrap();
    let mut out = BytesMut::new();
    encode_packet(
        &Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "localhost".into(),
            server_port: proxy_addr.port(),
            next_state: ConnectionState::Login,
        },
        &mut out,
    )
    .unwrap();
    encode_packet(
        &LoginStart {
            username: "CompUser".into(),
            player_uuid: offline_player_uuid("CompUser"),
        },
        &mut out,
    )
    .unwrap();
    client.write_all(&out).await.unwrap();

    let mut in_buf = BytesMut::new();
    let set_comp = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<SetCompression>()
        .unwrap();
    assert_eq!(set_comp.threshold.0, 8);

    let _ = read_next_frame_with_compression(&mut client, &mut in_buf, 65536, client_comp)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<LoginSuccess>()
        .unwrap();

    out.clear();
    encode_packet_with_compression(
        &rad_core::packet::login::LoginAcknowledged,
        &mut out,
        Some(8),
    )
    .unwrap();
    client.write_all(&out).await.unwrap();

    let _ = read_next_frame_with_compression(&mut client, &mut in_buf, 65536, client_comp)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<rad_core::packet::configuration::FinishConfiguration>()
        .unwrap();

    out.clear();
    encode_packet_with_compression(&AcknowledgeFinishConfiguration, &mut out, Some(8)).unwrap();
    client.write_all(&out).await.unwrap();

    let _ = read_next_frame_with_compression(&mut client, &mut in_buf, 65536, client_comp)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<rad_core::packet::play::PlayLogin>()
        .unwrap();

    let _ = read_next_frame_with_compression(&mut client, &mut in_buf, 65536, client_comp)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<DeclareCommands>()
        .unwrap();

    // Send COMPRESSED `/server srv2` (>8 bytes so zlib-compressed!)
    out.clear();
    encode_packet_with_compression(
        &ChatCommand {
            command: "server srv2".into(),
        },
        &mut out,
        Some(8),
    )
    .unwrap();
    client.write_all(&out).await.unwrap();

    let _ = read_next_frame_with_compression(&mut client, &mut in_buf, 65536, client_comp)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<StartConfiguration>()
        .unwrap();

    out.clear();
    encode_packet_with_compression(&ConfigurationAcknowledged, &mut out, Some(8)).unwrap();
    client.write_all(&out).await.unwrap();

    // Receive FinishConfiguration transcoded from uncompressed srv2 -> compressed client!
    let _ = read_next_frame_with_compression(&mut client, &mut in_buf, 65536, client_comp)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<rad_core::packet::configuration::FinishConfiguration>()
        .unwrap();

    out.clear();
    encode_packet_with_compression(&AcknowledgeFinishConfiguration, &mut out, Some(8)).unwrap();
    client.write_all(&out).await.unwrap();

    let _ = read_next_frame_with_compression(&mut client, &mut in_buf, 65536, client_comp)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<rad_core::packet::play::PlayLogin>()
        .unwrap();

    let _ = read_next_frame_with_compression(&mut client, &mut in_buf, 65536, client_comp)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<DeclareCommands>()
        .unwrap();

    // Receive the fragmented SystemChatMessage reassembled & transcoded with compression=8!
    let chat = read_next_frame_with_compression(&mut client, &mut in_buf, 65536, client_comp)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<SystemChatMessage>()
        .unwrap();
    assert_eq!(
        chat.content,
        NbtTag::String("Welcome to uncompressed srv2!".into())
    );

    srv1_task.await.unwrap();
    srv2_task.await.unwrap();
}

#[test]
fn restricted_server_enforced_across_initial_group_and_fallback() {
    let mut cfg = test_config(None, ForwardingMode::None);
    let vip_addr: SocketAddr = "127.0.0.1:25571".parse().unwrap();
    let pub_addr: SocketAddr = "127.0.0.1:25572".parse().unwrap();
    cfg.servers.insert("vip".into(), vip_addr);
    cfg.servers.insert("public".into(), pub_addr);
    cfg.try_servers = vec!["vip".into(), "public".into()];
    cfg.server_groups
        .insert("all".into(), vec!["vip".into(), "public".into()]);
    cfg.restricted_servers
        .insert("vip".into(), ["vipuser".to_owned()].into_iter().collect());

    // Non-VIP skips restricted "vip" on initial, fallback, and group resolution.
    assert_eq!(
        resolve_initial_server("guest", None, &cfg),
        Some((Some("public".into()), pub_addr))
    );
    assert_eq!(
        find_fallback_server("guest", Some("public"), pub_addr, &cfg),
        None
    );

    let state = ProxyState::new(cfg.clone(), RadonManager::new(), None);
    assert_eq!(
        state.resolve_named_target_for_user("guest", "vip", &cfg),
        None
    );
    assert_eq!(
        state.resolve_named_target_for_user("guest", "all", &cfg),
        Some(("public".into(), pub_addr))
    );
    assert_eq!(
        state.resolve_named_target_for_user("vipuser", "vip", &cfg),
        Some(("vip".into(), vip_addr))
    );
}

#[tokio::test]
async fn e2e_haproxy_rejects_untrusted_peer_when_trusted_list_empty() {
    let mut cfg = test_config(None, ForwardingMode::None);
    cfg.haproxy_protocol = true;
    // haproxy_trusted_proxies is empty and haproxy_allow_untrusted is false.

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let state = Arc::new(ProxyState::new(cfg, RadonManager::new(), None));
    let server_state = Arc::clone(&state);
    tokio::spawn(async move {
        let (stream, peer) = proxy_listener.accept().await.unwrap();
        handle_connection(stream, peer, server_state).await;
    });

    let mut client = TcpStream::connect(proxy_addr).await.unwrap();
    client
        .write_all(b"PROXY TCP4 1.2.3.4 127.0.0.1 12345 25565\r\n")
        .await
        .unwrap();
    let mut buf = [0u8; 16];
    let res = client.read(&mut buf).await;
    assert!(
        matches!(res, Ok(0) | Err(_)),
        "untrusted HAProxy peer must be closed immediately, got {res:?}"
    );
}

#[tokio::test]
async fn e2e_forwarding_profiles_none_legacy_bungeeguard() {
    for mode in [
        ForwardingMode::None,
        ForwardingMode::Legacy,
        ForwardingMode::BungeeGuard,
    ] {
        let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let backend_addr = backend_listener.local_addr().unwrap();
        let (addr_tx, addr_rx) = tokio::sync::oneshot::channel::<String>();

        let backend_task = tokio::spawn(async move {
            let (mut sock, _) = backend_listener.accept().await.unwrap();
            let mut buf = BytesMut::new();
            let hs: Handshake = read_next_frame(&mut sock, &mut buf, 65536)
                .await
                .unwrap()
                .unwrap()
                .decode_as()
                .unwrap();
            let _ = addr_tx.send(hs.server_address.clone());
            let login: LoginStart = read_next_frame(&mut sock, &mut buf, 65536)
                .await
                .unwrap()
                .unwrap()
                .decode_as()
                .unwrap();
            let mut out = BytesMut::new();
            encode_packet(
                &LoginSuccess {
                    uuid: login.player_uuid,
                    username: login.username,
                    properties: Vec::new(),
                    session_id: Uuid::from_u128(1),
                },
                &mut out,
            )
            .unwrap();
            sock.write_all(&out).await.unwrap();
        });

        let mut cfg = test_config(Some(backend_addr), mode);
        cfg.forwarding_secret = b"bg-secret-token".to_vec();
        let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = proxy_listener.local_addr().unwrap();
        let state = Arc::new(ProxyState::new(cfg, RadonManager::new(), None));
        let server_state = Arc::clone(&state);
        tokio::spawn(async move {
            let (stream, peer) = proxy_listener.accept().await.unwrap();
            handle_connection(stream, peer, server_state).await;
        });

        let mut client = TcpStream::connect(proxy_addr).await.unwrap();
        let mut out = BytesMut::new();
        encode_packet(
            &Handshake {
                protocol_version: VarInt(PROTOCOL_VERSION),
                server_address: "play.example.com".into(),
                server_port: proxy_addr.port(),
                next_state: ConnectionState::Login,
            },
            &mut out,
        )
        .unwrap();
        encode_packet(
            &LoginStart {
                username: "ModeTester".into(),
                player_uuid: Uuid::from_u128(0x5555),
            },
            &mut out,
        )
        .unwrap();
        client.write_all(&out).await.unwrap();

        let mut in_buf = BytesMut::new();
        let frame = read_next_frame(&mut client, &mut in_buf, 65536)
            .await
            .unwrap()
            .unwrap();
        let ls: LoginSuccess = frame.decode_as().unwrap();
        assert_eq!(ls.username, "ModeTester");

        let forwarded_addr = addr_rx.await.unwrap();
        match mode {
            ForwardingMode::None => assert_eq!(forwarded_addr, "play.example.com"),
            ForwardingMode::Legacy => {
                let parts: Vec<&str> = forwarded_addr.split('\0').collect();
                assert_eq!(parts.len(), 3);
                assert_eq!(parts[0], "play.example.com");
                assert!(Uuid::parse_str(parts[2]).is_ok());
            }
            ForwardingMode::BungeeGuard => {
                let parts: Vec<&str> = forwarded_addr.split('\0').collect();
                assert_eq!(parts.len(), 4);
                assert!(parts[3].contains("bungeeguard-token"));
                assert!(parts[3].contains("bg-secret-token"));
            }
            ForwardingMode::Modern => unreachable!(),
        }
        backend_task.await.unwrap();
    }
}

#[tokio::test]
async fn e2e_proxy_hot_reload_from_disk() {
    let dir = std::env::temp_dir().join(format!(
        "radproxy_reload_test_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("radons")).unwrap();
    std::fs::create_dir_all(dir.join("radonfigs")).unwrap();

    let cfg_path = dir.join("radproxy.toml");
    let cfg = ProxyConfig::load_or_create(&cfg_path).unwrap();
    let state = Arc::new(
        ProxyState::new(cfg, RadonManager::new(), None)
            .with_config_path(cfg_path.to_string_lossy().into_owned()),
    );

    let updated = format!(
        r#"config_version = 1
bind = "127.0.0.1:25565"
motd = "Reloaded Proxy MOTD"
max_players = 99
default_server = "lobby"
radons_dir = "{}"
radonfigs_dir = "{}"

[servers]
lobby = "127.0.0.1:25566"
"#,
        dir.join("radons").display().to_string().replace('\\', "/"),
        dir.join("radonfigs")
            .display()
            .to_string()
            .replace('\\', "/"),
    );
    std::fs::write(&cfg_path, updated).unwrap();
    state.reload_current().unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_state = Arc::clone(&state);
    tokio::spawn(async move {
        let (stream, peer) = listener.accept().await.unwrap();
        handle_connection(stream, peer, server_state).await;
    });

    let mut client = TcpStream::connect(addr).await.unwrap();
    let mut out = BytesMut::new();
    encode_packet(
        &Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "localhost".into(),
            server_port: addr.port(),
            next_state: ConnectionState::Status,
        },
        &mut out,
    )
    .unwrap();
    encode_packet(&StatusRequest, &mut out).unwrap();
    client.write_all(&out).await.unwrap();

    let mut in_buf = BytesMut::new();
    let status: StatusResponse = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as()
        .unwrap();
    let payload = status.parse_payload().unwrap();
    assert_eq!(payload.players.unwrap().max, 99);
    assert!(status.json.contains("Reloaded Proxy MOTD"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn e2e_seamless_restart_freezes_player_and_reconnects() {
    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();

    let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel::<()>();
    let backend_task = tokio::spawn(async move {
        // First server instance: accept player, enter Play, send position, then simulate restart.
        let (mut srv1, _) = backend_listener.accept().await.unwrap();
        let mut s_buf = BytesMut::new();
        let _hs: Handshake = read_next_frame(&mut srv1, &mut s_buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as()
            .unwrap();
        let ls: LoginStart = read_next_frame(&mut srv1, &mut s_buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as()
            .unwrap();

        let mut out = BytesMut::new();
        encode_packet(
            &LoginSuccess {
                uuid: ls.player_uuid,
                username: ls.username.clone(),
                properties: Vec::new(),
                session_id: Uuid::nil(),
            },
            &mut out,
        )
        .unwrap();
        srv1.write_all(&out).await.unwrap();
        let _ack: LoginAcknowledged = read_next_frame(&mut srv1, &mut s_buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as()
            .unwrap();

        out.clear();
        encode_packet(&FinishConfiguration, &mut out).unwrap();
        srv1.write_all(&out).await.unwrap();
        let _f_ack: AcknowledgeFinishConfiguration = read_next_frame(&mut srv1, &mut s_buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as()
            .unwrap();

        out.clear();
        encode_packet(
            &SynchronizePlayerPosition {
                teleport_id: VarInt(1),
                x: 10.5,
                y: 64.0,
                z: -3.5,
                vx: 0.0,
                vy: 0.0,
                vz: 0.0,
                yaw: 90.0,
                pitch: 0.0,
                flags: 0,
            },
            &mut out,
        )
        .unwrap();
        srv1.write_all(&out).await.unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;
        out.clear();
        let reason = NbtTag::Compound(std::collections::BTreeMap::from([
            ("color".to_owned(), NbtTag::String("#FF2A85".to_owned())),
            (
                "text".to_owned(),
                NbtTag::String("Будь ласка, зачекайте.".to_owned()),
            ),
        ]));
        encode_packet(&PlayDisconnect { reason }, &mut out).unwrap();
        srv1.write_all(&out).await.unwrap();
        drop(srv1);
        drop(backend_listener);
        let _ = dropped_tx.send(());

        // Simulate restart delay before binding the same backend_addr again.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let restarted = TcpListener::bind(backend_addr).await.unwrap();
        let mut s2_buf = BytesMut::new();
        // Plan 8.17: the hold loops now gate on BackendProbes status
        // pings, so the first connections after rebind are Status
        // probes, not the player's Login. Answer them (and keep
        // accepting) until the real login Handshake arrives.
        let mut srv2 = loop {
            let (mut conn, _) = restarted.accept().await.unwrap();
            let hs: Handshake = read_next_frame(&mut conn, &mut s2_buf, 65536)
                .await
                .unwrap()
                .unwrap()
                .decode_as()
                .unwrap();
            if hs.next_state == ConnectionState::Status {
                let _sr: StatusRequest = read_next_frame(&mut conn, &mut s2_buf, 65536)
                    .await
                    .unwrap()
                    .unwrap()
                    .decode_as()
                    .unwrap();
                out.clear();
                encode_packet(
                    &StatusResponse {
                        json: r#"{"version":{"name":"26.3","protocol":777},"players":{"max":100,"online":0},"description":{"text":"ok"}}"#.to_owned(),
                    },
                    &mut out,
                )
                .unwrap();
                conn.write_all(&out).await.unwrap();
                continue;
            }
            break conn;
        };
        let _hs2_consumed_by_probe_loop = ();
        let ls2: LoginStart = read_next_frame(&mut srv2, &mut s2_buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as()
            .unwrap();
        out.clear();
        encode_packet(
            &LoginSuccess {
                uuid: ls2.player_uuid,
                username: ls2.username,
                properties: Vec::new(),
                session_id: Uuid::nil(),
            },
            &mut out,
        )
        .unwrap();
        srv2.write_all(&out).await.unwrap();
        let _ack2: LoginAcknowledged = read_next_frame(&mut srv2, &mut s2_buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as()
            .unwrap();
        out.clear();
        encode_packet(&FinishConfiguration, &mut out).unwrap();
        srv2.write_all(&out).await.unwrap();
        let _f_ack2: AcknowledgeFinishConfiguration =
            read_next_frame(&mut srv2, &mut s2_buf, 65536)
                .await
                .unwrap()
                .unwrap()
                .decode_as()
                .unwrap();
        out.clear();
        encode_packet(&test_play_login(), &mut out).unwrap();
        srv2.write_all(&out).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
    });

    let mut cfg = test_config(Some(backend_addr), ForwardingMode::None);
    cfg.seamless_restart = true;
    cfg.seamless_restart_timeout_secs = 15;
    cfg.seamless_restart_poll_ms = 100;
    cfg.seamless_restart_freeze = true;
    // This test pins the classic StartConfiguration reconnect flow
    // (freeze behavior is what it verifies); the seamless silent-replay
    // default has its own coverage in the reconnect tests below.
    cfg.reconnect_mode = crate::config::ReconnectMode::FastReconfigure;

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let state = Arc::new(ProxyState::new(cfg, RadonManager::new(), None));
    let server_state = Arc::clone(&state);
    tokio::spawn(async move {
        let (stream, peer) = proxy_listener.accept().await.unwrap();
        handle_connection(stream, peer, server_state).await;
    });

    let mut client = TcpStream::connect(proxy_addr).await.unwrap();
    let mut out = BytesMut::new();
    encode_packet(
        &Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "localhost".into(),
            server_port: proxy_addr.port(),
            next_state: ConnectionState::Login,
        },
        &mut out,
    )
    .unwrap();
    encode_packet(
        &LoginStart {
            username: "HoldTester".into(),
            player_uuid: Uuid::from_u128(0xBEEF),
        },
        &mut out,
    )
    .unwrap();
    client.write_all(&out).await.unwrap();

    let mut in_buf = BytesMut::new();
    let _ls: LoginSuccess = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as()
        .unwrap();
    out.clear();
    encode_packet(&LoginAcknowledged, &mut out).unwrap();
    client.write_all(&out).await.unwrap();

    let _fc: FinishConfiguration = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as()
        .unwrap();
    out.clear();
    encode_packet(&AcknowledgeFinishConfiguration, &mut out).unwrap();
    client.write_all(&out).await.unwrap();

    loop {
        let frame = read_next_frame(&mut client, &mut in_buf, 65536)
            .await
            .unwrap()
            .unwrap();
        if frame.id == SynchronizePlayerPosition::ID {
            let _init_pos: SynchronizePlayerPosition = frame.decode_as().unwrap();
            break;
        }
    }

    dropped_rx.await.unwrap();

    // Expect restart chat + initial freeze teleport, then try moving and verify freeze snaps back.
    let restart_chat: SystemChatMessage = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as()
        .unwrap();
    let NbtTag::String(msg) = restart_chat.content else {
        panic!("expected string restart chat");
    };
    assert!(msg.contains("restarting"));

    let freeze_pos1: SynchronizePlayerPosition = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as()
        .unwrap();
    assert_eq!(freeze_pos1.x, 10.5);
    assert_eq!(freeze_pos1.z, -3.5);

    let bossbar_frame = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(bossbar_frame.id, 0x09, "26.3 boss event packet ID");
    let bossbar_add: rad_core::packet::play::BossBar = bossbar_frame.decode_as().unwrap();
    assert!(matches!(
        bossbar_add.action,
        rad_core::packet::play::BossBarAction::Add { .. }
    ));

    out.clear();
    encode_packet(
        &MovePlayerPos {
            x: 99.0,
            y: 70.0,
            z: 99.0,
            flags: 0x01,
        },
        &mut out,
    )
    .unwrap();
    client.write_all(&out).await.unwrap();

    let freeze_pos2: SynchronizePlayerPosition = loop {
        let frame = read_next_frame(&mut client, &mut in_buf, 65536)
            .await
            .unwrap()
            .unwrap();
        if frame.id == SynchronizePlayerPosition::ID {
            break frame.decode_as().unwrap();
        }
    };
    assert_eq!(freeze_pos2.x, 10.5);
    assert_eq!(freeze_pos2.z, -3.5);

    // Wait for StartConfiguration when backend restarts, acknowledge it, and verify reconnection!
    loop {
        let frame = read_next_frame(&mut client, &mut in_buf, 65536)
            .await
            .unwrap()
            .unwrap();
        if frame.id == StartConfiguration::ID {
            break;
        }
    }
    out.clear();
    encode_packet(&ConfigurationAcknowledged, &mut out).unwrap();
    client.write_all(&out).await.unwrap();

    let _fc2: FinishConfiguration = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as()
        .unwrap();
    out.clear();
    encode_packet(&AcknowledgeFinishConfiguration, &mut out).unwrap();
    client.write_all(&out).await.unwrap();

    let mut saw_reconnected = false;
    for _ in 0..4 {
        let frame = read_next_frame(&mut client, &mut in_buf, 65536)
            .await
            .unwrap()
            .unwrap();
        if frame.id == SystemChatMessage::ID {
            let chat: SystemChatMessage = frame.decode_as().unwrap();
            if let NbtTag::String(text) = chat.content
                && text.contains("Reconnected to restarted server")
            {
                saw_reconnected = true;
                break;
            }
        }
    }
    assert!(
        saw_reconnected,
        "expected Reconnected to restarted server chat"
    );
    backend_task.await.unwrap();
}

#[tokio::test]
async fn e2e_velocity_protocol_version_passthrough() {
    const CLIENT_PROTO: i32 = 769;

    // 1. Status ping without passthrough advertises the proxy/backend native
    // protocol (not the client's unsupported protocol) so incompatible clients
    // don't appear "joinable".
    let status_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let status_addr = status_listener.local_addr().unwrap();
    let status_state = Arc::new(ProxyState::new(
        test_config(None, ForwardingMode::None),
        RadonManager::new(),
        None,
    ));
    let server_state = Arc::clone(&status_state);
    tokio::spawn(async move {
        let (stream, peer) = status_listener.accept().await.unwrap();
        handle_connection(stream, peer, server_state).await;
    });

    let mut client = TcpStream::connect(status_addr).await.unwrap();
    let mut out = BytesMut::new();
    encode_packet(
        &Handshake {
            protocol_version: VarInt(CLIENT_PROTO),
            server_address: "localhost".into(),
            server_port: status_addr.port(),
            next_state: ConnectionState::Status,
        },
        &mut out,
    )
    .unwrap();
    encode_packet(&StatusRequest, &mut out).unwrap();
    client.write_all(&out).await.unwrap();

    let mut in_buf = BytesMut::new();
    let status_frame = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap();
    let status: StatusResponse = status_frame.decode_as().unwrap();
    let payload = status.parse_payload().unwrap();
    assert_eq!(payload.version.protocol, rad_core::PROTOCOL_VERSION);

    // 2. Login forwards the client's protocol_version unchanged to the backend.
    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();
    let backend_task = tokio::spawn(async move {
        let (mut sock, _) = backend_listener.accept().await.unwrap();
        let mut buf = BytesMut::new();
        let hs: Handshake = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as()
            .unwrap();
        assert_eq!(hs.protocol_version, VarInt(CLIENT_PROTO));
        let login: LoginStart = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as()
            .unwrap();
        let mut b_out = BytesMut::new();
        encode_packet(
            &LoginSuccess {
                uuid: login.player_uuid,
                username: login.username,
                properties: Vec::new(),
                session_id: Uuid::nil(),
            },
            &mut b_out,
        )
        .unwrap();
        sock.write_all(&b_out).await.unwrap();
    });

    let cfg = test_config(Some(backend_addr), ForwardingMode::None);
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let login_state = Arc::new(ProxyState::new(cfg, RadonManager::new(), None));
    tokio::spawn(async move {
        let (stream, peer) = proxy_listener.accept().await.unwrap();
        handle_connection(stream, peer, login_state).await;
    });

    let mut login_client = TcpStream::connect(proxy_addr).await.unwrap();
    out.clear();
    encode_packet(
        &Handshake {
            protocol_version: VarInt(CLIENT_PROTO),
            server_address: "localhost".into(),
            server_port: proxy_addr.port(),
            next_state: ConnectionState::Login,
        },
        &mut out,
    )
    .unwrap();
    encode_packet(
        &LoginStart {
            username: "ProtoTester".into(),
            player_uuid: Uuid::nil(),
        },
        &mut out,
    )
    .unwrap();
    login_client.write_all(&out).await.unwrap();

    in_buf.clear();
    let ls: LoginSuccess = read_next_frame(&mut login_client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as()
        .unwrap();
    assert_eq!(ls.username, "ProtoTester");
    backend_task.await.unwrap();
}

#[tokio::test]
async fn e2e_legacy_1_7_2_login_and_play_passthrough() {
    const PROTO_1_7_2: i32 = 4;

    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();
    let backend_task = tokio::spawn(async move {
        let (mut sock, _) = backend_listener.accept().await.unwrap();
        let mut buf = BytesMut::new();
        let hs: Handshake = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as()
            .unwrap();
        assert_eq!(hs.protocol_version, VarInt(PROTO_1_7_2));

        let login_frame = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(login_frame.id, LoginStart::ID);
        let mut p = &login_frame.payload[..];
        let user = rad_core::types::read_string(&mut p, 16).unwrap();
        assert_eq!(user, "Steve172");
        assert!(p.is_empty());

        // Send 1.7.2-style LoginSuccess (string UUID + username, no properties).
        let mut ls_payload = BytesMut::new();
        rad_core::types::write_string(&mut ls_payload, "00000000-0000-0000-0000-000000000000", 36)
            .unwrap();
        rad_core::types::write_string(&mut ls_payload, "Steve172", 16).unwrap();
        let mut b_out = BytesMut::new();
        encode_frame_with_compression(LoginSuccess::ID, &ls_payload, &mut b_out, None).unwrap();
        // Immediately send a Play frame (no LoginAcknowledged / Configuration in 1.7.2).
        encode_frame_with_compression(0x01, b"\x00\x00\x00\x01", &mut b_out, None).unwrap();
        sock.write_all(&b_out).await.unwrap();
    });

    let cfg = test_config(Some(backend_addr), ForwardingMode::None);
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let state = Arc::new(ProxyState::new(cfg, RadonManager::new(), None));
    tokio::spawn(async move {
        let (stream, peer) = proxy_listener.accept().await.unwrap();
        handle_connection(stream, peer, state).await;
    });

    let mut client = TcpStream::connect(proxy_addr).await.unwrap();
    let mut out = BytesMut::new();
    encode_packet(
        &Handshake {
            protocol_version: VarInt(PROTO_1_7_2),
            server_address: "localhost".into(),
            server_port: proxy_addr.port(),
            next_state: ConnectionState::Login,
        },
        &mut out,
    )
    .unwrap();
    let mut login_payload = BytesMut::new();
    rad_core::types::write_string(&mut login_payload, "Steve172", 16).unwrap();
    encode_frame_with_compression(LoginStart::ID, &login_payload, &mut out, None).unwrap();
    client.write_all(&out).await.unwrap();

    let mut in_buf = BytesMut::new();
    let ls = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ls.id, LoginSuccess::ID);
    let play = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(play.id, 0x01);
    assert_eq!(&play.payload[..], b"\x00\x00\x00\x01");
    backend_task.await.unwrap();
}

#[test]
fn transfer_or_kick_all_routes_by_protocol_version() {
    let mut cfg = test_config(None, ForwardingMode::None);
    cfg.transfer_on_restart = true;
    cfg.transfer_host = Some("play.radbyte.xyz".into());
    cfg.transfer_port = Some(25565);

    let state = ProxyState::new(cfg, RadonManager::new(), None);
    let (tx_modern, mut rx_modern) = mpsc::channel(super::PLAYER_CONTROL_CHANNEL_CAPACITY);
    let (tx_legacy, mut rx_legacy) = mpsc::channel(super::PLAYER_CONTROL_CHANNEL_CAPACITY);

    state.register_player(
        "ModernPlayer".into(),
        Uuid::new_v3(&Uuid::NAMESPACE_OID, b"ModernPlayer"),
        Some("lobby".into()),
        777,
        "127.0.0.1".into(),
        25565,
        "127.0.0.1:25565".parse().unwrap(),
        tx_modern,
    );
    state.register_player(
        "LegacyPlayer".into(),
        Uuid::new_v3(&Uuid::NAMESPACE_OID, b"LegacyPlayer"),
        Some("lobby".into()),
        765,
        "127.0.0.1".into(),
        25565,
        "127.0.0.1:25565".parse().unwrap(),
        tx_legacy,
    );

    let (transferred, kicked) = state.transfer_or_kick_all("Restarting");
    assert_eq!(transferred, 1);
    assert_eq!(kicked, 1);

    assert!(matches!(
        rx_modern.try_recv().unwrap(),
        PlayerControl::Transfer { host, port } if host == "play.radbyte.xyz" && port == 25565
    ));
    assert!(matches!(
        rx_legacy.try_recv().unwrap(),
        PlayerControl::Kick(reason) if reason == "Restarting"
    ));
}

#[test]
fn admin_ban_and_whitelist_commands_parse_and_declare() {
    use rad_core::packet::play::CommandNodeKind;

    let admin_cmds = super::plugin_msg::build_proxy_declare_commands(true);
    let names: Vec<&str> = admin_cmds
        .nodes
        .iter()
        .filter_map(|n| match &n.kind {
            CommandNodeKind::Literal { name } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    for expected in ["ban", "unban", "ban-ip", "unban-ip", "whitelist"] {
        assert!(
            names.contains(&expected),
            "missing /{expected} in DeclareCommands"
        );
    }

    let non_admin_cmds = super::plugin_msg::build_proxy_declare_commands(false);
    let non_admin_names: Vec<&str> = non_admin_cmds
        .nodes
        .iter()
        .filter_map(|n| match &n.kind {
            CommandNodeKind::Literal { name } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert!(!non_admin_names.contains(&"ban"));
    assert!(!non_admin_names.contains(&"whitelist"));

    let encode_cmd = |s: &str| {
        let mut buf = BytesMut::new();
        rad_core::types::write_string(&mut buf, s, 256).unwrap();
        buf.freeze()
    };
    assert!(matches!(
        super::play::parse_proxy_command_payload(&encode_cmd("ban Griefer")),
        Some(super::login::ProxyCommand::Ban("Griefer"))
    ));
    assert!(matches!(
        super::play::parse_proxy_command_payload(&encode_cmd("unban Griefer")),
        Some(super::login::ProxyCommand::Unban("Griefer"))
    ));
    assert!(matches!(
        super::play::parse_proxy_command_payload(&encode_cmd("ban-ip 1.2.3.4")),
        Some(super::login::ProxyCommand::BanIp("1.2.3.4"))
    ));
    assert!(matches!(
        super::play::parse_proxy_command_payload(&encode_cmd("unban-ip 1.2.3.4")),
        Some(super::login::ProxyCommand::UnbanIp("1.2.3.4"))
    ));
    assert!(matches!(
        super::play::parse_proxy_command_payload(&encode_cmd("whitelist add Alice")),
        Some(super::login::ProxyCommand::Whitelist("add Alice"))
    ));
    assert!(matches!(
        super::play::parse_proxy_command_payload(&encode_cmd("whitelist")),
        Some(super::login::ProxyCommand::Whitelist("list"))
    ));
}

#[tokio::test]
async fn e2e_access_control_rejects_banned_and_non_whitelisted_players() {
    use rad_core::packet::login::LoginDisconnect;

    let mut cfg = test_config(None, ForwardingMode::None);
    cfg.whitelist_enabled = true;
    cfg.whitelist.insert("alloweduser".into());
    cfg.banned_players.insert("banneduser".into());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = Arc::new(ProxyState::new(cfg, RadonManager::new(), None));
    let server_state = Arc::clone(&state);
    tokio::spawn(async move {
        for _ in 0..2 {
            let (stream, peer) = listener.accept().await.unwrap();
            let st = Arc::clone(&server_state);
            tokio::spawn(async move {
                handle_connection(stream, peer, st).await;
            });
        }
    });

    for (username, expected_substr) in [("BannedUser", "banned"), ("Stranger", "whitelisted")] {
        let mut client = TcpStream::connect(addr).await.unwrap();
        let mut out = BytesMut::new();
        encode_packet(
            &Handshake {
                protocol_version: VarInt(PROTOCOL_VERSION),
                server_address: "localhost".into(),
                server_port: addr.port(),
                next_state: ConnectionState::Login,
            },
            &mut out,
        )
        .unwrap();
        encode_packet(
            &LoginStart {
                username: username.into(),
                player_uuid: Uuid::new_v3(&Uuid::NAMESPACE_OID, username.as_bytes()),
            },
            &mut out,
        )
        .unwrap();
        client.write_all(&out).await.unwrap();

        let mut in_buf = BytesMut::new();
        let frame = read_next_frame(&mut client, &mut in_buf, 65536)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(frame.id, LoginDisconnect::ID);
        let disc: LoginDisconnect = frame.decode_as().unwrap();
        assert!(
            disc.reason_json
                .to_ascii_lowercase()
                .contains(expected_substr),
            "expected '{expected_substr}' in disconnect for {username}, got: {}",
            disc.reason_json
        );
    }
}

#[tokio::test]
#[ignore = "performance baseline benchmark"]
async fn performance_baseline_proxy_concurrent_status() {
    let mut cfg = test_config(None, ForwardingMode::None);
    cfg.max_connections_per_ip = 200;
    cfg.rate_limit_per_sec = 500;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = Arc::new(ProxyState::new(cfg, RadonManager::new(), None));
    let server_state = Arc::clone(&state);
    tokio::spawn(async move {
        loop {
            let Ok((stream, peer)) = listener.accept().await else {
                break;
            };
            let st = Arc::clone(&server_state);
            tokio::spawn(async move {
                handle_connection(stream, peer, st).await;
            });
        }
    });

    let t0 = std::time::Instant::now();
    let mut tasks = Vec::with_capacity(50);
    for _ in 0..50 {
        tasks.push(tokio::spawn(async move {
            let mut client = TcpStream::connect(addr).await.unwrap();
            let mut out = BytesMut::new();
            encode_packet(
                &Handshake {
                    protocol_version: VarInt(PROTOCOL_VERSION),
                    server_address: "localhost".into(),
                    server_port: addr.port(),
                    next_state: ConnectionState::Status,
                },
                &mut out,
            )
            .unwrap();
            encode_packet(&StatusRequest, &mut out).unwrap();
            client.write_all(&out).await.unwrap();
            let mut in_buf = BytesMut::new();
            let frame = read_next_frame(&mut client, &mut in_buf, 65536)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(frame.id, StatusResponse::ID);
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    let elapsed = t0.elapsed();
    println!(
        "PERF_BASELINE_PROXY: 50_concurrent_status={:.2}ms ({:.3}ms/conn)",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1000.0 / 50.0
    );
}

#[tokio::test]
async fn e2e_slow_client_and_abrupt_backend_disconnect_bounded() {
    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((sock, _)) = backend_listener.accept().await {
            drop(sock);
        }
    });

    let mut cfg = test_config(Some(backend_addr), ForwardingMode::None);
    cfg.handshake_timeout = Duration::from_millis(120);
    cfg.max_connections_per_ip = 50;
    cfg.rate_limit_per_sec = 200;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    let state = Arc::new(ProxyState::new(cfg, RadonManager::new(), None));
    let server_state = Arc::clone(&state);
    tokio::spawn(async move {
        loop {
            let Ok((stream, peer)) = listener.accept().await else {
                break;
            };
            let st = Arc::clone(&server_state);
            tokio::spawn(async move {
                handle_connection(stream, peer, st).await;
            });
        }
    });

    // 1. Slow/stalled client sends 1 byte and stalls -> proxy closes it after handshake_timeout.
    let mut slow = TcpStream::connect(proxy_addr).await.unwrap();
    slow.write_all(&[0x10]).await.unwrap();
    let mut tmp = [0u8; 16];
    let n = tokio::time::timeout(
        Duration::from_secs(2),
        tokio::io::AsyncReadExt::read(&mut slow, &mut tmp),
    )
    .await
    .expect("slow client must be closed within timeout")
    .unwrap();
    assert_eq!(n, 0, "slow client must receive EOF");

    // 2. Burst of 10 clients hitting an abruptly closing backend -> proxy stays responsive.
    let mut tasks = Vec::new();
    for i in 0..10 {
        tasks.push(tokio::spawn(async move {
            let mut c = TcpStream::connect(proxy_addr).await.unwrap();
            let mut out = BytesMut::new();
            encode_packet(
                &Handshake {
                    protocol_version: VarInt(PROTOCOL_VERSION),
                    server_address: "localhost".into(),
                    server_port: proxy_addr.port(),
                    next_state: ConnectionState::Login,
                },
                &mut out,
            )
            .unwrap();
            encode_packet(
                &LoginStart {
                    username: format!("Burst{i}"),
                    player_uuid: Uuid::from_u128(100 + i),
                },
                &mut out,
            )
            .unwrap();
            c.write_all(&out).await.unwrap();
            let mut buf = [0u8; 256];
            let _ = tokio::time::timeout(
                Duration::from_secs(2),
                tokio::io::AsyncReadExt::read(&mut c, &mut buf),
            )
            .await
            .expect("burst client must not hang");
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
}

#[tokio::test]
async fn hot_upgrade_quiesce_exports_listeners_without_transfer() {
    let tmp = std::env::temp_dir().join(format!(
        "radproxy-hot-upgrade-test-{}.toml",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&tmp);
    let cfg = ProxyConfig::load_or_create(&tmp).expect("default proxy config");
    let _ = std::fs::remove_file(&tmp);
    let state = Arc::new(ProxyState::new(cfg, RadonManager::new(), None));
    let listener = Arc::new(
        tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral listener"),
    );
    let addr = listener.local_addr().unwrap();
    state.register_upgrade_listener(Arc::clone(&listener));

    let quiesce_rx = state.subscribe_quiesce();
    assert!(!*quiesce_rx.borrow());

    let snapshot = state.quiesce_and_export_upgrade(None).await;
    assert!(*quiesce_rx.borrow());
    assert!(quiesce_rx.has_changed().unwrap_or(true));
    assert_eq!(snapshot.listeners.len(), 1);
    assert_eq!(snapshot.listeners[0].addr, addr);
}

#[test]
fn proxy_reload_updates_valid_config_and_rolls_back_on_broken_toml() {
    let tmp =
        std::env::temp_dir().join(format!("radproxy-reload-test-{}.toml", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let cfg = ProxyConfig::load_or_create(&tmp).expect("initial config");
    let state = ProxyState::new(cfg, RadonManager::new(), None);
    let path_str = tmp.to_string_lossy().to_string();

    // Update max_players on disk and reload
    let original = std::fs::read_to_string(&tmp).expect("read initial toml");
    let updated = original.replace("max_players = 100", "max_players = 250");
    std::fs::write(&tmp, updated).expect("write updated toml");
    assert!(state.reload(&path_str).is_ok());
    assert_eq!(state.config.load().max_players, 250);

    // Write broken TOML and verify reload fails while preserving max_players = 250
    std::fs::write(&tmp, "this is not = [valid toml").expect("write broken toml");
    assert!(state.reload(&path_str).is_err());
    assert_eq!(state.config.load().max_players, 250);

    let _ = std::fs::remove_file(&tmp);
}

#[tokio::test]
async fn hot_upgrade_snapshot_restores_rsa_and_favicon_under_5ms() {
    let tmp = std::env::temp_dir().join(format!(
        "radproxy-rsa-upgrade-test-{}.toml",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&tmp);
    let mut cfg = ProxyConfig::load_or_create(&tmp).expect("initial config");
    cfg.favicon = Some(Arc::from("data:image/png;base64,AAAA"));
    let _ = std::fs::remove_file(&tmp);

    let keypair = crate::proxy::auth::ProxyKeypair::generate().expect("generate RSA keypair");
    let expected_pub = keypair.public_key_der.clone();
    let state = ProxyState::new(cfg, RadonManager::new(), Some(Arc::new(keypair)));

    let snap = state.quiesce_and_export_upgrade(None).await;
    let encoded = snap.encode().expect("encode UpgradeSnapshot");

    let start = std::time::Instant::now();
    let decoded = crate::proxy::upgrade::UpgradeSnapshot::decode(&encoded).expect("decode");
    let restored = crate::proxy::auth::ProxyKeypair::from_pkcs8_der(
        decoded.rsa_pkcs8_der.as_deref().expect("rsa_pkcs8_der"),
    )
    .expect("restore RSA keypair");
    let elapsed = start.elapsed();

    assert_eq!(restored.public_key_der, expected_pub);
    assert_eq!(
        decoded.favicon_data_uri.as_deref(),
        Some("data:image/png;base64,AAAA")
    );
    assert!(
        elapsed < std::time::Duration::from_millis(5),
        "RSA/favicon restore took {elapsed:?}, expected < 5ms"
    );
}

#[tokio::test]
async fn e2e_hot_upgrade_cipher_continuity_zero_disconnects() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut client_raw = TcpStream::connect(addr).await.unwrap();
    let (server_raw, _) = listener.accept().await.unwrap();

    let shared_secret = [0x42u8; 16];
    let mut server_enc = EncryptedStream::new(server_raw);
    server_enc.enable_encryption(&shared_secret);

    let mut client_enc = EncryptedStream::new(client_raw);
    client_enc.enable_encryption(&shared_secret);

    // Pre-upgrade encrypted traffic
    tokio::io::AsyncWriteExt::write_all(&mut client_enc, b"pre-upgrade-frame")
        .await
        .unwrap();
    let mut pre = [0u8; 17];
    tokio::io::AsyncReadExt::read_exact(&mut server_enc, &mut pre)
        .await
        .unwrap();
    assert_eq!(&pre, b"pre-upgrade-frame");

    // Export cipher state + stream as done in ProxyExit::HotUpgradeExport
    let exported_state = server_enc.cipher_state().expect("cipher_state");
    let raw_stream = server_enc.into_inner();

    // Reconstruct in adopted session without resetting cipher or disconnecting TCP
    let mut adopted_enc = EncryptedStream::from_cipher_state(raw_stream, Some(exported_state));
    tokio::io::AsyncWriteExt::write_all(&mut client_enc, b"post-upgrade-frame")
        .await
        .unwrap();
    let mut post = [0u8; 18];
    tokio::io::AsyncReadExt::read_exact(&mut adopted_enc, &mut post)
        .await
        .unwrap();
    assert_eq!(&post, b"post-upgrade-frame");
    client_raw = client_enc.into_inner();
    drop(client_raw);
}

#[tokio::test]
async fn e2e_hold_on_join_waits_for_offline_backend_and_connects() {
    // Pick an ephemeral port and drop it immediately so backend starts offline.
    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = probe.local_addr().unwrap();
    drop(probe);

    let mut cfg = test_config(Some(backend_addr), ForwardingMode::None);
    cfg.seamless_restart = true;
    cfg.seamless_restart_poll_ms = 50;
    cfg.hold.enabled = true;
    cfg.hold.hold_on_join = true;
    cfg.hold.poll_interval_ms = 50;
    cfg.hold.max_hold_seconds = 5;

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let state = Arc::new(ProxyState::new(cfg, RadonManager::new(), None));
    let server_state = Arc::clone(&state);
    tokio::spawn(async move {
        let (stream, peer) = proxy_listener.accept().await.unwrap();
        handle_connection(stream, peer, server_state).await;
    });

    // Bring backend online 150ms AFTER the player joins.
    let backend_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        let backend_listener = TcpListener::bind(backend_addr).await.unwrap();
        let mut buf = BytesMut::new();
        // Answer status probes first (the hold loop probes readiness
        // before connecting for real, plan 8.17): a Status handshake
        // gets a StatusResponse and the loop continues accepting
        // until the real login Handshake arrives.
        let mut sock = loop {
            let (mut conn, _) = backend_listener.accept().await.unwrap();
            let hs: Handshake = read_next_frame(&mut conn, &mut buf, 65536)
                .await
                .unwrap()
                .unwrap()
                .decode_as()
                .unwrap();
            if hs.next_state == ConnectionState::Status {
                let _sr: StatusRequest = read_next_frame(&mut conn, &mut buf, 65536)
                    .await
                    .unwrap()
                    .unwrap()
                    .decode_as()
                    .unwrap();
                let mut out = BytesMut::new();
                encode_packet(
                    &StatusResponse {
                        json: "{}".to_owned(),
                    },
                    &mut out,
                )
                .unwrap();
                conn.write_all(&out).await.unwrap();
                continue;
            }
            break conn;
        };
        let login = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<LoginStart>()
            .unwrap();
        let mut out = BytesMut::new();
        encode_packet(
            &LoginSuccess {
                uuid: login.player_uuid,
                username: login.username,
                properties: Vec::new(),
                session_id: Uuid::nil(),
            },
            &mut out,
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();
    });

    let mut client = TcpStream::connect(proxy_addr).await.unwrap();
    let mut out = BytesMut::new();
    encode_packet(
        &Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "localhost".into(),
            server_port: proxy_addr.port(),
            next_state: ConnectionState::Login,
        },
        &mut out,
    )
    .unwrap();
    encode_packet(
        &LoginStart {
            username: "HoldJoiner".into(),
            player_uuid: Uuid::from_u128(0xABCD),
        },
        &mut out,
    )
    .unwrap();
    client.write_all(&out).await.unwrap();

    let mut in_buf = BytesMut::new();
    let success = tokio::time::timeout(
        Duration::from_secs(3),
        read_next_frame(&mut client, &mut in_buf, 65536),
    )
    .await
    .expect("joining player should be held until backend comes online")
    .unwrap()
    .unwrap()
    .decode_as::<LoginSuccess>()
    .unwrap();
    assert_eq!(success.username, "HoldJoiner");
    backend_task.await.unwrap();
}

#[tokio::test]
async fn quiesce_and_export_upgrade_captures_active_idle_play_session() {
    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();
    let mut cfg = test_config(Some(backend_addr), ForwardingMode::None);
    cfg.seamless_restart = false;

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let state = Arc::new(ProxyState::new(cfg, RadonManager::new(), None));
    let server_state = Arc::clone(&state);
    tokio::spawn(async move {
        let (stream, peer) = proxy_listener.accept().await.unwrap();
        handle_connection(stream, peer, server_state).await;
    });

    let _backend_task = tokio::spawn(async move {
        let (mut sock, _) = backend_listener.accept().await.unwrap();
        let mut buf = BytesMut::new();
        let _ = read_next_frame(&mut sock, &mut buf, 65536).await;
        let login = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<LoginStart>()
            .unwrap();
        let mut out = BytesMut::new();
        encode_packet(
            &LoginSuccess {
                uuid: login.player_uuid,
                username: login.username,
                properties: Vec::new(),
                session_id: Uuid::nil(),
            },
            &mut out,
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();
        let _ = read_next_frame(&mut sock, &mut buf, 65536).await;
        out.clear();
        encode_packet(
            &rad_core::packet::configuration::FinishConfiguration,
            &mut out,
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();
        let _ = read_next_frame(&mut sock, &mut buf, 65536).await;
        out.clear();
        encode_packet_with_compression(&test_play_login(), &mut out, None).unwrap();
        sock.write_all(&out).await.unwrap();
        // Keep backend socket idle while quiesce_and_export_upgrade runs
        tokio::time::sleep(Duration::from_secs(2)).await;
    });

    let mut client = TcpStream::connect(proxy_addr).await.unwrap();
    let mut out = BytesMut::new();
    encode_packet(
        &Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "localhost".into(),
            server_port: proxy_addr.port(),
            next_state: ConnectionState::Login,
        },
        &mut out,
    )
    .unwrap();
    encode_packet(
        &LoginStart {
            username: "IdlePlayer".into(),
            player_uuid: Uuid::from_u128(0x1234),
        },
        &mut out,
    )
    .unwrap();
    client.write_all(&out).await.unwrap();

    let mut in_buf = BytesMut::new();
    let _ = read_next_frame(&mut client, &mut in_buf, 65536).await;
    out.clear();
    encode_packet(&rad_core::packet::login::LoginAcknowledged, &mut out).unwrap();
    client.write_all(&out).await.unwrap();
    let _ = read_next_frame(&mut client, &mut in_buf, 65536).await;
    out.clear();
    encode_packet(&AcknowledgeFinishConfiguration, &mut out).unwrap();
    client.write_all(&out).await.unwrap();
    let _ = read_next_frame(&mut client, &mut in_buf, 65536).await;

    // Now the player is idle in Play; trigger quiesce_and_export_upgrade!
    let snap = state.quiesce_and_export_upgrade(None).await;
    assert_eq!(snap.sessions.len(), 1);
    assert_eq!(snap.sessions[0].username, "IdlePlayer");
}

#[test]
fn set_available_update_notifies_admins_once_per_tag() {
    let mut cfg = test_config(None, ForwardingMode::None);
    cfg.admins.insert("adminuser".into());
    let state = ProxyState::new(cfg, RadonManager::new(), None);

    let (admin_tx, mut admin_rx) = mpsc::channel(super::PLAYER_CONTROL_CHANNEL_CAPACITY);
    let (user_tx, mut user_rx) = mpsc::channel(super::PLAYER_CONTROL_CHANNEL_CAPACITY);
    state.register_player(
        "AdminUser".into(),
        Uuid::from_u128(1),
        None,
        PROTOCOL_VERSION,
        String::new(),
        0,
        "127.0.0.1:25565".parse().unwrap(),
        admin_tx,
    );
    state.register_player(
        "NormalUser".into(),
        Uuid::from_u128(2),
        None,
        PROTOCOL_VERSION,
        String::new(),
        0,
        "127.0.0.1:25565".parse().unwrap(),
        user_tx,
    );

    assert!(state.set_available_update("v0.8.4"));
    assert!(!state.set_available_update("v0.8.4"));

    match admin_rx.try_recv() {
        Ok(PlayerControl::SystemChat(msg)) => assert!(msg.contains("v0.8.4")),
        other => panic!("expected SystemChat for admin, got {other:?}"),
    }
    assert!(admin_rx.try_recv().is_err());
    assert!(user_rx.try_recv().is_err());
    assert!(
        state
            .available_update_notice()
            .is_some_and(|m| m.contains("v0.8.4"))
    );
}

#[test]
fn validate_login_pre_auth_rejects_invalid_handshake_and_username() {
    let valid_hs = Handshake {
        protocol_version: VarInt(777),
        server_address: "play.example.com".to_owned(),
        server_port: 25565,
        next_state: ConnectionState::Login,
    };
    let valid_login = LoginStart {
        username: "PI3AHUHA".to_owned(),
        player_uuid: Uuid::nil(),
    };
    assert!(
        super::login::validate_login_pre_auth(
            &valid_hs,
            &valid_login,
            Handshake::MAX_ADDRESS_LEN,
            false
        )
        .is_ok()
    );

    let bad_proto = Handshake {
        protocol_version: VarInt(0),
        ..valid_hs.clone()
    };
    assert!(
        super::login::validate_login_pre_auth(
            &bad_proto,
            &valid_login,
            Handshake::MAX_ADDRESS_LEN,
            false
        )
        .is_err()
    );

    let bad_name = LoginStart {
        username: "bad name!".to_owned(),
        player_uuid: Uuid::nil(),
    };
    assert!(
        super::login::validate_login_pre_auth(
            &valid_hs,
            &bad_name,
            Handshake::MAX_ADDRESS_LEN,
            false
        )
        .is_err()
    );

    // Long hosts are only accepted with the forwarded cap; NUL separators
    // only when legacy forwarding is allowed.
    let long_hs = Handshake {
        server_address: format!("{}\0{}\0{}", "a".repeat(1000), "127.0.0.1", Uuid::nil()),
        ..valid_hs.clone()
    };
    assert!(
        super::login::validate_login_pre_auth(
            &long_hs,
            &valid_login,
            Handshake::MAX_ADDRESS_LEN,
            true
        )
        .is_err()
    );
    assert!(
        super::login::validate_login_pre_auth(
            &long_hs,
            &valid_login,
            Handshake::MAX_FORWARDED_ADDRESS_LEN,
            true
        )
        .is_ok()
    );
    assert!(
        super::login::validate_login_pre_auth(
            &long_hs,
            &valid_login,
            Handshake::MAX_FORWARDED_ADDRESS_LEN,
            false
        )
        .is_err(),
        "NUL separators require legacy forwarding"
    );
}

#[test]
fn maintenance_mode_overrides_status_motd() {
    let mut cfg = test_config(None, ForwardingMode::Modern);
    cfg.motd = TextComponent::text("Normal MOTD");
    cfg.maintenance_mode = true;
    cfg.maintenance_motd = "Maintenance MOTD".to_owned();

    let state = ProxyState::new(cfg.clone(), RadonManager::new(), None);
    assert_eq!(
        state.pick_motd(&cfg),
        TextComponent::text("Maintenance MOTD")
    );
}

#[test]
fn restart_motd_overrides_normal_motd_when_backend_restarting() {
    let mut cfg = test_config(None, ForwardingMode::Modern);
    cfg.motd = TextComponent::text("Normal MOTD");
    cfg.restart_motd = "Restarting MOTD".to_owned();

    let state = ProxyState::new(cfg.clone(), RadonManager::new(), None);
    assert_eq!(state.pick_motd(&cfg), TextComponent::text("Normal MOTD"));

    let backend: SocketAddr = "127.0.0.1:25566".parse().unwrap();
    let limbo: SocketAddr = "127.0.0.1:25567".parse().unwrap();
    state.set_backend_restarting_for(backend, true);
    assert!(state.is_backend_restarting_for(backend));
    assert_eq!(
        state.pick_motd(&cfg),
        TextComponent::text("Restarting MOTD")
    );

    // Clearing a DIFFERENT addr (e.g. a limbo connect) must not clear
    // the original backend's restarting mark.
    state.clear_backend_restarting(limbo);
    assert!(state.is_backend_restarting_for(backend));
    assert_eq!(
        state.pick_motd(&cfg),
        TextComponent::text("Restarting MOTD")
    );

    // Clearing the actually-connected addr restores the normal MOTD.
    state.clear_backend_restarting(backend);
    assert!(!state.is_backend_restarting_for(backend));
    assert_eq!(state.pick_motd(&cfg), TextComponent::text("Normal MOTD"));
}

#[test]
fn limbo_escalation_triggers_after_configured_delay() {
    let mut cfg = test_config(None, ForwardingMode::Modern);
    cfg.limbo_server = "limbo".to_owned();
    cfg.limbo_after_secs = 20;

    assert_eq!(
        super::should_escalate_to_limbo(Duration::from_secs(19), &cfg),
        None
    );
    assert_eq!(
        super::should_escalate_to_limbo(Duration::from_secs(20), &cfg),
        Some("limbo")
    );
}

#[test]
fn hold_control_queue_is_bounded_and_counts_drops() {
    // Plan 10.2: non-Kick control messages during a hold queue FIFO
    // up to the cap; beyond it they are counted drops, not growth.
    let mut queue = std::collections::VecDeque::new();
    let mut dropped = 0usize;
    for i in 0..(super::HOLD_CONTROL_QUEUE_CAPACITY + 3) {
        super::queue_hold_control(
            &mut queue,
            &mut dropped,
            PlayerControl::SystemChat(std::sync::Arc::from(format!("m{i}").as_str())),
        );
    }
    assert_eq!(queue.len(), super::HOLD_CONTROL_QUEUE_CAPACITY);
    assert_eq!(dropped, 3);
    // FIFO order preserved for the retained prefix.
    assert!(matches!(
        queue.front(),
        Some(PlayerControl::SystemChat(msg)) if msg.as_ref() == "m0"
    ));
}

#[test]
fn bounded_control_channel_drops_with_false_when_full() {
    // Plan 7.5-proxy channel-level policy: try_send_control queues
    // up to capacity, then reports failure (callers log/count) —
    // including for Kick, which must never be *silently* lost.
    let (tx, mut rx) = mpsc::channel(2);
    assert!(try_send_control(&tx, PlayerControl::Kick("one".into())));
    assert!(try_send_control(&tx, PlayerControl::Kick("two".into())));
    assert!(!try_send_control(&tx, PlayerControl::Kick("three".into())));
    assert!(matches!(rx.try_recv(), Ok(PlayerControl::Kick(ref r)) if r == "one"));
    assert!(matches!(rx.try_recv(), Ok(PlayerControl::Kick(ref r)) if r == "two"));
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn force_control_send_retries_until_channel_drains() {
    // A Kick that finds the channel full is retried (bounded) and
    // lands once the session drains a slot, instead of being lost.
    let (tx, mut rx) = mpsc::channel(1);
    assert!(try_send_control(&tx, PlayerControl::Kick("first".into())));
    let sender = tokio::spawn({
        let tx = tx.clone();
        async move { send_control_force(&tx, PlayerControl::Kick("second".into())).await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(matches!(rx.try_recv(), Ok(PlayerControl::Kick(ref r)) if r == "first"));
    assert!(sender.await.unwrap(), "forced kick must land after drain");
    assert!(matches!(rx.try_recv(), Ok(PlayerControl::Kick(ref r)) if r == "second"));
    // Closed channel: force send reports false promptly.
    drop(rx);
    assert!(!send_control_force(&tx, PlayerControl::Kick("third".into())).await);
}

#[test]
fn server_player_counts_reflects_increments_without_clone() {
    // Plan 9.3-micro: counts are built by iterating the guard.
    let state = ProxyState::new(
        test_config(None, ForwardingMode::None),
        RadonManager::new(),
        None,
    );
    state.increment_server_player("lobby");
    state.increment_server_player("lobby");
    state.increment_server_player("survival");
    let counts = state.server_player_counts();
    assert_eq!(counts.get("lobby"), Some(&2));
    assert_eq!(counts.get("survival"), Some(&1));
    state.decrement_server_player("lobby");
    assert_eq!(state.server_player_counts().get("lobby"), Some(&1));
}

#[test]
fn resource_pack_cache_deduplicates_matching_uuid_and_hash() {
    let cache = super::ResourcePackCache::default();
    let id = Uuid::from_u128(42);
    assert!(!cache.is_already_loaded(id, "abc123"));
    cache.record_loaded(id, "abc123".to_owned());
    assert!(cache.is_already_loaded(id, "abc123"));
    assert!(!cache.is_already_loaded(id, "different"));
    cache.remove(id);
    assert!(!cache.is_already_loaded(id, "abc123"));
}

/// Connected pair of plain TCP sockets: `(test_side, proxy_side)`.
async fn bungee_test_tcp_pair() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let test_side = TcpStream::connect(addr).await.unwrap();
    let (proxy_side, _) = listener.accept().await.unwrap();
    (test_side, proxy_side)
}

#[tokio::test]
async fn bungee_privileged_revocation_mid_session_blocks_kick_player() {
    let peer: SocketAddr = "127.0.0.1:41234".parse().unwrap();
    let mut cfg = test_config(None, ForwardingMode::None);
    cfg.backend_privileged_actions = true;
    let state = ProxyState::new(cfg, RadonManager::new(), None);

    let (alice_tx, mut alice_rx) = mpsc::channel(super::PLAYER_CONTROL_CHANNEL_CAPACITY);
    state.register_player(
        "Alice".into(),
        offline_player_uuid("Alice"),
        Some("lobby".into()),
        PROTOCOL_VERSION,
        "127.0.0.1".into(),
        25565,
        peer,
        alice_tx,
    );

    let (_client_peer, client_side) = bungee_test_tcp_pair().await;
    let mut client_enc = EncryptedStream::new(client_side);
    let (mut _backend_peer, mut backend_sock) = bungee_test_tcp_pair().await;

    let kick = || BungeeRequest::KickPlayer {
        player: "Alice".into(),
        reason: "bye".into(),
    };

    // Privileged backend: KickPlayer reaches the session.
    let exit = super::play::dispatch_bungee_request(
        kick(),
        "bungeecord:main",
        &mut client_enc,
        &mut backend_sock,
        &mut BytesMut::new(),
        &mut BytesMut::new(),
        None,
        None,
        &state,
        peer,
        "Alice",
        Some("lobby"),
        PROTOCOL_VERSION,
    )
    .await;
    assert!(exit.is_none());
    assert!(matches!(
        alice_rx.try_recv().expect("kick must be delivered while privileged"),
        PlayerControl::Kick(ref reason) if reason == "bye"
    ));

    // Privileged backend: PlayerList for a specific OTHER server is
    // still answered (restriction applies only when unprivileged).
    let exit = super::play::dispatch_bungee_request(
        BungeeRequest::PlayerList {
            server: "survival".into(),
        },
        "bungeecord:main",
        &mut client_enc,
        &mut backend_sock,
        &mut BytesMut::new(),
        &mut BytesMut::new(),
        None,
        None,
        &state,
        peer,
        "Alice",
        Some("lobby"),
        PROTOCOL_VERSION,
    )
    .await;
    assert!(exit.is_none());
    let mut backend_buf = BytesMut::new();
    let frame = tokio::time::timeout(
        Duration::from_secs(2),
        read_next_frame(&mut _backend_peer, &mut backend_buf, 65536),
    )
    .await
    .expect("privileged PlayerList reply must arrive")
    .unwrap()
    .expect("privileged PlayerList reply frame");
    let reply: PlayServerboundPluginMessage = frame.decode_as().unwrap();
    assert!(matches!(
        super::plugin_msg::parse_bungee_request(&reply.data),
        Some(BungeeRequest::PlayerList { .. })
    ));

    // Operator revokes privileged actions mid-session (what a config
    // reload publishes); the already-connected session must observe it.
    let mut revoked = (*state.current_config()).clone();
    revoked.backend_privileged_actions = false;
    state.config.store(Arc::new(revoked));

    let exit = super::play::dispatch_bungee_request(
        kick(),
        "bungeecord:main",
        &mut client_enc,
        &mut backend_sock,
        &mut BytesMut::new(),
        &mut BytesMut::new(),
        None,
        None,
        &state,
        peer,
        "Alice",
        Some("lobby"),
        PROTOCOL_VERSION,
    )
    .await;
    assert!(exit.is_none());
    assert!(
        alice_rx.try_recv().is_err(),
        "KickPlayer must be blocked after mid-session revocation"
    );
}

#[tokio::test]
async fn bungee_unprivileged_backend_is_scoped_to_own_session_player() {
    let peer: SocketAddr = "127.0.0.1:41235".parse().unwrap();
    let mut cfg = test_config(None, ForwardingMode::None);
    cfg.backend_privileged_actions = false;
    cfg.servers
        .insert("lobby".into(), "127.0.0.1:25566".parse().unwrap());
    let state = ProxyState::new(cfg, RadonManager::new(), None);

    let (alice_tx, mut alice_rx) = mpsc::channel(super::PLAYER_CONTROL_CHANNEL_CAPACITY);
    state.register_player(
        "Alice".into(),
        offline_player_uuid("Alice"),
        Some("lobby".into()),
        PROTOCOL_VERSION,
        "127.0.0.1".into(),
        25565,
        peer,
        alice_tx,
    );
    let (bob_tx, mut bob_rx) = mpsc::channel(super::PLAYER_CONTROL_CHANNEL_CAPACITY);
    state.register_player(
        "Bob".into(),
        offline_player_uuid("Bob"),
        Some("lobby".into()),
        PROTOCOL_VERSION,
        "127.0.0.1".into(),
        25566,
        peer,
        bob_tx,
    );

    let (_client_peer, client_side) = bungee_test_tcp_pair().await;
    let mut client_enc = EncryptedStream::new(client_side);
    let (mut backend_peer, mut backend_sock) = bungee_test_tcp_pair().await;
    let mut backend_buf = BytesMut::new();

    macro_rules! dispatch {
        ($req:expr) => {
            super::play::dispatch_bungee_request(
                $req,
                "bungeecord:main",
                &mut client_enc,
                &mut backend_sock,
                &mut BytesMut::new(),
                &mut BytesMut::new(),
                None,
                None,
                &state,
                peer,
                "Alice",
                Some("lobby"),
                PROTOCOL_VERSION,
            )
            .await
        };
    }

    // Message to another player: blocked.
    assert!(
        dispatch!(BungeeRequest::Message {
            player: "Bob".into(),
            message: "secret".into()
        })
        .is_none()
    );
    assert!(bob_rx.try_recv().is_err());

    // Message to the session's own player (case-insensitive): allowed.
    assert!(
        dispatch!(BungeeRequest::Message {
            player: "alice".into(),
            message: "hello own".into()
        })
        .is_none()
    );
    assert!(matches!(
        alice_rx.try_recv().expect("own-player message must be delivered"),
        PlayerControl::SystemChat(ref msg) if &**msg == "hello own"
    ));

    // PlayerList ALL, ServerIp and UuidOther for another player: blocked,
    // so no reply is written back to the backend.
    for req in [
        BungeeRequest::PlayerList {
            server: "ALL".into(),
        },
        BungeeRequest::ServerIp {
            server: "lobby".into(),
        },
        BungeeRequest::UuidOther {
            player: "Bob".into(),
        },
    ] {
        assert!(dispatch!(req.clone()).is_none());
        let blocked = tokio::time::timeout(
            Duration::from_millis(150),
            read_next_frame(&mut backend_peer, &mut backend_buf, 65536),
        )
        .await;
        assert!(
            blocked.is_err(),
            "unprivileged request must not produce a reply: {req:?}"
        );
    }

    // Single-server PlayerList and UuidOther for the own player: allowed.
    assert!(
        dispatch!(BungeeRequest::PlayerList {
            server: "lobby".into()
        })
        .is_none()
    );
    let frame = tokio::time::timeout(
        Duration::from_secs(2),
        read_next_frame(&mut backend_peer, &mut backend_buf, 65536),
    )
    .await
    .expect("PlayerList reply must arrive")
    .unwrap()
    .expect("PlayerList reply frame");
    let reply: PlayServerboundPluginMessage = frame.decode_as().unwrap();
    assert!(matches!(
        super::plugin_msg::parse_bungee_request(&reply.data),
        Some(BungeeRequest::PlayerList { .. })
    ));

    // Specific-server PlayerList for a server OTHER than the
    // session's own ("lobby"): unprivileged backend gets no reply.
    assert!(
        dispatch!(BungeeRequest::PlayerList {
            server: "survival".into()
        })
        .is_none()
    );
    let blocked = tokio::time::timeout(
        Duration::from_millis(150),
        read_next_frame(&mut backend_peer, &mut backend_buf, 65536),
    )
    .await;
    assert!(
        blocked.is_err(),
        "unprivileged PlayerList for another server must not produce a reply"
    );

    assert!(
        dispatch!(BungeeRequest::UuidOther {
            player: "Alice".into()
        })
        .is_none()
    );
    let frame = tokio::time::timeout(
        Duration::from_secs(2),
        read_next_frame(&mut backend_peer, &mut backend_buf, 65536),
    )
    .await
    .expect("UuidOther reply must arrive")
    .unwrap()
    .expect("UuidOther reply frame");
    let reply: PlayServerboundPluginMessage = frame.decode_as().unwrap();
    assert!(matches!(
        super::plugin_msg::parse_bungee_request(&reply.data),
        Some(BungeeRequest::UuidOther { .. })
    ));
}

#[tokio::test]
async fn e2e_initial_login_start_carries_verified_identity_uuid() {
    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();

    let backend_task = tokio::spawn(async move {
        let (mut sock, _) = backend_listener.accept().await.unwrap();
        let mut buf = BytesMut::new();
        let _ = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<Handshake>()
            .unwrap();
        let login = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<LoginStart>()
            .unwrap();
        let mut out = BytesMut::new();
        encode_packet(
            &LoginSuccess {
                uuid: login.player_uuid,
                username: login.username.clone(),
                properties: Vec::new(),
                session_id: Uuid::nil(),
            },
            &mut out,
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();
        login.player_uuid
    });

    let cfg = test_config(Some(backend_addr), ForwardingMode::None);
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let state = Arc::new(ProxyState::new(cfg, RadonManager::new(), None));
    let server_state = Arc::clone(&state);
    tokio::spawn(async move {
        let (stream, peer) = proxy_listener.accept().await.unwrap();
        handle_connection(stream, peer, server_state).await;
    });

    // Offline mode: identity UUID is derived from the username by the
    // proxy; the client-supplied UUID below must not reach the backend.
    let bogus_uuid = Uuid::from_u128(0xdead_beef);
    let mut client = TcpStream::connect(proxy_addr).await.unwrap();
    let mut out = BytesMut::new();
    encode_packet(
        &Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "localhost".into(),
            server_port: proxy_addr.port(),
            next_state: ConnectionState::Login,
        },
        &mut out,
    )
    .unwrap();
    encode_packet(
        &LoginStart {
            username: "VerifiedUser".into(),
            player_uuid: bogus_uuid,
        },
        &mut out,
    )
    .unwrap();
    client.write_all(&out).await.unwrap();

    let backend_uuid = backend_task.await.unwrap();
    let verified_uuid = offline_player_uuid("VerifiedUser");
    assert_eq!(backend_uuid, verified_uuid);
    assert_ne!(backend_uuid, bogus_uuid);

    let mut in_buf = BytesMut::new();
    let success = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<LoginSuccess>()
        .unwrap();
    assert_eq!(success.uuid, verified_uuid);
}

#[test]
fn glist_and_server_list_filter_restricted_servers() {
    let mut cfg = test_config(None, ForwardingMode::None);
    cfg.servers
        .insert("public".into(), "127.0.0.1:25571".parse().unwrap());
    cfg.servers
        .insert("vip".into(), "127.0.0.1:25572".parse().unwrap());
    cfg.restricted_servers
        .insert("vip".into(), ["vipuser".to_owned()].into_iter().collect());
    cfg.admins.insert("admin".to_owned());

    let state = ProxyState::new(cfg.clone(), RadonManager::new(), None);

    // Guest: restricted server must not be enumerated.
    let glist = format_glist_message(&state, "guest", &cfg);
    assert!(glist.contains("public:"), "guest glist: {glist}");
    assert!(!glist.contains("vip:"), "guest glist leaks vip: {glist}");
    let list = format_server_list_message(&state, "guest", Some("public"), &cfg);
    assert!(list.contains("public*"), "guest list: {list}");
    assert!(!list.contains("vip"), "guest list leaks vip: {list}");

    // Allowed user and admin see both (admins bypass restricted_servers).
    for user in ["vipuser", "admin"] {
        let glist = format_glist_message(&state, user, &cfg);
        assert!(glist.contains("vip:"), "{user} glist: {glist}");
        let list = format_server_list_message(&state, user, None, &cfg);
        assert!(list.contains("vip"), "{user} list: {list}");
    }

    // Unknown-server hints filter the same way (no restricted leak).
    let unknown_guest = format_unknown_server_message("nope", "guest", &cfg);
    assert!(
        unknown_guest.contains("public"),
        "guest known list: {unknown_guest}"
    );
    assert!(
        !unknown_guest.contains("vip"),
        "guest unknown-server hint leaks vip: {unknown_guest}"
    );
    let unknown_vip = format_unknown_server_message("nope", "vipuser", &cfg);
    assert!(
        unknown_vip.contains("vip"),
        "vipuser known list: {unknown_vip}"
    );
}

#[test]
fn duplicate_login_cooldown_blocks_repeat_kicks() {
    let cfg = test_config(None, ForwardingMode::None);
    let state = ProxyState::new(cfg, RadonManager::new(), None);

    assert!(!state.duplicate_login_cooling_down("victim"));
    state.record_duplicate_login_kick("victim");
    assert!(state.duplicate_login_cooling_down("victim"));
    assert!(!state.duplicate_login_cooling_down("other"));

    // An expired record no longer cools down (and is dropped on check).
    {
        let mut guard = state
            .duplicate_login_kicks
            .lock()
            .expect("duplicate_login_kicks poisoned");
        guard.insert(
            "stale".to_owned(),
            std::time::Instant::now() - DUPLICATE_LOGIN_COOLDOWN - Duration::from_secs(1),
        );
    }
    assert!(!state.duplicate_login_cooling_down("stale"));
    assert!(
        state
            .duplicate_login_kicks
            .lock()
            .expect("duplicate_login_kicks poisoned")
            .get("stale")
            .is_none()
    );
}

#[test]
fn constant_time_eq_and_generic_login_failure_message() {
    assert!(constant_time_eq(b"abcd", b"abcd"));
    assert!(!constant_time_eq(b"abcd", b"abce"));
    assert!(!constant_time_eq(b"abcd", b"abc"));
    assert!(!constant_time_eq(b"", b"x"));
    assert!(constant_time_eq(b"", b""));

    // All RSA decrypt/token failures share this one reason.
    assert_eq!(LOGIN_VERIFY_FAILED_MESSAGE, "Failed to verify login");
}

fn status_payload_for(protocol: i32) -> StatusPayload {
    StatusPayload {
        version: StatusVersion {
            name: format!("v{protocol}"),
            protocol,
        },
        players: None,
        description: TextComponent::text(format!("proto {protocol}")),
        favicon: None,
        enforces_secure_chat: None,
        modinfo: None,
    }
}

#[tokio::test]
async fn passthrough_cache_keeps_protocols_separate_and_coalesces() {
    use std::sync::atomic::AtomicUsize;

    let cache = Arc::new(PassthroughCache::default());
    let fetches = Arc::new(AtomicUsize::new(0));
    let counting_fetch = |protocol: i32, fetches: Arc<AtomicUsize>| {
        move || {
            let fetches = Arc::clone(&fetches);
            async move {
                fetches.fetch_add(1, Ordering::Relaxed);
                Some(status_payload_for(protocol))
            }
        }
    };

    // Two protocols coexist: fetching 764 must not evict 47 (the old
    // single-slot cache thrashed on alternating-protocol pings).
    let a = cache
        .get_or_fetch(47, counting_fetch(47, Arc::clone(&fetches)))
        .await
        .unwrap();
    let b = cache
        .get_or_fetch(764, counting_fetch(764, Arc::clone(&fetches)))
        .await
        .unwrap();
    assert_eq!(a.payload.version.protocol, 47);
    assert_eq!(b.payload.version.protocol, 764);

    // A repeat fetch for 47 within the TTL is served from cache.
    let a2 = cache
        .get_or_fetch(47, || async { panic!("must not refetch within TTL") })
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&a, &a2));
    assert_eq!(fetches.load(Ordering::Relaxed), 2);

    // Concurrent same-protocol fetches coalesce onto one in-flight fetch.
    let cache = Arc::new(PassthroughCache::default());
    let fetches = Arc::new(AtomicUsize::new(0));
    let spawn_fetch = |cache: Arc<PassthroughCache>, fetches: Arc<AtomicUsize>| {
        tokio::spawn(async move {
            cache
                .get_or_fetch(763, move || {
                    let fetches = Arc::clone(&fetches);
                    async move {
                        fetches.fetch_add(1, Ordering::Relaxed);
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        Some(status_payload_for(763))
                    }
                })
                .await
        })
    };
    let (r1, r2) = tokio::join!(
        spawn_fetch(Arc::clone(&cache), Arc::clone(&fetches)),
        spawn_fetch(Arc::clone(&cache), Arc::clone(&fetches)),
    );
    let r1 = r1.unwrap().unwrap();
    let r2 = r2.unwrap().unwrap();
    assert!(Arc::ptr_eq(&r1, &r2));
    assert_eq!(fetches.load(Ordering::Relaxed), 1);

    // A failed fetch is not cached: the next caller retries the backend.
    let failed = cache.get_or_fetch(999, || async { None }).await;
    assert!(failed.is_none());
    let retried = cache
        .get_or_fetch(999, || async { Some(status_payload_for(999)) })
        .await
        .unwrap();
    assert_eq!(retried.payload.version.protocol, 999);
}

#[test]
fn lock_recover_recovers_poisoned_mutex() {
    let mutex = Arc::new(Mutex::new(1usize));
    let holder = Arc::clone(&mutex);
    let _ = std::thread::spawn(move || {
        let _guard = holder.lock().unwrap();
        panic!("poison on purpose");
    })
    .join();
    // Poisoned: lock_recover hands back the guard instead of panicking.
    // (The mutex stays poisoned for plain `lock()`; recovery is per-access
    // through the helper, which is the point of routing every site via it.)
    assert_eq!(*lock_recover(&mutex, "test"), 1);
    *lock_recover(&mutex, "test") = 2;
    assert_eq!(*lock_recover(&mutex, "test"), 2);
}

// ---------------------------------------------------------------------------
// Reconnect-engine integration helpers: scripted fake backend incarnations
// and a scripted fake client, shared by the seamless/fast-reconfigure tests
// below. Backend tasks collect the frames they receive and report them to
// the test body over oneshot channels so assertions live in the test, not
// inside spawned tasks. All blocking reads carry a 10 s timeout that panics
// with context; the only sleeps are restart-simulation delays (backend1
// drop settle + the 500 ms rebind gap, mirroring the older seamless test).
// ---------------------------------------------------------------------------

use rad_core::packet::Packet as _;

const RT_TIMEOUT_SECS: u64 = 10;
type RtFrame = (i32, Vec<u8>);
type RtFrames = Vec<RtFrame>;

fn rt_ids() -> &'static super::reconnect::protocol_ids::ProtocolReconnectIds {
    super::reconnect::protocol_ids::ProtocolReconnectIds::for_version(777)
        .expect("protocol 777 reconnect ids")
}

fn rt_varint(value: i32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut v = value;
    loop {
        let mut byte = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if v == 0 {
            break;
        }
    }
    out
}

fn rt_string_bytes(value: &str) -> Vec<u8> {
    let mut out = BytesMut::new();
    rad_core::types::write_string(&mut out, value, 32_767).unwrap();
    out.to_vec()
}

/// AddResourcePack-shaped payload: UUID + URL string + hash string.
fn rt_pack_payload(uuid: [u8; 16], trailer: &str) -> Vec<u8> {
    let mut out = uuid.to_vec();
    out.extend_from_slice(&rt_string_bytes("https://example.invalid/pack.zip"));
    out.extend_from_slice(&rt_string_bytes(trailer));
    out
}

fn rt_plugin_payload(channel: &str, data: &[u8]) -> Vec<u8> {
    let mut out = rt_string_bytes(channel);
    out.extend_from_slice(data);
    out
}

fn rt_payload<P: rad_core::packet::Packet>(pkt: &P) -> Vec<u8> {
    let mut out = BytesMut::new();
    pkt.encode_body(&mut out).unwrap();
    out.to_vec()
}

fn rt_decode<P: rad_core::packet::Packet>(frame: &RtFrame) -> P {
    P::decode_body(&mut &frame.1[..]).unwrap()
}

fn rt_play_login_id() -> i32 {
    <rad_core::packet::play::PlayLogin as rad_core::packet::Packet>::ID
}

async fn rt_next<S>(
    stream: &mut S,
    buf: &mut BytesMut,
    comp: Option<CompressionConfig>,
    ctx: &str,
) -> Option<RtFrame>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    match tokio::time::timeout(
        Duration::from_secs(RT_TIMEOUT_SECS),
        read_next_frame_with_compression(stream, buf, 65536, comp),
    )
    .await
    {
        Ok(Ok(Some(frame))) => Some((frame.id, Vec::from(&frame.payload[..]))),
        Ok(Ok(None)) => None,
        Ok(Err(e)) => panic!("{ctx}: frame read failed: {e:?}"),
        Err(_) => panic!("{ctx}: timed out after {RT_TIMEOUT_SECS}s waiting for a frame"),
    }
}

async fn rt_start_proxy(cfg: ProxyConfig) -> (SocketAddr, Arc<ProxyState>) {
    let state = Arc::new(ProxyState::new(cfg, RadonManager::new(), None));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_state = Arc::clone(&state);
    tokio::spawn(async move {
        while let Ok((stream, peer)) = listener.accept().await {
            let s = Arc::clone(&server_state);
            tokio::spawn(async move {
                handle_connection(stream, peer, s).await;
            });
        }
    });
    (addr, state)
}

fn rt_reconnect_config(
    backend_addr: SocketAddr,
    mode: crate::config::ReconnectMode,
) -> ProxyConfig {
    let mut cfg = test_config(Some(backend_addr), ForwardingMode::None);
    cfg.seamless_restart = true;
    cfg.seamless_restart_timeout_secs = 15;
    cfg.seamless_restart_poll_ms = 100;
    cfg.reconnect_mode = mode;
    cfg
}

fn rt_assert_metrics(state: &Arc<ProxyState>, ok: u64, hash: u64, challenge: u64, fast: u64) {
    let snap = state.metrics.snapshot();
    assert_eq!(
        (
            snap.reconnect_seamless_ok,
            snap.reconnect_seamless_fallback_hash,
            snap.reconnect_seamless_fallback_challenge,
            snap.reconnect_fast_reconfig_ok,
        ),
        (ok, hash, challenge, fast),
        "reconnect metrics (seamless_ok, fallback_hash, fallback_challenge, fast_ok): {snap:?}"
    );
}

/// One accepted fake-backend login: status probes answered, LoginStart read,
/// optional `SetCompression` + `LoginSuccess` sent, `LoginAcknowledged` read.
struct RtBackend {
    sock: TcpStream,
    buf: BytesMut,
    comp: Option<CompressionConfig>,
}

async fn rt_backend_accept_login(
    listener: &TcpListener,
    compression_threshold: Option<i32>,
) -> RtBackend {
    loop {
        let (mut conn, _) =
            tokio::time::timeout(Duration::from_secs(RT_TIMEOUT_SECS), listener.accept())
                .await
                .expect("fake backend: timed out accepting a connection")
                .unwrap();
        let mut buf = BytesMut::new();
        let hs_frame = rt_next(&mut conn, &mut buf, None, "fake backend handshake")
            .await
            .expect("fake backend: probe/login connection closed before handshake");
        let hs: Handshake = rt_decode(&hs_frame);
        if hs.next_state == ConnectionState::Status {
            let _sr_frame = rt_next(&mut conn, &mut buf, None, "fake backend status request")
                .await
                .expect("fake backend: status probe closed early");
            let mut out = BytesMut::new();
            encode_packet(
                &StatusResponse {
                    json: r#"{"version":{"name":"26.3","protocol":777},"players":{"max":100,"online":0},"description":{"text":"ok"}}"#.to_owned(),
                },
                &mut out,
            )
            .unwrap();
            conn.write_all(&out).await.unwrap();
            continue;
        }
        let ls_frame = rt_next(&mut conn, &mut buf, None, "fake backend login start")
            .await
            .expect("fake backend: login connection closed before LoginStart");
        let ls: LoginStart = rt_decode(&ls_frame);
        let comp = compression_threshold.map(|t| CompressionConfig::new(t as usize));
        let mut out = BytesMut::new();
        if let Some(threshold) = compression_threshold {
            encode_packet(
                &SetCompression {
                    threshold: VarInt(threshold),
                },
                &mut out,
            )
            .unwrap();
        }
        encode_packet_with_compression(
            &LoginSuccess {
                uuid: ls.player_uuid,
                username: ls.username,
                properties: Vec::new(),
                session_id: Uuid::nil(),
            },
            &mut out,
            comp.map(|c| c.threshold),
        )
        .unwrap();
        conn.write_all(&out).await.unwrap();
        let ack = rt_next(&mut conn, &mut buf, comp, "fake backend login acknowledged")
            .await
            .expect("fake backend: login connection closed before LoginAcknowledged");
        assert_eq!(ack.0, LoginAcknowledged::ID, "fake backend login ack id");
        return RtBackend {
            sock: conn,
            buf,
            comp,
        };
    }
}

impl RtBackend {
    async fn send_frames(&mut self, frames: &[RtFrame]) {
        let mut out = BytesMut::new();
        for (id, payload) in frames {
            rad_core::codec::encode_frame_with_compression(
                *id,
                payload,
                &mut out,
                self.comp.map(|c| c.threshold),
            )
            .unwrap();
        }
        self.sock.write_all(&out).await.unwrap();
    }

    async fn send_packet<P: rad_core::packet::Packet>(&mut self, pkt: &P) {
        let mut out = BytesMut::new();
        encode_packet_with_compression(pkt, &mut out, self.comp.map(|c| c.threshold)).unwrap();
        self.sock.write_all(&out).await.unwrap();
    }

    async fn send_finish(&mut self) {
        self.send_packet(&FinishConfiguration).await;
    }

    /// Reads until every `(id, count)` in `wants` has been seen; panics on
    /// EOF/timeout. Returns every frame collected along the way.
    async fn collect_until_ids(&mut self, wants: &[(i32, usize)], ctx: &str) -> RtFrames {
        let mut got: RtFrames = Vec::new();
        loop {
            if wants
                .iter()
                .all(|(id, n)| got.iter().filter(|(fid, _)| fid == id).count() >= *n)
            {
                return got;
            }
            let frame = rt_next(&mut self.sock, &mut self.buf, self.comp, ctx)
                .await
                .unwrap_or_else(|| panic!("{ctx}: backend connection closed; collected {got:?}"));
            got.push(frame);
        }
    }

    /// Reads until `AcknowledgeFinishConfiguration` or EOF. The boolean is
    /// whether the ack arrived (silent-fallback connections are dropped by
    /// the proxy before any ack, which is an expected outcome here).
    async fn collect_until_finish_ack(&mut self, ctx: &str) -> (RtFrames, bool) {
        let mut got: RtFrames = Vec::new();
        loop {
            match tokio::time::timeout(
                Duration::from_secs(RT_TIMEOUT_SECS),
                read_next_frame_with_compression(&mut self.sock, &mut self.buf, 65536, self.comp),
            )
            .await
            {
                Ok(Ok(Some(frame))) => {
                    let done = frame.id == rt_ids().sb_ack_finish_config;
                    got.push((frame.id, Vec::from(&frame.payload[..])));
                    if done {
                        return (got, true);
                    }
                }
                // On macOS/BSD, closing a socket with unread bytes (e.g. when
                // the proxy aborts a silent attempt after an unknown cookie
                // challenge before draining trailing frames) sends TCP RST
                // instead of FIN. Treat peer reset/EOF as closed.
                Ok(Ok(None)) => return (got, false),
                Ok(Err(rad_core::error::Error::Io(ref e)))
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::ConnectionReset
                            | std::io::ErrorKind::BrokenPipe
                            | std::io::ErrorKind::UnexpectedEof
                    ) =>
                {
                    return (got, false);
                }
                Ok(Err(e)) => panic!("{ctx}: frame read failed: {e:?}"),
                Err(_) => panic!("{ctx}: timed out after {RT_TIMEOUT_SECS}s waiting for a frame"),
            }
        }
    }

    async fn read_move(&mut self, ctx: &str) -> RtFrame {
        loop {
            let frame = rt_next(&mut self.sock, &mut self.buf, self.comp, ctx)
                .await
                .unwrap_or_else(|| {
                    panic!("{ctx}: backend connection closed awaiting MovePlayerPos")
                });
            if frame.0 == MovePlayerPos::ID {
                return frame;
            }
        }
    }
}

/// Serves backend incarnation 1: login, scripted Configuration (waiting for
/// the client's recorded replies before Finish so the proxy transcript
/// captures them), scripted Play frames, then drop to trigger the hold.
fn rt_spawn_backend1(
    listener: TcpListener,
    compression_threshold: Option<i32>,
    config_frames: Vec<RtFrame>,
    wait_replies: Vec<(i32, usize)>,
    play_frames: Vec<RtFrame>,
) -> (
    tokio::task::JoinHandle<()>,
    tokio::sync::oneshot::Receiver<()>,
) {
    let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let mut backend = rt_backend_accept_login(&listener, compression_threshold).await;
        backend.send_frames(&config_frames).await;
        if !wait_replies.is_empty() {
            backend
                .collect_until_ids(&wait_replies, "backend1 config replies")
                .await;
        }
        backend.send_finish().await;
        let (_frames, acked) = backend
            .collect_until_finish_ack("backend1 finish ack")
            .await;
        assert!(
            acked,
            "backend1: proxy never acknowledged FinishConfiguration"
        );
        backend.send_frames(&play_frames).await;
        tokio::time::sleep(Duration::from_millis(60)).await;
        drop(backend.sock);
        drop(listener);
        let _ = dropped_tx.send(());
    });
    (task, dropped_rx)
}

struct RtBackendReport {
    config_frames: RtFrames,
    saw_finish_ack: bool,
}

/// Serves backend incarnation 2 for a successful silent reconnect: rebinds
/// the freed address after the restart delay, sends the identical scripted
/// Configuration + Finish, reports everything the proxy replayed to it,
/// sends PlayLogin, then reports the client's first MovePlayerPos.
fn rt_spawn_backend2_silent(
    addr: SocketAddr,
    compression_threshold: Option<i32>,
    config_frames: Vec<RtFrame>,
) -> (
    tokio::task::JoinHandle<()>,
    tokio::sync::oneshot::Receiver<RtBackendReport>,
    tokio::sync::oneshot::Receiver<RtFrame>,
) {
    let (report_tx, report_rx) = tokio::sync::oneshot::channel::<RtBackendReport>();
    let (move_tx, move_rx) = tokio::sync::oneshot::channel::<RtFrame>();
    let task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let listener = TcpListener::bind(addr).await.unwrap();
        let mut backend = rt_backend_accept_login(&listener, compression_threshold).await;
        backend.send_frames(&config_frames).await;
        backend.send_finish().await;
        let (frames, acked) = backend
            .collect_until_finish_ack("backend2 silent finish ack")
            .await;
        let _ = report_tx.send(RtBackendReport {
            config_frames: frames,
            saw_finish_ack: acked,
        });
        backend.send_packet(&test_play_login()).await;
        let mv = backend.read_move("backend2 silent play").await;
        let _ = move_tx.send(mv);
    });
    (task, report_rx, move_rx)
}

/// Incarnation 2 for the fallback tests: connection 1 is the failed silent
/// attempt (its config is sent wholesale; the proxy is expected to drop it
/// before the finish ack), connection 2 is the fast-reconfigure retry.
fn rt_spawn_backend2_fallback(
    addr: SocketAddr,
    attempt_frames: Vec<RtFrame>,
    fast_frames: Vec<RtFrame>,
    fast_wait_replies: Vec<(i32, usize)>,
) -> (
    tokio::task::JoinHandle<()>,
    tokio::sync::oneshot::Receiver<(RtBackendReport, RtBackendReport)>,
) {
    let (report_tx, report_rx) =
        tokio::sync::oneshot::channel::<(RtBackendReport, RtBackendReport)>();
    let task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let listener = TcpListener::bind(addr).await.unwrap();

        let mut attempt = rt_backend_accept_login(&listener, None).await;
        attempt.send_frames(&attempt_frames).await;
        attempt.send_finish().await;
        let (frames, acked) = attempt
            .collect_until_finish_ack("backend2 silent-attempt finish ack")
            .await;
        let attempt_report = RtBackendReport {
            config_frames: frames,
            saw_finish_ack: acked,
        };
        drop(attempt);

        let mut fast = rt_backend_accept_login(&listener, None).await;
        fast.send_frames(&fast_frames).await;
        if !fast_wait_replies.is_empty() {
            fast.collect_until_ids(&fast_wait_replies, "backend2 fast config replies")
                .await;
        }
        fast.send_finish().await;
        let (frames, acked) = fast
            .collect_until_finish_ack("backend2 fast finish ack")
            .await;
        let fast_report = RtBackendReport {
            config_frames: frames,
            saw_finish_ack: acked,
        };
        let _ = report_tx.send((attempt_report, fast_report));
        fast.send_packet(&test_play_login()).await;
    });
    (task, report_rx)
}

/// Scripted replies the fake client gives during a Configuration phase.
#[derive(Default)]
struct RtClientScript {
    /// `(pack uuid bytes, sb_resource_pack_response action VarInts)`.
    pack_actions: Vec<([u8; 16], Vec<i32>)>,
    /// `(plugin channel, reply data)` for `sb_plugin_message` replies.
    plugin_replies: Vec<(String, Vec<u8>)>,
}

struct RtClient {
    sock: TcpStream,
    buf: BytesMut,
    comp: Option<CompressionConfig>,
    saw_start_configuration: bool,
}

impl RtClient {
    async fn connect(proxy_addr: SocketAddr, username: &str) -> Self {
        let mut sock = TcpStream::connect(proxy_addr).await.unwrap();
        let mut out = BytesMut::new();
        encode_packet(
            &Handshake {
                protocol_version: VarInt(PROTOCOL_VERSION),
                server_address: "localhost".into(),
                server_port: proxy_addr.port(),
                next_state: ConnectionState::Login,
            },
            &mut out,
        )
        .unwrap();
        encode_packet(
            &LoginStart {
                username: username.into(),
                player_uuid: offline_player_uuid(username),
            },
            &mut out,
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();

        let mut buf = BytesMut::new();
        let mut comp: Option<CompressionConfig> = None;
        loop {
            let frame = rt_next(&mut sock, &mut buf, comp, "fake client login")
                .await
                .expect("fake client: proxy closed during login");
            if frame.0 == SetCompression::ID {
                let pkt: SetCompression = rt_decode(&frame);
                if pkt.threshold.0 >= 0 {
                    comp = Some(CompressionConfig::new(pkt.threshold.0 as usize));
                }
                continue;
            }
            assert_eq!(frame.0, LoginSuccess::ID, "fake client login success id");
            break;
        }

        let mut out = BytesMut::new();
        encode_packet_with_compression(&LoginAcknowledged, &mut out, comp.map(|c| c.threshold))
            .unwrap();
        rad_core::codec::encode_frame_with_compression(
            rt_ids().sb_client_info,
            b"client-info-v1",
            &mut out,
            comp.map(|c| c.threshold),
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();

        Self {
            sock,
            buf,
            comp,
            saw_start_configuration: false,
        }
    }

    async fn send_frame(&mut self, id: i32, payload: &[u8]) {
        let mut out = BytesMut::new();
        rad_core::codec::encode_frame_with_compression(
            id,
            payload,
            &mut out,
            self.comp.map(|c| c.threshold),
        )
        .unwrap();
        self.sock.write_all(&out).await.unwrap();
    }

    async fn next_frame(&mut self, ctx: &str) -> RtFrame {
        let frame = rt_next(&mut self.sock, &mut self.buf, self.comp, ctx)
            .await
            .unwrap_or_else(|| panic!("{ctx}: proxy closed the client connection"));
        if frame.0 == StartConfiguration::ID {
            self.saw_start_configuration = true;
        }
        frame
    }

    /// Drives one client-visible Configuration phase: answers scripted
    /// resource-pack/plugin challenges, acknowledges `StartConfiguration`
    /// when the fast path sends one, and acknowledges Finish (returning
    /// once the session is back in Play). Hold-period junk frames (restart
    /// chat, freeze teleports, boss bars, keepalives) are skipped.
    async fn run_configuration(&mut self, script: &RtClientScript, ctx: &str) {
        let ids = rt_ids();
        loop {
            let (id, payload) = self.next_frame(ctx).await;
            if id == StartConfiguration::ID {
                self.send_frame(ConfigurationAcknowledged::ID, &[]).await;
            } else if id == ids.cb_add_resource_pack && payload.len() >= 16 {
                let mut uuid = [0u8; 16];
                uuid.copy_from_slice(&payload[..16]);
                if let Some((_, actions)) = script
                    .pack_actions
                    .iter()
                    .find(|(stored, _)| *stored == uuid)
                {
                    for action in actions {
                        let mut reply = uuid.to_vec();
                        reply.extend_from_slice(&rt_varint(*action));
                        self.send_frame(ids.sb_resource_pack_response, &reply).await;
                    }
                }
            } else if id == ids.cb_plugin_message {
                let mut cur = &payload[..];
                if let Ok(channel) = rad_core::types::read_string(&mut cur, 32_767)
                    && let Some((_, data)) = script
                        .plugin_replies
                        .iter()
                        .find(|(stored, _)| *stored == channel)
                {
                    let reply = rt_plugin_payload(&channel, data);
                    self.send_frame(ids.sb_plugin_message, &reply).await;
                }
            } else if id == FinishConfiguration::ID {
                self.send_frame(AcknowledgeFinishConfiguration::ID, &[])
                    .await;
                return;
            }
        }
    }

    async fn read_until_id(&mut self, want: i32, ctx: &str) -> Vec<u8> {
        loop {
            let frame = self.next_frame(ctx).await;
            if frame.0 == want {
                return frame.1;
            }
        }
    }

    /// Collects Play frames until PlayLogin (inclusive).
    async fn read_until_play_login(&mut self, ctx: &str) -> RtFrames {
        let mut got = Vec::new();
        loop {
            let frame = self.next_frame(ctx).await;
            let done = frame.0 == rt_play_login_id();
            got.push(frame);
            if done {
                return got;
            }
        }
    }

    async fn send_move(&mut self, x: f64) {
        let mut out = BytesMut::new();
        encode_packet_with_compression(
            &MovePlayerPos {
                x,
                y: 64.0,
                z: 0.0,
                flags: 0x01,
            },
            &mut out,
            self.comp.map(|c| c.threshold),
        )
        .unwrap();
        self.sock.write_all(&out).await.unwrap();
    }
}

fn rt_sync_pos_frame() -> RtFrame {
    (
        SynchronizePlayerPosition::ID,
        rt_payload(&SynchronizePlayerPosition {
            teleport_id: VarInt(1),
            x: 10.5,
            y: 64.0,
            z: -3.5,
            vx: 0.0,
            vy: 0.0,
            vz: 0.0,
            yaw: 90.0,
            pitch: 0.0,
            flags: 0,
        }),
    )
}

fn rt_play_login_and_sync_frames() -> Vec<RtFrame> {
    vec![
        (rt_play_login_id(), rt_payload(&test_play_login())),
        rt_sync_pos_frame(),
    ]
}

#[tokio::test]
async fn seamless_vanilla_ui_cleanup_and_resource_pack() {
    let ids = rt_ids();
    let pack_uuid = *Uuid::from_u128(0xC0FFEE01).as_bytes();
    let tab_uuid = Uuid::from_u128(0xC0FFEE02);
    let boss_uuid = Uuid::from_u128(0xC0FFEE03);

    let config_frames = vec![
        (ids.cb_registry_data, b"reg-v1".to_vec()),
        (ids.cb_update_tags, b"tags-v1".to_vec()),
        (
            ids.cb_add_resource_pack,
            rt_pack_payload(pack_uuid, "hash-v1"),
        ),
    ];
    let script = RtClientScript {
        pack_actions: vec![(pack_uuid, vec![0, 3])],
        plugin_replies: Vec::new(),
    };

    let mut play_frames = vec![
        (
            ids.play_cb_player_info_update,
            rt_payload(&rad_core::packet::play::PlayerInfoUpdate {
                entries: vec![rad_core::packet::play::PlayerInfoAddEntry {
                    uuid: tab_uuid,
                    name: "TabMate".into(),
                    properties: Vec::new(),
                    game_mode: VarInt(0),
                    listed: true,
                    latency: VarInt(0),
                }],
            }),
        ),
        (
            ids.play_cb_boss_bar,
            rt_payload(&rad_core::packet::play::BossBar {
                uuid: boss_uuid,
                action: rad_core::packet::play::BossBarAction::Add {
                    title: NbtTag::String("Boss".into()),
                    health: 0.5,
                    color: rad_core::packet::play::BossBarColor::Red,
                    division: rad_core::packet::play::BossBarDivision::None,
                    flags: 0,
                },
            }),
        ),
    ];
    play_frames.extend(rt_play_login_and_sync_frames());

    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();
    let (backend1_task, dropped_rx) = rt_spawn_backend1(
        backend_listener,
        None,
        config_frames.clone(),
        vec![(ids.sb_resource_pack_response, 2)],
        play_frames,
    );

    let cfg = rt_reconnect_config(backend_addr, crate::config::ReconnectMode::Seamless);
    let (proxy_addr, state) = rt_start_proxy(cfg).await;

    let mut client = RtClient::connect(proxy_addr, "ReconnectTester").await;
    client.run_configuration(&script, "phase1 config").await;
    client
        .read_until_id(SynchronizePlayerPosition::ID, "phase1 sync pos")
        .await;
    dropped_rx.await.unwrap();
    let (backend2_task, report_rx, move_rx) =
        rt_spawn_backend2_silent(backend_addr, None, config_frames);

    let play_frames_seen = client
        .read_until_play_login("phase2 silent play login")
        .await;
    assert!(
        !client.saw_start_configuration,
        "silent reconnect must never send StartConfiguration"
    );
    let removed: rad_core::packet::play::PlayerInfoRemove = rt_decode(
        play_frames_seen
            .iter()
            .find(|f| f.0 == ids.play_cb_player_info_remove)
            .expect("expected synthetic PlayerInfoRemove cleanup"),
    );
    assert!(
        removed.uuids.contains(&tab_uuid),
        "PlayerInfoRemove must contain the tracked tab uuid: {removed:?}"
    );
    let bossbar: rad_core::packet::play::BossBar = rt_decode(
        play_frames_seen
            .iter()
            .find(|f| {
                f.0 == ids.play_cb_boss_bar && {
                    let bar = rt_decode::<rad_core::packet::play::BossBar>(f);
                    bar.uuid == boss_uuid
                        && matches!(bar.action, rad_core::packet::play::BossBarAction::Remove)
                }
            })
            .expect("expected synthetic BossBar Remove cleanup"),
    );
    assert_eq!(bossbar.uuid, boss_uuid);

    let report = tokio::time::timeout(Duration::from_secs(RT_TIMEOUT_SECS), report_rx)
        .await
        .expect("backend2 report timed out")
        .unwrap();
    assert!(report.saw_finish_ack, "backend2 must see the finish ack");
    let replayed: Vec<Vec<u8>> = report
        .config_frames
        .iter()
        .filter(|f| f.0 == ids.sb_resource_pack_response)
        .map(|f| f.1.clone())
        .collect();
    let expected: Vec<Vec<u8>> = [0, 3]
        .iter()
        .map(|action| {
            let mut p = pack_uuid.to_vec();
            p.extend_from_slice(&rt_varint(*action));
            p
        })
        .collect();
    assert_eq!(
        replayed, expected,
        "backend2 must receive the replayed ACCEPTED + SUCCESSFULLY_LOADED replies"
    );

    client.send_move(11.0).await;
    let mv = tokio::time::timeout(Duration::from_secs(RT_TIMEOUT_SECS), move_rx)
        .await
        .expect("backend2 move report timed out")
        .unwrap();
    let mv: MovePlayerPos = rt_decode(&mv);
    assert_eq!(mv.x, 11.0);

    backend1_task.await.unwrap();
    backend2_task.await.unwrap();
    drop(client);
    rt_assert_metrics(&state, 1, 0, 0, 0);
}

#[tokio::test]
async fn seamless_fabric_custom_payload_replay() {
    let ids = rt_ids();
    let channel = "fabric:registry/sync";
    let config_frames = vec![(ids.cb_plugin_message, rt_plugin_payload(channel, b"v1"))];
    let script = RtClientScript {
        pack_actions: Vec::new(),
        plugin_replies: vec![(channel.into(), b"resp1".to_vec())],
    };

    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();
    let (backend1_task, dropped_rx) = rt_spawn_backend1(
        backend_listener,
        None,
        config_frames.clone(),
        vec![(ids.sb_plugin_message, 1)],
        rt_play_login_and_sync_frames(),
    );

    let cfg = rt_reconnect_config(backend_addr, crate::config::ReconnectMode::Seamless);
    let (proxy_addr, state) = rt_start_proxy(cfg).await;

    let mut client = RtClient::connect(proxy_addr, "ReconnectTester").await;
    client.run_configuration(&script, "phase1 config").await;
    client
        .read_until_id(SynchronizePlayerPosition::ID, "phase1 sync pos")
        .await;
    dropped_rx.await.unwrap();
    let (backend2_task, report_rx, move_rx) =
        rt_spawn_backend2_silent(backend_addr, None, config_frames);

    let _play = client
        .read_until_play_login("phase2 silent play login")
        .await;
    assert!(
        !client.saw_start_configuration,
        "silent reconnect must never send StartConfiguration"
    );

    let report = tokio::time::timeout(Duration::from_secs(RT_TIMEOUT_SECS), report_rx)
        .await
        .expect("backend2 report timed out")
        .unwrap();
    assert!(report.saw_finish_ack, "backend2 must see the finish ack");
    let expected_reply = rt_plugin_payload(channel, b"resp1");
    assert!(
        report
            .config_frames
            .iter()
            .any(|f| f.0 == ids.sb_plugin_message && f.1 == expected_reply),
        "backend2 must receive the replayed fabric reply: {:?}",
        report.config_frames
    );

    client.send_move(7.0).await;
    let mv = tokio::time::timeout(Duration::from_secs(RT_TIMEOUT_SECS), move_rx)
        .await
        .expect("backend2 move report timed out")
        .unwrap();
    let mv: MovePlayerPos = rt_decode(&mv);
    assert_eq!(mv.x, 7.0);

    backend1_task.await.unwrap();
    backend2_task.await.unwrap();
    drop(client);
    rt_assert_metrics(&state, 1, 0, 0, 0);
}

#[tokio::test]
async fn hash_mismatch_falls_back_to_start_configuration() {
    let ids = rt_ids();
    let pack_uuid = *Uuid::from_u128(0xC0FFEE04).as_bytes();
    let phase1_frames = vec![
        (ids.cb_registry_data, b"reg-v1".to_vec()),
        (
            ids.cb_add_resource_pack,
            rt_pack_payload(pack_uuid, "hash-v1"),
        ),
    ];
    // Same UUID, different trailer bytes: deterministic hash differs.
    let phase2_frames = vec![
        (ids.cb_registry_data, b"reg-v1".to_vec()),
        (
            ids.cb_add_resource_pack,
            rt_pack_payload(pack_uuid, "hash-v2"),
        ),
    ];
    let script = RtClientScript {
        pack_actions: vec![(pack_uuid, vec![0, 3])],
        plugin_replies: Vec::new(),
    };

    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();
    let (backend1_task, dropped_rx) = rt_spawn_backend1(
        backend_listener,
        None,
        phase1_frames,
        vec![(ids.sb_resource_pack_response, 2)],
        rt_play_login_and_sync_frames(),
    );

    let cfg = rt_reconnect_config(backend_addr, crate::config::ReconnectMode::Seamless);
    let (proxy_addr, state) = rt_start_proxy(cfg).await;

    let mut client = RtClient::connect(proxy_addr, "ReconnectTester").await;
    client.run_configuration(&script, "phase1 config").await;
    client
        .read_until_id(SynchronizePlayerPosition::ID, "phase1 sync pos")
        .await;
    dropped_rx.await.unwrap();
    let (backend2_task, report_rx) = rt_spawn_backend2_fallback(
        backend_addr,
        phase2_frames.clone(),
        phase2_frames,
        vec![(ids.sb_resource_pack_response, 2)],
    );

    client
        .run_configuration(&script, "phase2 fast config")
        .await;
    assert!(
        client.saw_start_configuration,
        "hash mismatch must fall back to StartConfiguration"
    );
    let _play = client.read_until_play_login("phase2 fast play login").await;

    let (attempt, fast) = tokio::time::timeout(Duration::from_secs(RT_TIMEOUT_SECS), report_rx)
        .await
        .expect("backend2 report timed out")
        .unwrap();
    assert!(
        !attempt.saw_finish_ack,
        "silent attempt must be dropped at Finish on hash mismatch"
    );
    let replayed: Vec<&[u8]> = attempt
        .config_frames
        .iter()
        .filter(|f| f.0 == ids.sb_resource_pack_response)
        .map(|f| f.1.as_slice())
        .collect();
    assert_eq!(
        replayed.len(),
        2,
        "silent attempt replays both pack replies"
    );
    assert!(fast.saw_finish_ack, "fast retry must see the finish ack");

    backend1_task.await.unwrap();
    backend2_task.await.unwrap();
    drop(client);
    rt_assert_metrics(&state, 0, 1, 0, 1);
}

#[tokio::test]
async fn unknown_cookie_challenge_falls_back() {
    let ids = rt_ids();
    let channel = "fabric:registry/sync";
    let plugin_frame = (ids.cb_plugin_message, rt_plugin_payload(channel, b"v1"));
    let phase1_frames = vec![
        (ids.cb_registry_data, b"reg-v1".to_vec()),
        plugin_frame.clone(),
    ];
    let attempt_frames = vec![
        (ids.cb_registry_data, b"reg-v1".to_vec()),
        (ids.cb_cookie_request, rt_string_bytes("test:key")),
        plugin_frame.clone(),
    ];
    // Fast retry simply omits the cookie challenge.
    let fast_frames = vec![(ids.cb_registry_data, b"reg-v1".to_vec()), plugin_frame];
    let script = RtClientScript {
        pack_actions: Vec::new(),
        plugin_replies: vec![(channel.into(), b"resp1".to_vec())],
    };

    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();
    let (backend1_task, dropped_rx) = rt_spawn_backend1(
        backend_listener,
        None,
        phase1_frames,
        vec![(ids.sb_plugin_message, 1)],
        rt_play_login_and_sync_frames(),
    );

    let cfg = rt_reconnect_config(backend_addr, crate::config::ReconnectMode::Seamless);
    let (proxy_addr, state) = rt_start_proxy(cfg).await;

    let mut client = RtClient::connect(proxy_addr, "ReconnectTester").await;
    client.run_configuration(&script, "phase1 config").await;
    client
        .read_until_id(SynchronizePlayerPosition::ID, "phase1 sync pos")
        .await;
    dropped_rx.await.unwrap();
    let (backend2_task, report_rx) = rt_spawn_backend2_fallback(
        backend_addr,
        attempt_frames,
        fast_frames,
        vec![(ids.sb_plugin_message, 1)],
    );

    client
        .run_configuration(&script, "phase2 fast config")
        .await;
    assert!(
        client.saw_start_configuration,
        "unknown cookie challenge must fall back to StartConfiguration"
    );
    let _play = client.read_until_play_login("phase2 fast play login").await;

    let (attempt, fast) = tokio::time::timeout(Duration::from_secs(RT_TIMEOUT_SECS), report_rx)
        .await
        .expect("backend2 report timed out")
        .unwrap();
    assert!(
        !attempt.saw_finish_ack,
        "silent attempt must be dropped on the unknown cookie challenge"
    );
    assert!(
        !attempt
            .config_frames
            .iter()
            .any(|f| f.0 == ids.sb_cookie_response),
        "no cookie response may be invented for an unrecorded challenge"
    );
    assert!(fast.saw_finish_ack, "fast retry must see the finish ack");

    backend1_task.await.unwrap();
    backend2_task.await.unwrap();
    drop(client);
    rt_assert_metrics(&state, 0, 0, 1, 1);
}

#[tokio::test]
async fn fast_reconfigure_mode_always_start_configuration() {
    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();
    let (backend1_task, dropped_rx) = rt_spawn_backend1(
        backend_listener,
        None,
        Vec::new(),
        Vec::new(),
        rt_play_login_and_sync_frames(),
    );

    let cfg = rt_reconnect_config(backend_addr, crate::config::ReconnectMode::FastReconfigure);
    let (proxy_addr, state) = rt_start_proxy(cfg).await;

    let mut client = RtClient::connect(proxy_addr, "ReconnectTester").await;
    let empty_script = RtClientScript::default();
    client
        .run_configuration(&empty_script, "phase1 config")
        .await;
    client
        .read_until_id(SynchronizePlayerPosition::ID, "phase1 sync pos")
        .await;
    dropped_rx.await.unwrap();

    let backend2_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let listener = TcpListener::bind(backend_addr).await.unwrap();
        let mut backend = rt_backend_accept_login(&listener, None).await;
        backend.send_finish().await;
        let (_frames, acked) = backend
            .collect_until_finish_ack("backend2 fast finish ack")
            .await;
        assert!(
            acked,
            "backend2: proxy never acknowledged FinishConfiguration"
        );
        backend.send_packet(&test_play_login()).await;
    });

    client
        .run_configuration(&empty_script, "phase2 fast config")
        .await;
    assert!(
        client.saw_start_configuration,
        "fast_reconfigure mode must always send StartConfiguration"
    );
    let _play = client.read_until_play_login("phase2 fast play login").await;

    backend1_task.await.unwrap();
    backend2_task.await.unwrap();
    drop(client);
    rt_assert_metrics(&state, 0, 0, 0, 1);
}

#[tokio::test]
async fn seamless_with_changed_backend_compression() {
    let ids = rt_ids();
    let channel = "fabric:registry/sync";
    let config_frames = vec![
        (ids.cb_registry_data, b"reg-v1".to_vec()),
        (ids.cb_plugin_message, rt_plugin_payload(channel, b"v1")),
    ];
    let script = RtClientScript {
        pack_actions: Vec::new(),
        plugin_replies: vec![(channel.into(), b"resp1".to_vec())],
    };

    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();
    // Phase 1 negotiates compression 256 on both proxy hops.
    let (backend1_task, dropped_rx) = rt_spawn_backend1(
        backend_listener,
        Some(256),
        config_frames.clone(),
        vec![(ids.sb_plugin_message, 1)],
        rt_play_login_and_sync_frames(),
    );

    let cfg = rt_reconnect_config(backend_addr, crate::config::ReconnectMode::Seamless);
    let (proxy_addr, state) = rt_start_proxy(cfg).await;

    let mut client = RtClient::connect(proxy_addr, "ReconnectTester").await;
    assert_eq!(
        client.comp.map(|c| c.threshold),
        Some(256),
        "phase1 backend compression must propagate to the client"
    );
    client.run_configuration(&script, "phase1 config").await;
    client
        .read_until_id(SynchronizePlayerPosition::ID, "phase1 sync pos")
        .await;
    dropped_rx.await.unwrap();
    // Phase 2 sends no SetCompression: the proxy must transcode between
    // the still-compressed client hop and the uncompressed backend hop.
    let (backend2_task, report_rx, move_rx) =
        rt_spawn_backend2_silent(backend_addr, None, config_frames);

    let _play = client
        .read_until_play_login("phase2 silent play login")
        .await;
    assert!(
        !client.saw_start_configuration,
        "silent reconnect must never send StartConfiguration"
    );

    let report = tokio::time::timeout(Duration::from_secs(RT_TIMEOUT_SECS), report_rx)
        .await
        .expect("backend2 report timed out")
        .unwrap();
    assert!(report.saw_finish_ack, "backend2 must see the finish ack");

    client.send_move(42.0).await;
    let mv = tokio::time::timeout(Duration::from_secs(RT_TIMEOUT_SECS), move_rx)
        .await
        .expect("backend2 move report timed out")
        .unwrap();
    let mv: MovePlayerPos = rt_decode(&mv);
    assert_eq!(
        mv.x, 42.0,
        "compressed client move must reach backend2 decoded"
    );

    backend1_task.await.unwrap();
    backend2_task.await.unwrap();
    drop(client);
    rt_assert_metrics(&state, 1, 0, 0, 0);
}

#[tokio::test]
async fn e2e_play_state_packet_dropped_during_configuration() {
    // Regression for "Received unknown packet id 22" on the backend: a
    // client frame that is only valid in Play (custom_payload = 22) must
    // never be forwarded while the connection is in Configuration.
    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();

    let backend_task = tokio::spawn(async move {
        let (mut sock, _) = backend_listener.accept().await.unwrap();
        let mut buf = BytesMut::new();
        let _ = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap();
        let login = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<LoginStart>()
            .unwrap();
        let mut out = BytesMut::new();
        encode_packet(
            &LoginSuccess {
                uuid: login.player_uuid,
                username: login.username,
                properties: Vec::new(),
                session_id: Uuid::nil(),
            },
            &mut out,
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();
        let _ = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap();
        out.clear();
        encode_packet(&FinishConfiguration, &mut out).unwrap();
        sock.write_all(&out).await.unwrap();
        let _ = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap();
        out.clear();
        encode_packet(&test_play_login(), &mut out).unwrap();
        sock.write_all(&out).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Backend-initiated reconfiguration.
        out.clear();
        encode_packet(&StartConfiguration, &mut out).unwrap();
        sock.write_all(&out).await.unwrap();
        // Configuration keep-alive sent before the client acks: the client
        // still decodes Play ids, where 0x04 is block_changed_ack (VarInt),
        // so forwarding it yields "found 7 bytes extra". It must be deferred.
        out.clear();
        rad_core::codec::encode_frame_with_compression(4, &123i64.to_be_bytes(), &mut out, None)
            .unwrap();
        sock.write_all(&out).await.unwrap();
        // Wait for the client's Play ConfigurationAcknowledged.
        let mut before_ack = Vec::new();
        loop {
            let f = read_next_frame(&mut sock, &mut buf, 65536)
                .await
                .unwrap()
                .unwrap();
            before_ack.push(f.id);
            if f.id == ConfigurationAcknowledged::ID {
                break;
            }
        }
        assert!(
            !before_ack.contains(&22),
            "Play custom_payload (22) sent before the ack must be dropped, got {before_ack:?}"
        );
        assert!(
            !before_ack.contains(&4),
            "Configuration keep-alive leaked to a Play client before its ack: {before_ack:?}"
        );
        // Finish the reconfiguration and collect every frame the proxy
        // forwards until the client's finish ack: the bogus Play frame
        // must NOT be among them.
        out.clear();
        encode_packet(&FinishConfiguration, &mut out).unwrap();
        sock.write_all(&out).await.unwrap();
        let mut forwarded = Vec::new();
        loop {
            let f = read_next_frame(&mut sock, &mut buf, 65536)
                .await
                .unwrap()
                .unwrap();
            forwarded.push(f.id);
            if f.id == AcknowledgeFinishConfiguration::ID {
                break;
            }
        }
        assert!(
            !forwarded.contains(&22),
            "Play custom_payload (22) must be dropped in Configuration, got {forwarded:?}"
        );
        // Session continues: a Play keep-alive reaches the client.
        out.clear();
        encode_packet(&KeepAliveClientbound { id: 77 }, &mut out).unwrap();
        sock.write_all(&out).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
    });

    let cfg = test_config(Some(backend_addr), ForwardingMode::None);
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let state = Arc::new(ProxyState::new(cfg, RadonManager::new(), None));
    let server_state = Arc::clone(&state);
    tokio::spawn(async move {
        let (stream, peer) = proxy_listener.accept().await.unwrap();
        handle_connection(stream, peer, server_state).await;
    });

    let mut client = TcpStream::connect(proxy_addr).await.unwrap();
    let mut out = BytesMut::new();
    encode_packet(
        &Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "localhost".into(),
            server_port: proxy_addr.port(),
            next_state: ConnectionState::Login,
        },
        &mut out,
    )
    .unwrap();
    encode_packet(
        &LoginStart {
            username: "CfgDrop".into(),
            player_uuid: offline_player_uuid("CfgDrop"),
        },
        &mut out,
    )
    .unwrap();
    client.write_all(&out).await.unwrap();

    let mut in_buf = BytesMut::new();
    let _ = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<LoginSuccess>()
        .unwrap();
    out.clear();
    encode_packet(&rad_core::packet::login::LoginAcknowledged, &mut out).unwrap();
    client.write_all(&out).await.unwrap();
    let _ = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<FinishConfiguration>()
        .unwrap();
    out.clear();
    encode_packet(&AcknowledgeFinishConfiguration, &mut out).unwrap();
    client.write_all(&out).await.unwrap();
    // First Play packet: PlayLogin.
    let _ = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<rad_core::packet::play::PlayLogin>()
        .unwrap();

    // Backend-initiated reconfiguration reaches the client (skipping any
    // other Play packets the proxy emits in between, e.g. command tree).
    loop {
        let f = read_next_frame(&mut client, &mut in_buf, 65536)
            .await
            .unwrap()
            .unwrap();
        if f.id == StartConfiguration::ID {
            break;
        }
    }
    // Nothing from the backend may reach the client before the ack: the
    // keep-alive it just sent is deferred. Negative check, so it cannot
    // flake while the behaviour is correct (only a very slow buggy path
    // could slip past the timeout).
    let early = tokio::time::timeout(
        Duration::from_secs(1),
        read_next_frame(&mut client, &mut in_buf, 65536),
    )
    .await;
    let early_id = match &early {
        Ok(Ok(Some(f))) => Some(f.id),
        _ => None,
    };
    assert!(
        early.is_err(),
        "backend Configuration frame reached the Play client before its ack: early_id={early_id:?}"
    );
    out.clear();
    // A Play-only frame smuggled right before the ack (mod traffic during a
    // long resource-pack reload is the production trigger): the backend is
    // already in Configuration, so it must be dropped.
    rad_core::codec::encode_frame_with_compression(22, b"bogus-pre", &mut out, None).unwrap();
    encode_packet(&ConfigurationAcknowledged, &mut out).unwrap();
    client.write_all(&out).await.unwrap();

    // The keep-alive the backend sent during the window is released only
    // after the ack was processed, and before any later backend frame.
    let ka = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ka.id, 4, "deferred Configuration keep-alive");
    assert_eq!(ka.payload.len(), 8);
    out.clear();
    rad_core::codec::encode_frame_with_compression(4, &123i64.to_be_bytes(), &mut out, None)
        .unwrap();
    // A Play-only frame smuggled right after the ack.
    rad_core::codec::encode_frame_with_compression(22, b"bogus", &mut out, None).unwrap();
    client.write_all(&out).await.unwrap();

    let _ = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<FinishConfiguration>()
        .unwrap();
    out.clear();
    encode_packet(&AcknowledgeFinishConfiguration, &mut out).unwrap();
    client.write_all(&out).await.unwrap();

    // Session continues in Play after the second configuration.
    loop {
        let f = read_next_frame(&mut client, &mut in_buf, 65536)
            .await
            .unwrap()
            .unwrap();
        if f.id == KeepAliveClientbound::ID {
            let ka: KeepAliveClientbound = f.decode_as().unwrap();
            assert_eq!(ka.id, 77);
            break;
        }
    }
    backend_task.await.unwrap();
}

#[test]
fn handshake_host_limit_depends_on_forwarding_and_hooks() {
    assert_eq!(
        handshake_host_limit(&test_config(None, ForwardingMode::None), false),
        Handshake::MAX_ADDRESS_LEN
    );
    assert_eq!(
        handshake_host_limit(&test_config(None, ForwardingMode::Legacy), false),
        Handshake::MAX_FORWARDED_ADDRESS_LEN
    );
    assert_eq!(
        handshake_host_limit(&test_config(None, ForwardingMode::BungeeGuard), false),
        Handshake::MAX_FORWARDED_ADDRESS_LEN
    );
    // Modern forwarding carries identity in a plugin message, not the host.
    assert_eq!(
        handshake_host_limit(&test_config(None, ForwardingMode::Modern), false),
        Handshake::MAX_ADDRESS_LEN
    );
    // A handshake listener may read the raw host, so it gets the long cap.
    assert_eq!(
        handshake_host_limit(&test_config(None, ForwardingMode::None), true),
        Handshake::MAX_FORWARDED_ADDRESS_LEN
    );
}

#[tokio::test]
async fn e2e_transfer_intent_is_reencoded_as_transfer_to_backend() {
    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();
    let backend_task = tokio::spawn(async move {
        let (mut sock, _) = backend_listener.accept().await.unwrap();
        let mut buf = BytesMut::new();
        let hs_frame = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(hs_frame.id, Handshake::ID);
        assert_eq!(
            Handshake::peek_intent(&hs_frame.payload).unwrap(),
            HandshakeIntent::Transfer,
            "proxy must not collapse transfer to a plain login on the backend leg"
        );
        let _login = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap();
        let mut out = BytesMut::new();
        encode_packet(
            &LoginSuccess {
                uuid: offline_player_uuid("TransferUser"),
                username: "TransferUser".into(),
                properties: Vec::new(),
                session_id: Uuid::nil(),
            },
            &mut out,
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();
    });

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let state = Arc::new(ProxyState::new(
        test_config(Some(backend_addr), ForwardingMode::None),
        RadonManager::new(),
        None,
    ));
    tokio::spawn(async move {
        let (stream, peer) = proxy_listener.accept().await.unwrap();
        handle_connection(stream, peer, state).await;
    });

    let mut client = TcpStream::connect(proxy_addr).await.unwrap();
    let hs = Handshake {
        protocol_version: VarInt(PROTOCOL_VERSION),
        server_address: "localhost".into(),
        server_port: proxy_addr.port(),
        next_state: ConnectionState::Login,
    };
    let mut out = BytesMut::new();
    hs.encode_with_intent(
        HandshakeIntent::Transfer,
        Handshake::MAX_ADDRESS_LEN,
        &mut out,
    )
    .unwrap();
    encode_packet(
        &LoginStart {
            username: "TransferUser".into(),
            player_uuid: offline_player_uuid("TransferUser"),
        },
        &mut out,
    )
    .unwrap();
    client.write_all(&out).await.unwrap();

    let mut in_buf = BytesMut::new();
    let success = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<LoginSuccess>()
        .unwrap();
    assert_eq!(success.username, "TransferUser");
    backend_task.await.unwrap();
}

#[tokio::test]
async fn e2e_legacy_forwarding_accepts_long_nul_bearing_host() {
    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();
    let backend_task = tokio::spawn(async move {
        let (mut sock, _) = backend_listener.accept().await.unwrap();
        let mut buf = BytesMut::new();
        let hs = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap()
            .decode_as::<Handshake>()
            .unwrap();
        // The proxy strips the client-supplied NUL data and rewrites the
        // host with the authenticated identity, keeping it short.
        assert!(hs.server_address.starts_with("localhost\0"));
        assert!(!hs.server_address.contains(&"x".repeat(64)[..]));
        let _login = read_next_frame(&mut sock, &mut buf, 65536)
            .await
            .unwrap()
            .unwrap();
        let mut out = BytesMut::new();
        encode_packet(
            &LoginSuccess {
                uuid: offline_player_uuid("LongHost"),
                username: "LongHost".into(),
                properties: Vec::new(),
                session_id: Uuid::nil(),
            },
            &mut out,
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();
    });

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let state = Arc::new(ProxyState::new(
        test_config(Some(backend_addr), ForwardingMode::Legacy),
        RadonManager::new(),
        None,
    ));
    tokio::spawn(async move {
        let (stream, peer) = proxy_listener.accept().await.unwrap();
        handle_connection(stream, peer, state).await;
    });

    let mut client = TcpStream::connect(proxy_addr).await.unwrap();
    // 2 000-byte host: over both the 512-byte stack fast path and the 1 KiB
    // handshake frame limit, only legal because legacy forwarding is on.
    let hs = Handshake {
        protocol_version: VarInt(PROTOCOL_VERSION),
        server_address: format!("localhost\0{}", "x".repeat(2000)),
        server_port: proxy_addr.port(),
        next_state: ConnectionState::Login,
    };
    let mut out = BytesMut::new();
    hs.encode_with_intent(
        HandshakeIntent::Login,
        Handshake::MAX_FORWARDED_ADDRESS_LEN,
        &mut out,
    )
    .unwrap();
    encode_packet(
        &LoginStart {
            username: "LongHost".into(),
            player_uuid: offline_player_uuid("LongHost"),
        },
        &mut out,
    )
    .unwrap();
    client.write_all(&out).await.unwrap();

    let mut in_buf = BytesMut::new();
    let success = read_next_frame(&mut client, &mut in_buf, 65536)
        .await
        .unwrap()
        .unwrap()
        .decode_as::<LoginSuccess>()
        .unwrap();
    assert_eq!(success.username, "LongHost");
    backend_task.await.unwrap();
}

#[test]
fn status_version_name_includes_minecraft_version() {
    assert_eq!(format_status_version_name(777, None), "RadProxy 26.3");
    assert_eq!(format_status_version_name(778, None), "RadProxy 26.4");
    assert_eq!(format_status_version_name(779, None), "RadProxy 26.4.1");
    assert_eq!(
        format_status_version_name(769, Some("Paper 1.21.4")),
        "RadProxy 1.21.4"
    );
    assert_eq!(
        format_status_version_name(769, Some("1.21.4")),
        "RadProxy 1.21.4"
    );
    assert_eq!(format_status_version_name(999, None), "RadProxy 26.3");
}

#[tokio::test]
async fn online_mode_incompatible_protocol_gets_clean_login_disconnect() {
    // 763 (pre-1.20.5) and 780 (unknown future) stay incompatible;
    // 778/779 moved to the X25519 flow and are covered separately below.
    for proto in [763, 780] {
        let mut cfg = test_config(None, ForwardingMode::None);
        cfg.online_mode = true;
        let state = Arc::new(ProxyState::new(cfg, RadonManager::new(), None));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_state = Arc::clone(&state);
        let server_task = tokio::spawn(async move {
            let (stream, peer) = listener.accept().await.unwrap();
            handle_connection(stream, peer, server_state).await;
        });

        let mut client = TcpStream::connect(addr).await.unwrap();
        let mut out = BytesMut::new();
        encode_packet(
            &Handshake {
                protocol_version: VarInt(proto),
                server_address: "localhost".into(),
                server_port: addr.port(),
                next_state: ConnectionState::Login,
            },
            &mut out,
        )
        .unwrap();
        encode_packet(
            &LoginStart {
                username: "VersionCheck".into(),
                player_uuid: offline_player_uuid("VersionCheck"),
            },
            &mut out,
        )
        .unwrap();
        client.write_all(&out).await.unwrap();

        let mut in_buf = BytesMut::new();
        let frame = read_next_frame(&mut client, &mut in_buf, 65536)
            .await
            .unwrap()
            .expect("proxy must reply with LoginDisconnect");
        assert_eq!(
            frame.id,
            LoginDisconnect::ID,
            "proto {proto} must receive LoginDisconnect, not EncryptionRequest"
        );
        let disc: LoginDisconnect = frame.decode_as().unwrap();
        assert!(
            disc.reason_json.contains("version") && disc.reason_json.contains("26.3"),
            "unexpected disconnect reason for proto {proto}: {}",
            disc.reason_json
        );
        server_task.await.unwrap();
    }
}

#[tokio::test]
async fn online_mode_264_sends_key_packet_and_checks_integrity_signature() {
    for proto in [778, 779] {
        // Correct-signature arm reaches the Mojang stage; tampered arm
        // must stop at the generic verify failure. Both are disconnects
        // (no real Mojang session in tests), distinguished by reason.
        for tamper in [false, true] {
            let mut cfg = test_config(None, ForwardingMode::None);
            cfg.online_mode = true;
            let state = Arc::new(ProxyState::new(cfg, RadonManager::new(), None));
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server_state = Arc::clone(&state);
            let server_task = tokio::spawn(async move {
                let (stream, peer) = listener.accept().await.unwrap();
                handle_connection(stream, peer, server_state).await;
            });

            let mut client = TcpStream::connect(addr).await.unwrap();
            let mut out = BytesMut::new();
            encode_packet(
                &Handshake {
                    protocol_version: VarInt(proto),
                    server_address: "localhost".into(),
                    server_port: addr.port(),
                    next_state: ConnectionState::Login,
                },
                &mut out,
            )
            .unwrap();
            encode_packet(
                &LoginStart {
                    username: "KeyCheck".into(),
                    player_uuid: offline_player_uuid("KeyCheck"),
                },
                &mut out,
            )
            .unwrap();
            client.write_all(&out).await.unwrap();

            let mut in_buf = BytesMut::new();
            let key_frame = tokio::time::timeout(
                Duration::from_secs(10),
                read_next_frame(&mut client, &mut in_buf, 65536),
            )
            .await
            .unwrap()
            .unwrap()
            .expect("proxy must send ClientboundKeyPacket");
            assert_eq!(
                key_frame.id,
                ClientboundKeyPacket::ID,
                "proto {proto} must receive the 26.4 key packet"
            );
            let key_req: ClientboundKeyPacket = key_frame.decode_as().unwrap();
            assert_eq!(key_req.server_id, "server");
            assert!(key_req.should_authenticate);
            assert_eq!(key_req.public_key.len(), 44, "X25519 SPKI DER");

            // Client side of the exchange, derived with RadCore crypto.
            let client_priv: [u8; 32] =
                core::array::from_fn(|i| (i as u8).wrapping_mul(7).wrapping_add(3));
            let client_pub_der =
                rad_core::crypto::x25519_public_key_der_from_private(&client_priv).to_vec();
            let shared = rad_core::crypto::x25519_shared_secret(&client_priv, &key_req.public_key)
                .expect("shared secret");
            let keys = rad_core::crypto::derive_session_keys_264(
                &shared,
                key_req.salt,
                proto,
                true,
                "server",
                &key_req.public_key,
                "KeyCheck",
                &client_pub_der,
            );
            let mut signature = keys.integrity_digest;
            if tamper {
                signature[0] ^= 0xFF;
            }
            let mut out = BytesMut::new();
            encode_packet(
                &ServerboundKeyPacket {
                    client_key: client_pub_der,
                    signature,
                },
                &mut out,
            )
            .unwrap();
            client.write_all(&out).await.unwrap();

            let disc_frame = tokio::time::timeout(
                Duration::from_secs(15),
                read_next_frame(&mut client, &mut in_buf, 65536),
            )
            .await
            .unwrap()
            .unwrap()
            .expect("proxy must disconnect after key exchange (no Mojang session in tests)");
            assert_eq!(
                disc_frame.id,
                LoginDisconnect::ID,
                "proto {proto} tamper={tamper}"
            );
            let disc: LoginDisconnect = disc_frame.decode_as().unwrap();
            if tamper {
                assert!(
                    disc.reason_json.contains("Failed to verify login"),
                    "tampered signature must fail integrity check: {}",
                    disc.reason_json
                );
            } else {
                assert!(
                    disc.reason_json
                        .contains("Failed to verify username with Mojang"),
                    "valid signature must reach the Mojang stage: {}",
                    disc.reason_json
                );
            }
            server_task.await.unwrap();
        }
    }
}

#[tokio::test]
async fn offline_264_login_negotiate_defers_compression_until_ack() {
    const PROTO: i32 = 779;
    let comp = CompressionConfig::new(256);

    // Mock 26.4.1 backend (offline): declares compression, sends
    // LoginFinished+options uncompressed, expects the ack uncompressed,
    // and only then speaks compressed Configuration/Play.
    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();
    let backend_task = tokio::spawn(async move {
        let (mut sock, _) = backend_listener.accept().await.unwrap();
        let mut buf = BytesMut::new();
        let hs_frame = tokio::time::timeout(
            Duration::from_secs(10),
            read_next_frame(&mut sock, &mut buf, 65536),
        )
        .await
        .unwrap()
        .unwrap()
        .expect("handshake");
        let hs: Handshake = hs_frame.decode_as().unwrap();
        assert_eq!(hs.protocol_version, VarInt(PROTO));
        let login_frame = tokio::time::timeout(
            Duration::from_secs(10),
            read_next_frame(&mut sock, &mut buf, 65536),
        )
        .await
        .unwrap()
        .unwrap()
        .expect("login start");
        let login: LoginStart = login_frame.decode_as().unwrap();
        assert_eq!(login.username, "Negotiate264");

        let mut out = BytesMut::new();
        encode_packet(
            &SetCompression {
                threshold: VarInt(256),
            },
            &mut out,
        )
        .unwrap();
        encode_packet(
            &LoginSuccess264 {
                uuid: login.player_uuid,
                username: login.username.clone(),
                properties: Vec::new(),
                session_id: Uuid::nil(),
                options: 2,
            },
            &mut out,
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();

        // Ack must arrive uncompressed (deferred activation).
        let ack = tokio::time::timeout(
            Duration::from_secs(10),
            read_next_frame(&mut sock, &mut buf, 65536),
        )
        .await
        .unwrap()
        .unwrap()
        .expect("login ack");
        assert_eq!(ack.id, LoginAcknowledged::ID);

        // Compressed from here on.
        let mut out = BytesMut::new();
        encode_packet_with_compression(&FinishConfiguration, &mut out, Some(256)).unwrap();
        sock.write_all(&out).await.unwrap();

        let ack_finish = tokio::time::timeout(
            Duration::from_secs(10),
            read_next_frame_with_compression(&mut sock, &mut buf, 65536, Some(comp)),
        )
        .await
        .unwrap()
        .unwrap()
        .expect("ack finish configuration");
        assert_eq!(ack_finish.id, AcknowledgeFinishConfiguration::ID);

        // PlayLogin under the 779 clientbound id (777 id + 1).
        let mut body = BytesMut::new();
        rad_core::packet::Packet::encode_body(&test_play_login(), &mut body).unwrap();
        let mut out = BytesMut::new();
        encode_frame_with_compression(
            rad_core::packet::play::PlayLogin::ID + 1,
            &body,
            &mut out,
            Some(256),
        )
        .unwrap();
        sock.write_all(&out).await.unwrap();

        // Keep the socket open until the proxy closes it (client gone).
        let _ = tokio::time::timeout(
            Duration::from_secs(10),
            read_next_frame_with_compression(&mut sock, &mut buf, 65536, Some(comp)),
        )
        .await;
    });

    let cfg = test_config(Some(backend_addr), ForwardingMode::None);
    let state = Arc::new(ProxyState::new(cfg, RadonManager::new(), None));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_state = Arc::clone(&state);
    let server_task = tokio::spawn(async move {
        let (stream, peer) = listener.accept().await.unwrap();
        handle_connection(stream, peer, server_state).await;
    });

    let mut client = TcpStream::connect(addr).await.unwrap();
    let mut out = BytesMut::new();
    encode_packet(
        &Handshake {
            protocol_version: VarInt(PROTO),
            server_address: "localhost".into(),
            server_port: addr.port(),
            next_state: ConnectionState::Login,
        },
        &mut out,
    )
    .unwrap();
    encode_packet(
        &LoginStart {
            username: "Negotiate264".into(),
            player_uuid: offline_player_uuid("Negotiate264"),
        },
        &mut out,
    )
    .unwrap();
    client.write_all(&out).await.unwrap();

    let mut in_buf = BytesMut::new();
    // Decompression declaration arrives uncompressed.
    let decl = tokio::time::timeout(
        Duration::from_secs(10),
        read_next_frame(&mut client, &mut in_buf, 65536),
    )
    .await
    .unwrap()
    .unwrap()
    .expect("setup compression");
    assert_eq!(decl.id, SetCompression::ID);
    let decl_pkt: SetCompression = decl.decode_as().unwrap();
    assert_eq!(decl_pkt.threshold, VarInt(256));

    // LoginFinished still uncompressed, options flagging compression.
    let finished_frame = tokio::time::timeout(
        Duration::from_secs(10),
        read_next_frame(&mut client, &mut in_buf, 65536),
    )
    .await
    .unwrap()
    .unwrap()
    .expect("login finished");
    assert_eq!(finished_frame.id, LoginSuccess264::ID);
    let finished: LoginSuccess264 = finished_frame.decode_as().unwrap();
    assert_eq!(finished.username, "Negotiate264");
    assert_eq!(finished.options, 2, "compression option must be flagged");

    // Ack uncompressed; everything after it is compressed.
    let mut out = BytesMut::new();
    encode_packet(&LoginAcknowledged, &mut out).unwrap();
    client.write_all(&out).await.unwrap();

    let finish_frame = tokio::time::timeout(
        Duration::from_secs(10),
        read_next_frame_with_compression(&mut client, &mut in_buf, 65536, Some(comp)),
    )
    .await
    .unwrap()
    .unwrap()
    .expect("finish configuration (compressed)");
    assert_eq!(finish_frame.id, FinishConfiguration::ID);

    let mut out = BytesMut::new();
    encode_packet_with_compression(&AcknowledgeFinishConfiguration, &mut out, Some(256)).unwrap();
    client.write_all(&out).await.unwrap();

    let play_login = tokio::time::timeout(
        Duration::from_secs(10),
        read_next_frame_with_compression(&mut client, &mut in_buf, 65536, Some(comp)),
    )
    .await
    .unwrap()
    .unwrap()
    .expect("play login (compressed)");
    assert_eq!(
        play_login.id,
        rad_core::packet::play::PlayLogin::ID + 1,
        "779 PlayLogin id"
    );

    // Proxy-injected DeclareCommands must use the 779 id (777 id + 1).
    let injected = tokio::time::timeout(
        Duration::from_secs(10),
        read_next_frame_with_compression(&mut client, &mut in_buf, 65536, Some(comp)),
    )
    .await
    .unwrap()
    .unwrap()
    .expect("injected declare commands");
    assert_eq!(
        injected.id,
        DeclareCommands::ID + 1,
        "779 DeclareCommands id"
    );

    drop(client);
    backend_task.await.unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(10), server_task).await;
}

#[tokio::test]
async fn begin_server_switch_uses_protocol_specific_start_configuration_id() {
    use rad_core::packet::play::{ConfigurationAcknowledged, StartConfiguration};

    for (protocol, expected_id) in [
        (PROTOCOL_VERSION, StartConfiguration::ID),
        (778, StartConfiguration::ID + 1),
        (779, StartConfiguration::ID + 1),
    ] {
        let (mut client, proxy_side) = bungee_test_tcp_pair().await;
        let mut server = EncryptedStream::new(proxy_side);
        let cfg = test_config(None, ForwardingMode::None);
        let mut server_buf = BytesMut::new();

        let switch = tokio::spawn(async move {
            super::reconnect::fast_reconfig::begin_server_switch(
                &mut server,
                &mut server_buf,
                None,
                &cfg,
                protocol,
            )
            .await
        });

        let mut client_buf = BytesMut::new();
        let frame = tokio::time::timeout(
            Duration::from_secs(2),
            read_next_frame(&mut client, &mut client_buf, 65536),
        )
        .await
        .expect("switch must send StartConfiguration within 2s")
        .unwrap()
        .unwrap();
        assert_eq!(
            frame.id, expected_id,
            "StartConfiguration id for protocol {protocol}"
        );

        // The client acknowledges the switch (serverbound ack id is
        // unchanged across 777..=779).
        let mut ack = BytesMut::new();
        rad_core::codec::encode_frame_with_compression(
            ConfigurationAcknowledged::ID,
            &[],
            &mut ack,
            None,
        )
        .unwrap();
        client.write_all(&ack).await.unwrap();

        let switch_result = tokio::time::timeout(Duration::from_secs(2), switch)
            .await
            .expect("switch task must finish after the ack")
            .unwrap();
        assert!(
            switch_result.is_ok(),
            "begin_server_switch failed for protocol {protocol}: {switch_result:?}"
        );
    }
}
