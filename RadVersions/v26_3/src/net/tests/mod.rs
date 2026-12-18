pub(super) use super::play_helpers::{ChunkStreamerHandle, ChunkSyncRequest, is_spawn_protected};
pub(super) use super::*;
pub(super) use rad_core::PROTOCOL_VERSION;
pub(super) use rad_core::codec::DEFAULT_MAX_PACKET_SIZE;
pub(super) use rad_core::crypto::offline_player_uuid;
pub(super) use rad_core::forwarding::{ForwardingData, encode_velocity_forwarding};
pub(super) use rad_core::packet::login::LoginAcknowledged;
pub(super) use rad_core::packet::play::CommandNodeKind;
pub(super) use tokio::net::TcpListener;

mod blocks_gameplay;
mod commands_access;
mod connection_login;
mod inventory_containers;
mod movement_chunks;
mod persistence;

fn test_server_config(mode: ServerForwardingMode) -> ServerConfig {
    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        allow_direct_lan: true,
        forwarding_mode: mode,
        forwarding_secret: b"server-test-secret".to_vec(),
        motd: "RadServer Test".into(),
        favicon: None,
        max_players: 50,
        view_distance: 2,
        simulation_distance: 2,
        tps: 20,
        game_mode: 2,
        spawn_x: 0.5,
        spawn_y: 64.0,
        spawn_z: 0.5,
        brand: "RadServer".into(),
        lobby_server: Some("limbo".into()),
        max_packet_size: DEFAULT_MAX_PACKET_SIZE,
        // Internal protocol-logic tests use hand-rolled raw clients that
        // do not implement compressed framing; the compressed login/play
        // path is covered by the RadCore-client unit tests instead.
        compression_threshold: -1,
        max_global_outbound_bytes: 256 * 1024 * 1024,
        max_concurrent_logins: 64,
        login_timeout_secs: 10,
        forwarding_timeout_secs: 5,
        configuration_timeout_secs: 10,
        play_read_timeout_secs: 35,
        admins: std::collections::HashSet::new(),
        max_mobs: 256,
        autosave_interval_secs: 300,
        world_type: "flat".into(),
        world_seed: 0,
        level_name: "world".into(),
        difficulty: 1,
        pvp: true,
        simulation_profile: crate::config::SimulationProfile::Balanced,
        force_gamemode: false,
        white_list: None,
        enforce_whitelist: false,
        metrics_bind_addr: None,
        metrics_token: None,
        op_permission_level: 4,
        spawn_protection: 0,
        enable_status: true,
        hide_online_players: false,
        hardcore: false,
        player_idle_timeout: 0,
        max_world_size: 29_999_984,
        allow_native_radons: false,
        trusted_radon_keys: Vec::new(),
        tcp_fast_open: false,
    }
}

/// Item (`name`, id) pairs shared by the test registry provider, the
/// synthetic version package, and the `mc777` shim below. The first sixteen
/// entries mirror the synthetic provider's required-item IDs; the rest are
/// harness-local extras (ids >= 1000) for items the synthetic fixture lacks
/// (smelting inputs/outputs, diamond gear, ...).
const TEST_ITEMS: &[(&str, i32)] = &[
    ("minecraft:apple", 1),
    ("minecraft:arrow", 2),
    ("minecraft:bow", 3),
    ("minecraft:bread", 4),
    ("minecraft:chest", 5),
    ("minecraft:coal", 6),
    ("minecraft:cooked_porkchop", 7),
    ("minecraft:crafting_table", 8),
    ("minecraft:furnace", 9),
    ("minecraft:oak_log", 10),
    ("minecraft:oak_planks", 11),
    ("minecraft:redstone", 12),
    ("minecraft:snowball", 13),
    ("minecraft:stick", 14),
    ("minecraft:torch", 15),
    ("minecraft:wooden_pickaxe", 16),
    ("minecraft:cobblestone", 1001),
    ("minecraft:stone", 1002),
    ("minecraft:dirt", 1003),
    ("minecraft:diamond", 1004),
    ("minecraft:diamond_block", 1005),
    ("minecraft:iron_ore", 1006),
    ("minecraft:iron_ingot", 1007),
    ("minecraft:iron_sword", 1008),
    ("minecraft:charcoal", 1009),
    ("minecraft:glass", 1010),
    ("minecraft:raw_iron", 1011),
    ("minecraft:porkchop", 1012),
    ("minecraft:beef", 1013),
    ("minecraft:cooked_beef", 1014),
    ("minecraft:chicken", 1015),
    ("minecraft:cooked_chicken", 1016),
    ("minecraft:mutton", 1017),
    ("minecraft:cooked_mutton", 1018),
    ("minecraft:copper_ingot", 1019),
    ("minecraft:raw_copper", 1020),
    ("minecraft:gold_ingot", 1021),
    ("minecraft:raw_gold", 1022),
    ("minecraft:gravel", 1023),
    ("minecraft:sand", 1024),
    ("minecraft:clay_ball", 1025),
    ("minecraft:brick", 1026),
    ("minecraft:netherrack", 1027),
    ("minecraft:nether_brick", 1028),
    ("minecraft:deepslate", 1029),
    ("minecraft:cobbled_deepslate", 1030),
    ("minecraft:red_sand", 1031),
    ("minecraft:diamond_sword", 1032),
    ("minecraft:potato", 1033),
    ("minecraft:baked_potato", 1034),
    ("minecraft:kelp", 1035),
    ("minecraft:dried_kelp", 1036),
    ("minecraft:cod", 1037),
    ("minecraft:cooked_cod", 1038),
    ("minecraft:salmon", 1039),
    ("minecraft:cooked_salmon", 1040),
    ("minecraft:rabbit", 1041),
    ("minecraft:cooked_rabbit", 1042),
];

/// Extra harness blocks (state ids above the synthetic fixture's range,
/// which ends at 70): `name -> default_state`.
const TEST_EXTRA_BLOCKS: &[(&str, u16)] = &[
    ("minecraft:stone", 71),
    ("minecraft:diamond_block", 72),
    ("minecraft:cobblestone", 73),
    ("minecraft:iron_ore", 74),
    ("minecraft:dirt", 75),
    ("minecraft:grass_block", 76),
    ("minecraft:glass", 77),
    ("minecraft:charcoal_block", 78),
];

/// `RegistryProvider` wrapping the synthetic fixture, overlaying
/// [`TEST_ITEMS`] / [`TEST_EXTRA_BLOCKS`] so registry-driven code paths
/// (furnace smelting, pick-block, `/give`) resolve the same ids the tests
/// assert on via the `mc777` shim.
struct TestProvider {
    inner: crate::registries::Synthetic26_3TestProvider,
}

impl rad_core::registry_provider::RegistryProvider for TestProvider {
    fn metadata(&self) -> rad_core::registry_provider::VersionMetadata {
        self.inner.metadata()
    }

    fn block_by_name(&self, name: &str) -> Option<rad_core::registry_provider::BlockRegistryEntry> {
        if let Some(&(_, state)) = TEST_EXTRA_BLOCKS.iter().find(|(n, _)| *n == name) {
            return Some(rad_core::registry_provider::BlockRegistryEntry {
                block_id: state,
                name: name.to_owned(),
                default_state: state,
                min_state: state,
                max_state: state,
            });
        }
        self.inner.block_by_name(name)
    }

    fn block_by_state(
        &self,
        state: u16,
    ) -> Option<rad_core::registry_provider::BlockRegistryEntry> {
        if let Some(&(name, _)) = TEST_EXTRA_BLOCKS.iter().find(|(_, s)| *s == state) {
            return Some(rad_core::registry_provider::BlockRegistryEntry {
                block_id: state,
                name: name.to_owned(),
                default_state: state,
                min_state: state,
                max_state: state,
            });
        }
        self.inner.block_by_state(state)
    }

    fn block_properties(
        &self,
        block_name: &str,
    ) -> Option<&[rad_core::version_package::BlockPropertyDef]> {
        self.inner.block_properties(block_name)
    }

    fn state_property(&self, state: u16, property: &str) -> Option<&str> {
        self.inner.state_property(state, property)
    }

    fn state_with_properties(&self, state: u16, properties: &[(&str, &str)]) -> Option<u16> {
        self.inner.state_with_properties(state, properties)
    }

    fn item_by_name(&self, name: &str) -> Option<i32> {
        TEST_ITEMS
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, id)| *id)
            .or_else(|| self.inner.item_by_name(name))
    }

    fn item_name_by_id(&self, id: i32) -> Option<&str> {
        TEST_ITEMS
            .iter()
            .find(|(_, i)| *i == id)
            .map(|(n, _)| *n)
            .or_else(|| self.inner.item_name_by_id(id))
    }

    fn entity_by_name(&self, name: &str) -> Option<i32> {
        self.inner.entity_by_name(name)
    }

    fn menu_by_name(&self, name: &str) -> Option<i32> {
        self.inner.menu_by_name(name)
    }

    fn biome_by_name(&self, name: &str) -> Option<i32> {
        self.inner.biome_by_name(name)
    }

    fn biome_name_by_id(&self, id: i32) -> Option<String> {
        self.inner.biome_name_by_id(id)
    }

    fn biome_names(&self) -> Option<Vec<String>> {
        self.inner.biome_names()
    }

    fn block_tags(
        &self,
    ) -> Result<
        Vec<rad_core::registry_provider::TagDefinition>,
        rad_core::registry_provider::RegistryProviderError,
    > {
        self.inner.block_tags()
    }

    fn item_tags(
        &self,
    ) -> Result<
        Vec<rad_core::registry_provider::TagDefinition>,
        rad_core::registry_provider::RegistryProviderError,
    > {
        self.inner.item_tags()
    }

    fn core_registry_tags(
        &self,
    ) -> Result<
        Vec<rad_core::registry_provider::RegistryTagSet>,
        rad_core::registry_provider::RegistryProviderError,
    > {
        self.inner.core_registry_tags()
    }
}

/// Shim replacing the removed `rad_core::mc777_data` tables: constants carry
/// the harness ids above so assertions compare against the same id space the
/// server code uses under [`test_state`].
mod mc777 {
    pub(super) mod items {
        use super::super::TEST_ITEMS;

        pub const APPLE: i32 = 1;
        pub const ARROW: i32 = 2;
        pub const BOW: i32 = 3;
        pub const CHEST: i32 = 5;
        pub const COAL: i32 = 6;
        pub const COOKED_PORKCHOP: i32 = 7;
        pub const COBBLESTONE: i32 = 1001;
        pub const DIAMOND: i32 = 1004;
        pub const DIRT: i32 = 1003;
        pub const IRON_INGOT: i32 = 1007;
        pub const IRON_ORE: i32 = 1006;
        pub const IRON_SWORD: i32 = 1008;
        pub const OAK_PLANKS: i32 = 11;
        pub const STICK: i32 = 14;
        pub const STONE: i32 = 1002;
        pub const WOODEN_PICKAXE: i32 = 16;

        pub fn by_name(name: &str) -> Option<i32> {
            TEST_ITEMS
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, id)| *id)
        }
    }

    pub(super) mod blocks {
        use super::super::TEST_EXTRA_BLOCKS;

        pub const STONE: u16 = 71;

        pub fn by_name(name: &str) -> Option<u16> {
            TEST_EXTRA_BLOCKS
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, s)| *s)
        }
    }

    pub(super) mod entities {
        // Synthetic fixture entity ids (see `synthetic_26_3_test_provider`).
        pub const ARROW: i32 = 1;
        pub const ITEM: i32 = 2;
        pub const PLAYER: i32 = 4;
    }

    pub(super) mod menus {
        // Synthetic fixture menu ids (crafting = 1, furnace = 2).
        pub const FURNACE: i32 = 2;
    }
}

fn test_registries() -> Arc<crate::registries::Version26_3Registries> {
    Arc::new(
        crate::registries::Version26_3Registries::from_provider(
            Arc::new(TestProvider {
                inner: crate::registries::synthetic_26_3_test_provider(),
            }),
            true,
        )
        .expect("synthetic 26.3 registries"),
    )
}

fn test_version_package() -> Arc<rad_core::version_package::LoadedVersionPackage> {
    Arc::new(
        rad_core::version_package::LoadedVersionPackage::minimal_synthetic_for_tests(TEST_ITEMS),
    )
}

fn test_state(cfg: ServerConfig) -> ServerState {
    test_state_with_world_dir(cfg, None)
}

fn test_state_with_world_dir(cfg: ServerConfig, world_dir: Option<PathBuf>) -> ServerState {
    ServerState::new_with_world_dir_and_registries(
        cfg,
        world_dir,
        test_version_package(),
        test_registries(),
    )
}

fn temp_test_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "rad_net_tests_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Waits until the session for `username` is registered in `state`.
///
/// Registration trails the teleport confirmation since the streamer
/// refactor (SyncPos is sent before the initial chunk waves, and the
/// session is inserted afterwards), so tests that mutate/observe the
/// session must wait for it instead of assuming it exists at connect return.
async fn wait_for_player(state: &ServerState, username: &str) -> i32 {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(p) = state
                .players
                .read()
                .values()
                .find(|p| p.username == username)
            {
                return p.entity_id;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("player session must register")
}

/// Drains packets already queued on the socket (initial chunk waves,
/// inventory sync, entity spawns, ...) so a subsequent scan is not
/// exhausted by stale frames that arrived before the action under test.
/// Stops after a short idle gap, capped so a continuously streaming
/// socket cannot hang the test.
async fn drain_pending_packets(stream: &mut TcpStream, buf: &mut BytesMut) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(
            Duration::from_millis(80),
            read_raw_frame(stream, buf, 1024 * 1024),
        )
        .await
        {
            Ok(Some(_)) => continue,
            _ => break,
        }
    }
}

async fn connect_test_player(addr: SocketAddr, name: &str) -> (TcpStream, BytesMut) {
    let (client, buf, _) = connect_test_player_with_login(addr, name).await;
    (client, buf)
}

async fn connect_test_player_with_login(
    addr: SocketAddr,
    name: &str,
) -> (TcpStream, BytesMut, PlayLogin) {
    let mut client = TcpStream::connect(addr).await.unwrap();
    let uuid = offline_player_uuid(name);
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
            username: name.into(),
            player_uuid: uuid,
        },
    )
    .await
    .unwrap();

    let mut buf = BytesMut::with_capacity(65536);
    let req: LoginPluginRequest = read_typed_packet(&mut client, &mut buf, 1024 * 1024)
        .await
        .unwrap();
    let payload = encode_velocity_forwarding(
        &ForwardingData {
            address: "127.0.0.1".into(),
            uuid,
            username: name.into(),
            properties: Vec::new(),
        },
        b"server-test-secret",
    )
    .unwrap();
    send_packet(
        &mut client,
        &LoginPluginResponse {
            message_id: req.message_id,
            successful: true,
            data: payload,
        },
    )
    .await
    .unwrap();

    let success: LoginSuccess = read_typed_packet(&mut client, &mut buf, 1024 * 1024)
        .await
        .unwrap();
    assert_eq!(success.username, name);
    send_packet(&mut client, &LoginAcknowledged).await.unwrap();

    loop {
        let frame = read_raw_frame(&mut client, &mut buf, 1024 * 1024)
            .await
            .unwrap();
        if frame.id == ClientboundKnownPacks::ID {
            let known = frame.decode_as::<ClientboundKnownPacks>().unwrap();
            send_packet(
                &mut client,
                &rad_core::packet::configuration::ServerboundKnownPacks { packs: known.packs },
            )
            .await
            .unwrap();
        } else if frame.id == FinishConfiguration::ID {
            break;
        }
    }
    send_packet(&mut client, &AcknowledgeFinishConfiguration)
        .await
        .unwrap();

    let login: PlayLogin = read_typed_packet(&mut client, &mut buf, 1024 * 1024)
        .await
        .unwrap();

    // Drain initial chunks until SynchronizePlayerPosition, then confirm teleportation.
    loop {
        let frame = read_raw_frame(&mut client, &mut buf, 1024 * 1024)
            .await
            .unwrap();
        if frame.id == SynchronizePlayerPosition::ID {
            let tp = frame.decode_as::<SynchronizePlayerPosition>().unwrap();
            send_packet(
                &mut client,
                &ConfirmTeleportation {
                    teleport_id: tp.teleport_id,
                    x: tp.x,
                    y: tp.y,
                    z: tp.z,
                    yaw: tp.yaw,
                    pitch: tp.pitch,
                },
            )
            .await
            .unwrap();
            break;
        }
    }
    (client, buf, login)
}

async fn join_and_capture_set_time(
    addr: SocketAddr,
    name: &str,
) -> (TcpStream, BytesMut, rad_core::packet::play::SetTime) {
    use rad_core::packet::configuration::{
        AcknowledgeFinishConfiguration, ClientboundKnownPacks, FinishConfiguration,
    };
    use rad_core::packet::handshake::Handshake;
    use rad_core::packet::login::{
        LoginAcknowledged, LoginPluginRequest, LoginPluginResponse, LoginStart, LoginSuccess,
    };
    use rad_core::packet::play::{ConfirmTeleportation, SetTime, SynchronizePlayerPosition};

    let mut client = TcpStream::connect(addr).await.unwrap();
    let uuid = offline_player_uuid(name);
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
            username: name.into(),
            player_uuid: uuid,
        },
    )
    .await
    .unwrap();

    let mut buf = BytesMut::with_capacity(65536);
    let req: LoginPluginRequest = read_typed_packet(&mut client, &mut buf, 1024 * 1024)
        .await
        .unwrap();
    let payload = encode_velocity_forwarding(
        &ForwardingData {
            address: "127.0.0.1".into(),
            uuid,
            username: name.into(),
            properties: Vec::new(),
        },
        b"server-test-secret",
    )
    .unwrap();
    send_packet(
        &mut client,
        &LoginPluginResponse {
            message_id: req.message_id,
            successful: true,
            data: payload,
        },
    )
    .await
    .unwrap();

    let _success: LoginSuccess = read_typed_packet(&mut client, &mut buf, 1024 * 1024)
        .await
        .unwrap();
    send_packet(&mut client, &LoginAcknowledged).await.unwrap();

    let mut captured_time = None;
    loop {
        let frame = read_raw_frame(&mut client, &mut buf, 1024 * 1024)
            .await
            .unwrap();
        if frame.id == ClientboundKnownPacks::ID {
            let known = frame.decode_as::<ClientboundKnownPacks>().unwrap();
            send_packet(
                &mut client,
                &rad_core::packet::configuration::ServerboundKnownPacks { packs: known.packs },
            )
            .await
            .unwrap();
        } else if frame.id == FinishConfiguration::ID {
            send_packet(&mut client, &AcknowledgeFinishConfiguration)
                .await
                .unwrap();
        } else if frame.id == SetTime::ID {
            captured_time = Some(frame.decode_as::<SetTime>().unwrap());
        } else if frame.id == SynchronizePlayerPosition::ID {
            let tp = frame.decode_as::<SynchronizePlayerPosition>().unwrap();
            send_packet(
                &mut client,
                &ConfirmTeleportation {
                    teleport_id: tp.teleport_id,
                    x: tp.x,
                    y: tp.y,
                    z: tp.z,
                    yaw: tp.yaw,
                    pitch: tp.pitch,
                },
            )
            .await
            .unwrap();
            break;
        }
    }
    (
        client,
        buf,
        captured_time.expect("player must receive SetTime before SynchronizePlayerPosition"),
    )
}
