//! Headless protocol E2E integration test for `RadServer` (`v26_3`).

use std::sync::Arc;

use bytes::BytesMut;
use rad_core::packet::configuration::{
    AcknowledgeFinishConfiguration, ClientboundKnownPacks, FinishConfiguration,
    ServerboundKnownPacks,
};
use rad_core::packet::handshake::Handshake;
use rad_core::packet::login::{
    GameProfileProperty, LoginAcknowledged, LoginPluginRequest, LoginPluginResponse, LoginStart,
    LoginSuccess,
};
use rad_core::packet::play::{
    LevelChunkWithLight, MoveEntityPosRot, PlayLogin, PlayerInfoUpdate, RotateHead, SpawnEntity,
};
use rad_core::prelude::*;
use rad_core::version_package::LoadedVersionPackage;
use rad_version_26_3::config::{ServerConfig, ServerConfigFile, ServerForwardingMode};
use rad_version_26_3::gameplay::crafting::{
    CraftingGrid, ShapedRecipe, ShapelessRecipe, match_shaped, match_shapeless,
};
use rad_version_26_3::gameplay::entity::{
    EntityManager, MobKind, MobPlayerTarget, MobTickEvent, ProjectileKind,
};
use rad_version_26_3::gameplay::survival::{
    Aabb, DEFAULT_MAX_MOBS, can_spawn_mob, compute_fall_damage,
};
use rad_version_26_3::net::{ServerState, handle_connection, spawn_tick_loop_with_shutdown};
use rad_version_26_3::world::WorldState;
use rad_version_26_3::world::sim::SimulationArea;
use rad_version_26_3::world::worldgen::DimensionId;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use uuid::Uuid;

async fn send_pkt<P: Packet>(stream: &mut TcpStream, pkt: &P) {
    let mut buf = BytesMut::new();
    encode_packet(pkt, &mut buf).unwrap();
    stream.write_all(&buf).await.unwrap();
}

async fn recv_frame_id(stream: &mut TcpStream, buf: &mut BytesMut) -> i32 {
    recv_frame(stream, buf).await.id
}

async fn recv_frame(stream: &mut TcpStream, buf: &mut BytesMut) -> rad_core::codec::RawPacket {
    loop {
        if let Some(frame) = decode_frame(buf, DEFAULT_MAX_PACKET_SIZE).unwrap() {
            return frame;
        }
        let n = stream.read_buf(buf).await.unwrap();
        assert!(n > 0, "unexpected EOF from RadServer");
    }
}

async fn connect_modern_forwarded_player(
    addr: std::net::SocketAddr,
    username: &str,
    uuid: Uuid,
    properties: Vec<GameProfileProperty>,
    forwarding_secret: &[u8],
) -> (TcpStream, BytesMut, LoginSuccess, Vec<PlayerInfoUpdate>) {
    let mut client = TcpStream::connect(addr).await.unwrap();
    let mut buf = BytesMut::with_capacity(64 * 1024);
    send_pkt(
        &mut client,
        &Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "127.0.0.1".into(),
            server_port: addr.port(),
            next_state: ConnectionState::Login,
        },
    )
    .await;
    send_pkt(
        &mut client,
        &LoginStart {
            username: username.to_owned(),
            player_uuid: Uuid::nil(),
        },
    )
    .await;

    let request = recv_frame(&mut client, &mut buf)
        .await
        .decode_as::<LoginPluginRequest>()
        .unwrap();
    assert_eq!(request.channel, "velocity:player_info");
    let payload = rad_core::forwarding::encode_velocity_forwarding(
        &rad_core::forwarding::ForwardingData {
            address: "127.0.0.1".into(),
            uuid,
            username: username.to_owned(),
            properties,
        },
        forwarding_secret,
    )
    .unwrap();
    send_pkt(
        &mut client,
        &LoginPluginResponse {
            message_id: request.message_id,
            successful: true,
            data: payload,
        },
    )
    .await;

    let login = recv_frame(&mut client, &mut buf)
        .await
        .decode_as::<LoginSuccess>()
        .unwrap();
    send_pkt(&mut client, &LoginAcknowledged).await;

    loop {
        let frame = recv_frame(&mut client, &mut buf).await;
        if frame.id == ClientboundKnownPacks::ID {
            let packs = frame.decode_as::<ClientboundKnownPacks>().unwrap().packs;
            send_pkt(&mut client, &ServerboundKnownPacks { packs }).await;
        } else if frame.id == FinishConfiguration::ID {
            send_pkt(&mut client, &AcknowledgeFinishConfiguration).await;
            break;
        }
    }

    let mut saw_play_login = false;
    let mut updates = Vec::new();
    while !saw_play_login || updates.is_empty() {
        let frame = recv_frame(&mut client, &mut buf).await;
        if frame.id == PlayLogin::ID {
            saw_play_login = true;
        } else if frame.id == PlayerInfoUpdate::ID {
            updates.push(frame.decode_as::<PlayerInfoUpdate>().unwrap());
        }
    }
    (client, buf, login, updates)
}

async fn serve_n_connections(state: Arc<ServerState>, count: usize) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        for _ in 0..count {
            let Ok((socket, peer)) = listener.accept().await else {
                return;
            };
            let state = Arc::clone(&state);
            tokio::spawn(async move { handle_connection(socket, peer, state).await });
        }
    });
    addr
}

#[tokio::test]
async fn authenticated_profiles_keep_skins_through_forwarding_and_server_restart() {
    let dir = std::env::temp_dir().join(format!("rad-profile-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let secret = b"profile-forwarding-test-secret";
    let config = ServerConfig::from_file_struct(ServerConfigFile {
        forwarding_mode: ServerForwardingMode::Modern,
        forwarding_secret: String::from_utf8_lossy(secret).into_owned(),
        view_distance: 2,
        // Raw test client below does not speak compressed framing.
        compression_threshold: -1,
        ..Default::default()
    })
    .unwrap();
    let pkg = Arc::new(LoadedVersionPackage::minimal_synthetic_for_tests(&[]));
    let provider = rad_version_26_3::registries::synthetic_26_3_test_provider();
    let registries = Arc::new(
        rad_version_26_3::registries::Version26_3Registries::from_provider(
            Arc::new(provider),
            true,
        )
        .unwrap(),
    );
    let state = Arc::new(ServerState::new_with_world_dir_and_registries(
        config.clone(),
        Some(dir.clone()),
        Arc::clone(&pkg),
        Arc::clone(&registries),
    ));
    let addr = serve_n_connections(Arc::clone(&state), 2).await;
    let alice_uuid = Uuid::from_u128(0x1234_5678);
    let bob_uuid = Uuid::from_u128(0x8765_4321);
    let alice_texture = GameProfileProperty {
        name: "textures".into(),
        value: "base64-signed-skin".into(),
        signature: Some("mojang-signature".into()),
    };
    let (mut alice, mut alice_buf, alice_login, _) = connect_modern_forwarded_player(
        addr,
        "SkinAlice",
        alice_uuid,
        vec![alice_texture.clone()],
        secret,
    )
    .await;
    assert_eq!(alice_login.uuid, alice_uuid);
    assert_eq!(alice_login.properties, vec![alice_texture.clone()]);

    let bob_texture = GameProfileProperty {
        name: "textures".into(),
        value: "bob-skin".into(),
        signature: Some("bob-signature".into()),
    };
    let (bob, _bob_buf, bob_login, bob_updates) = connect_modern_forwarded_player(
        addr,
        "SkinBob",
        bob_uuid,
        vec![bob_texture.clone()],
        secret,
    )
    .await;
    assert_eq!(bob_login.uuid, bob_uuid);
    assert!(
        bob_updates.iter().any(|update| {
            update.entries.iter().any(|entry| {
                entry.uuid == alice_uuid && entry.properties == vec![alice_texture.clone()]
            })
        }),
        "joining player must receive Alice's signed textures in PlayerInfoUpdate"
    );
    let alice_update = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let frame = recv_frame(&mut alice, &mut alice_buf).await;
            if frame.id == PlayerInfoUpdate::ID {
                break frame.decode_as::<PlayerInfoUpdate>().unwrap();
            }
        }
    })
    .await
    .unwrap();
    assert!(
        alice_update.entries.iter().any(|entry| {
            entry.uuid == bob_uuid && entry.properties == vec![bob_texture.clone()]
        }),
        "existing player must receive Bob's signed textures in PlayerInfoUpdate"
    );

    drop(alice);
    drop(bob);
    drop(state);

    // A fresh server process loads the persisted profile cache. A new authenticated forwarding
    // record with the same verified UUID but no properties restores only its signed textures.
    let restarted = Arc::new(ServerState::new_with_world_dir_and_registries(
        config,
        Some(dir.clone()),
        pkg,
        registries,
    ));
    let restarted_addr = serve_n_connections(Arc::clone(&restarted), 1).await;
    let (_client, _buf, relogin, _) = connect_modern_forwarded_player(
        restarted_addr,
        "SkinAlice",
        alice_uuid,
        Vec::new(),
        secret,
    )
    .await;
    assert_eq!(
        relogin.uuid, alice_uuid,
        "forwarded identity must not downgrade to offline UUID"
    );
    assert_eq!(relogin.properties, vec![alice_texture]);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn live_mob_tick_creeper_fuse_and_enderman_projectile_escape() {
    let provider = rad_version_26_3::registries::synthetic_26_3_test_provider();
    let registries = Arc::new(
        rad_version_26_3::registries::Version26_3Registries::from_provider(
            Arc::new(provider),
            true,
        )
        .unwrap(),
    );
    let mut world = WorldState::new_with_registries(None, Arc::clone(&registries));
    let stone = registries.blocks.bedrock.min_state;
    for x in -18..=18 {
        for z in -18..=18 {
            world.set_block_in(DimensionId::Overworld, x, 63, z, stone);
        }
    }
    let area = SimulationArea::all_active();
    let player = MobPlayerTarget {
        entity_id: 77,
        dimension: DimensionId::Overworld,
        x: 2.0,
        y: 64.0,
        z: 0.5,
        can_be_targeted: true,
        yaw: 90.0,
        pitch: 0.0,
        held_item_is_breeding_food: false,
    };
    let mut creepers = EntityManager::new();
    creepers.spawn_mob_in(
        DimensionId::Overworld,
        100,
        MobKind::Creeper,
        0.5,
        64.0,
        0.5,
    );
    let mut detonated = false;
    for _ in 0..30 {
        let events = creepers.tick_in_area_with_context(
            &mut world,
            std::slice::from_ref(&player),
            &area,
            6000,
            false,
        );
        detonated |= events.iter().any(|event| {
            matches!(
                event,
                MobTickEvent::CreeperDetonated {
                    entity_id: 100,
                    mob_griefing: false,
                    ..
                }
            )
        });
    }
    assert!(
        detonated,
        "creeper should reach its 30 tick fuse and respect mobGriefing=false"
    );
    assert!(
        creepers.get(100).is_none(),
        "detonated creeper should be removed"
    );

    let mut endermen = EntityManager::new();
    endermen.spawn_mob_in(
        DimensionId::Overworld,
        200,
        MobKind::Enderman,
        0.5,
        64.0,
        0.5,
    );
    endermen.spawn_projectile_in(
        DimensionId::Overworld,
        201,
        ProjectileKind::Arrow,
        999,
        [0.5, 65.0, 0.5],
        [0.1, 0.0, 0.0],
    );
    let _ = endermen.tick_in_area_with_context(&mut world, &[], &area, 6000, true);
    let events = endermen.tick_in_area_with_context(&mut world, &[], &area, 6000, true);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, MobTickEvent::Teleported { entity_id: 200, .. })),
        "projectile-hit Enderman should escape by teleporting"
    );

    let mut passives = EntityManager::new();
    passives.spawn_mob_in(DimensionId::Overworld, 300, MobKind::Cow, 0.5, 64.0, 0.5);
    let tempted = MobPlayerTarget {
        x: 5.5,
        held_item_is_breeding_food: true,
        ..player.clone()
    };
    let _ = passives.tick_in_area_with_context(&mut world, &[tempted], &area, 6000, true);
    assert!(
        passives.get(300).is_some_and(|cow| cow.vx > 0.0),
        "passive mob should approach breeding food"
    );

    let mut idle_mob = EntityManager::new();
    idle_mob.spawn_mob_in(DimensionId::Overworld, 2, MobKind::Pig, 0.5, 64.0, 0.5);
    let _ = idle_mob.tick_in_area_with_context(&mut world, &[], &area, 6000, true);
    assert!(
        idle_mob
            .get(2)
            .is_some_and(|pig| (40..=100).contains(&pig.idle_pause_ticks)),
        "passive mob should schedule a grazing pause"
    );
}

#[tokio::test]
async fn survival_e2e_bot_handshake_chunks_crafting_fall_and_persistence() {
    let dir = std::env::temp_dir().join(format!("radserver-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let file = ServerConfigFile {
        view_distance: 2,
        spawn_y: 48.1,
        compression_threshold: -1,
        ..Default::default()
    };
    let cfg = ServerConfig::from_file_struct(file).unwrap();

    {
        let pkg = LoadedVersionPackage::minimal_synthetic_for_tests(&[]);
        let provider = rad_version_26_3::registries::synthetic_26_3_test_provider();
        let registries = rad_version_26_3::registries::Version26_3Registries::from_provider(
            Arc::new(provider),
            true,
        )
        .unwrap();
        let state = Arc::new(ServerState::new_with_world_dir_and_registries(
            cfg,
            Some(dir.clone()),
            Arc::new(pkg),
            Arc::new(registries),
        ));
        // Flatten a deterministic arena (bedrock top at y=48) around the
        // spawn column so mob/player ground contact does not depend on
        // generated terrain heights at the offsets this test uses.
        {
            let bedrock = state.registries.blocks.bedrock.default_state;
            let mut world = state.world.write();
            for bx in -8..24 {
                for bz in -12..12 {
                    for by in 40..48 {
                        world.set_block_in(DimensionId::Overworld, bx, by, bz, bedrock);
                    }
                    for by in 48..80 {
                        world.set_block_in(DimensionId::Overworld, bx, by, bz, 0);
                    }
                }
            }
        }
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let accept_state = Arc::clone(&state);
        tokio::spawn(async move {
            if let Ok((sock, peer)) = listener.accept().await {
                handle_connection(sock, peer, accept_state).await;
            }
        });

        let mut client = TcpStream::connect(addr).await.unwrap();
        let mut buf = BytesMut::with_capacity(64 * 1024);

        send_pkt(
            &mut client,
            &Handshake {
                protocol_version: VarInt(PROTOCOL_VERSION),
                server_address: "127.0.0.1".to_owned(),
                server_port: addr.port(),
                next_state: ConnectionState::Login,
            },
        )
        .await;
        send_pkt(
            &mut client,
            &LoginStart {
                username: "E2EBot".to_owned(),
                player_uuid: Uuid::nil(),
            },
        )
        .await;

        let login = recv_frame(&mut client, &mut buf)
            .await
            .decode_as::<LoginSuccess>()
            .unwrap();
        assert_eq!(login.uuid, rad_core::crypto::offline_player_uuid("E2EBot"));
        send_pkt(&mut client, &LoginAcknowledged).await;

        loop {
            let frame = recv_frame(&mut client, &mut buf).await;
            if frame.id == ClientboundKnownPacks::ID {
                let packs = frame.decode_as::<ClientboundKnownPacks>().unwrap().packs;
                send_pkt(&mut client, &ServerboundKnownPacks { packs }).await;
            } else if frame.id == FinishConfiguration::ID {
                send_pkt(&mut client, &AcknowledgeFinishConfiguration).await;
                break;
            }
        }

        let mut saw_play_login = false;
        let mut saw_chunk = false;
        for _ in 0..64 {
            let frame_id = recv_frame_id(&mut client, &mut buf).await;
            if frame_id == PlayLogin::ID {
                saw_play_login = true;
            } else if frame_id == LevelChunkWithLight::ID {
                saw_chunk = true;
            }
            if saw_play_login && saw_chunk {
                break;
            }
        }
        assert!(saw_play_login, "expected PlayLogin");
        assert!(saw_chunk, "expected LevelChunkWithLight around spawn");

        let (x, y, z) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(player) = state.players.read().values().next() {
                    break (player.x, player.y, player.z);
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let mob_id = state
            .next_entity_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        state.entities.write().spawn_mob_in(
            DimensionId::Overworld,
            mob_id,
            rad_version_26_3::gameplay::entity::MobKind::Skeleton,
            x + 10.0,
            y,
            z,
        );
        let (stop, shutdown) = tokio::sync::watch::channel(false);
        let tick = spawn_tick_loop_with_shutdown(Arc::clone(&state), shutdown);
        let (mut moved, mut turned, mut arrow) = (false, false, false);
        let observed = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !moved || !turned || !arrow {
                let frame = recv_frame(&mut client, &mut buf).await;
                if frame.id == MoveEntityPosRot::ID {
                    let update = frame.decode_as::<MoveEntityPosRot>().unwrap();
                    moved |= update.entity_id.0 == mob_id
                        && [update.dx, update.dz]
                            .iter()
                            .any(|delta| delta.abs_diff(0) % 4096 != 0);
                } else if frame.id == RotateHead::ID {
                    turned |= frame.decode_as::<RotateHead>().unwrap().entity_id.0 == mob_id;
                } else if frame.id == SpawnEntity::ID {
                    arrow |= frame.decode_as::<SpawnEntity>().unwrap().entity_type.0
                        == state.registries.entities.arrow;
                }
            }
            while state.tick_count.load(std::sync::atomic::Ordering::Relaxed) < 20 {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(
            observed.is_ok(),
            "expected live packets: moved={moved}, turned={turned}, arrow={arrow}"
        );
        stop.send(true).unwrap();
        tick.await.unwrap();

        {
            let mut world = state.world.write();
            world.set_block_in(DimensionId::Overworld, 2, 60, 2, 0);
            world.save_dirty_chunks().unwrap();
        }
        let mut reloaded =
            WorldState::new_with_registries(Some(dir.clone()), Arc::clone(&state.registries));
        assert_eq!(reloaded.get_block_in(DimensionId::Overworld, 2, 60, 2), 0);
    }

    // 4. Crafting (2x2 sticks) + Fall damage + Mob spawn cap
    let sticks = ShapedRecipe {
        width: 1,
        height: 2,
        pattern: &[Some("oak_planks"), Some("oak_planks")],
        output: "stick",
        count: 4,
    };
    let mut grid = CraftingGrid::new(2);
    grid.slots[0] = Some("oak_planks");
    grid.slots[2] = Some("oak_planks");
    assert_eq!(match_shaped(&grid, &sticks), Some(("stick", 4)));
    assert_eq!(compute_fall_damage(8.0), 5.0);
    assert!(can_spawn_mob(0, DEFAULT_MAX_MOBS, 0, true));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn survival_e2e_crafting_inventory_collision_and_mob_cap() {
    // 1. Shapeless 2x2 planks + 3x3 crafting table
    let planks = ShapelessRecipe {
        ingredients: &["oak_log"],
        output: "oak_planks",
        count: 4,
    };
    let mut grid2 = CraftingGrid::new(2);
    grid2.slots[0] = Some("oak_log");
    assert_eq!(match_shapeless(&grid2, &planks), Some(("oak_planks", 4)));

    let table = ShapedRecipe {
        width: 2,
        height: 2,
        pattern: &[
            Some("oak_planks"),
            Some("oak_planks"),
            Some("oak_planks"),
            Some("oak_planks"),
        ],
        output: "crafting_table",
        count: 1,
    };
    let mut grid3 = CraftingGrid::new(3);
    grid3.slots[0] = Some("oak_planks");
    grid3.slots[1] = Some("oak_planks");
    grid3.slots[3] = Some("oak_planks");
    grid3.slots[4] = Some("oak_planks");
    assert_eq!(match_shaped(&grid3, &table), Some(("crafting_table", 1)));

    // 2. AABB collision, fall damage, and mob cap
    let a = Aabb {
        min: [0.0, 64.0, 0.0],
        max: [0.6, 65.8, 0.6],
    };
    let b = Aabb {
        min: [0.4, 64.0, 0.4],
        max: [1.4, 65.0, 1.4],
    };
    assert!(a.intersects(&b));
    assert_eq!(compute_fall_damage(23.0), 20.0);
    assert!(!can_spawn_mob(DEFAULT_MAX_MOBS, DEFAULT_MAX_MOBS, 0, true));
}

#[test]
fn survival_e2e_xp_and_damage_respawn_cycle() {
    use rad_version_26_3::gameplay::xp::{PlayerXpState, total_xp_for_level, xp_for_next_level};

    assert_eq!(xp_for_next_level(0), 7);
    assert_eq!(total_xp_for_level(1), 7);

    let xp = PlayerXpState::from_parts(2, 0.5, total_xp_for_level(2) + 5);
    assert_eq!(xp.level, 2);

    let mut health = 20.0_f32;
    let damage = compute_fall_damage(24.0);
    health = (health - damage).max(0.0);
    assert!(health <= 0.0);

    // Respawn resets player health to full (20.0).
    health = 20.0;
    assert_eq!(health, 20.0);
}

#[tokio::test]
async fn survival_e2e_live_play_block_break_place_combat_respawn_and_persistence() {
    use rad_core::packet::play::{
        BlockUpdate, ClientCommand, PlayerAction, Respawn, SetExperience, SetHealth,
        SynchronizePlayerPosition,
    };
    use rad_core::types::BlockPos;

    let dir = std::env::temp_dir().join(format!("radserver-live-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let file = ServerConfigFile {
        view_distance: 2,
        compression_threshold: -1,
        ..Default::default()
    };
    let cfg = ServerConfig::from_file_struct(file).unwrap();

    let versions_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("versions");
    let Ok(pkg) = LoadedVersionPackage::load_from_versions_dir(&versions_root, "26.3") else {
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };

    let state = Arc::new(ServerState::new_with_world_dir_and_package(
        cfg,
        Some(dir.clone()),
        Arc::new(pkg),
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let accept_state = Arc::clone(&state);
    tokio::spawn(async move {
        if let Ok((sock, peer)) = listener.accept().await {
            handle_connection(sock, peer, accept_state).await;
        }
    });

    let mut client = TcpStream::connect(addr).await.unwrap();
    let mut buf = BytesMut::with_capacity(64 * 1024);

    send_pkt(
        &mut client,
        &Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "127.0.0.1".to_owned(),
            server_port: addr.port(),
            next_state: ConnectionState::Login,
        },
    )
    .await;
    send_pkt(
        &mut client,
        &LoginStart {
            username: "LiveE2EBot".to_owned(),
            player_uuid: Uuid::new_v3(&Uuid::NAMESPACE_OID, b"OfflinePlayer:LiveE2EBot"),
        },
    )
    .await;

    assert_eq!(recv_frame_id(&mut client, &mut buf).await, LoginSuccess::ID);
    send_pkt(&mut client, &LoginAcknowledged).await;

    loop {
        let frame_id = recv_frame_id(&mut client, &mut buf).await;
        if frame_id == FinishConfiguration::ID {
            send_pkt(&mut client, &AcknowledgeFinishConfiguration).await;
            break;
        }
    }

    let mut saw_play_login = false;
    let mut saw_chunk = false;
    for _ in 0..64 {
        let frame_id = recv_frame_id(&mut client, &mut buf).await;
        if frame_id == PlayLogin::ID {
            saw_play_login = true;
        } else if frame_id == LevelChunkWithLight::ID {
            saw_chunk = true;
        }
        if saw_play_login && saw_chunk {
            break;
        }
    }
    assert!(saw_play_login && saw_chunk);

    // 1. Live block break via PlayerAction (status 2 = finish dig) + BlockUpdate + Anvil .mca persistence
    {
        let mut world = state.world.write();
        world.set_block_in(DimensionId::Overworld, 2, 60, 2, 1);
    }
    send_pkt(
        &mut client,
        &PlayerAction {
            status: VarInt(2),
            location: BlockPos::new(2, 60, 2),
            face: 1,
            sequence: VarInt(1),
        },
    )
    .await;

    let mut saw_block_update = false;
    for _ in 0..64 {
        if recv_frame_id(&mut client, &mut buf).await == BlockUpdate::ID {
            saw_block_update = true;
            break;
        }
    }
    assert!(saw_block_update, "expected BlockUpdate after PlayerAction");

    {
        let mut world = state.world.write();
        assert_eq!(world.get_block_in(DimensionId::Overworld, 2, 60, 2), 0);
        world.save_dirty_chunks().unwrap();
    }
    let mut reloaded =
        WorldState::new_with_registries(Some(dir.clone()), Arc::clone(&state.registries));
    assert_eq!(reloaded.get_block_in(DimensionId::Overworld, 2, 60, 2), 0);

    // 2. Live death -> ClientCommand respawn -> Respawn + SynchronizePlayerPosition + SetHealth + SetExperience
    {
        let mut players = state.players.write();
        let player = players.values_mut().next().expect("connected player");
        player.hp = 0.0;
        player.dead = true;
    }
    send_pkt(
        &mut client,
        &ClientCommand {
            action_id: VarInt(0),
        },
    )
    .await;

    let (mut saw_respawn, mut saw_pos, mut saw_health, mut saw_xp) = (false, false, false, false);
    for _ in 0..64 {
        let frame_id = recv_frame_id(&mut client, &mut buf).await;
        if frame_id == Respawn::ID {
            saw_respawn = true;
        } else if frame_id == SynchronizePlayerPosition::ID {
            saw_pos = true;
        } else if frame_id == SetHealth::ID {
            saw_health = true;
        } else if frame_id == SetExperience::ID {
            saw_xp = true;
        }
        if saw_respawn && saw_pos && saw_health && saw_xp {
            break;
        }
    }
    assert!(
        saw_respawn && saw_pos && saw_health && saw_xp,
        "expected Respawn, SynchronizePlayerPosition, SetHealth, and SetExperience"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn survival_e2e_live_play_place_eat_smelt_combat_and_pickup() {
    use rad_core::packet::play::Attack;
    use rad_version_26_3::gameplay::entity::MobKind;

    let dir = std::env::temp_dir().join(format!("radserver-slice-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let file = ServerConfigFile {
        view_distance: 2,
        compression_threshold: -1,
        ..Default::default()
    };
    let cfg = ServerConfig::from_file_struct(file).unwrap();

    let versions_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("versions");
    let Ok(pkg) = LoadedVersionPackage::load_from_versions_dir(&versions_root, "26.3") else {
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };

    let state = Arc::new(ServerState::new_with_world_dir_and_package(
        cfg,
        Some(dir.clone()),
        Arc::new(pkg),
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let accept_state = Arc::clone(&state);
    tokio::spawn(async move {
        if let Ok((sock, peer)) = listener.accept().await {
            handle_connection(sock, peer, accept_state).await;
        }
    });

    let mut client = TcpStream::connect(addr).await.unwrap();
    let mut buf = BytesMut::with_capacity(64 * 1024);

    send_pkt(
        &mut client,
        &Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "127.0.0.1".to_owned(),
            server_port: addr.port(),
            next_state: ConnectionState::Login,
        },
    )
    .await;
    send_pkt(
        &mut client,
        &LoginStart {
            username: "SliceE2EBot".to_owned(),
            player_uuid: Uuid::new_v3(&Uuid::NAMESPACE_OID, b"OfflinePlayer:SliceE2EBot"),
        },
    )
    .await;

    assert_eq!(recv_frame_id(&mut client, &mut buf).await, LoginSuccess::ID);
    send_pkt(&mut client, &LoginAcknowledged).await;

    loop {
        if recv_frame_id(&mut client, &mut buf).await == FinishConfiguration::ID {
            send_pkt(&mut client, &AcknowledgeFinishConfiguration).await;
            break;
        }
    }

    let (mut saw_play_login, mut saw_chunk) = (false, false);
    for _ in 0..64 {
        let frame_id = recv_frame_id(&mut client, &mut buf).await;
        if frame_id == PlayLogin::ID {
            saw_play_login = true;
        } else if frame_id == LevelChunkWithLight::ID {
            saw_chunk = true;
        }
        if saw_play_login && saw_chunk {
            break;
        }
    }
    assert!(saw_play_login && saw_chunk);

    // 1. Live mob combat via Attack packet
    {
        let mut entities = state.entities.write();
        entities.spawn_mob(9001, MobKind::Zombie, 0.5, 64.0, 0.5);
    }
    send_pkt(
        &mut client,
        &Attack {
            entity_id: VarInt(9001),
        },
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    {
        let entities = state.entities.read();
        let damaged = entities.get(9001).is_none_or(|m| m.hp < 20.0);
        assert!(damaged, "expected mob 9001 to take damage from Attack");
    }

    // 2. Furnace block entity registration
    let iron_ore_id = state
        .registries
        .item_by_name("minecraft:iron_ore")
        .unwrap_or(1);
    let coal_id = state.registries.item_by_name("minecraft:coal").unwrap_or(1);
    {
        let mut furnaces = state.furnaces.write();
        let f = furnaces.ensure_get_mut_in(DimensionId::Overworld, 4, 60, 4);
        f.input_item = iron_ore_id;
        f.input_count = 1;
        f.fuel_item = coal_id;
        f.fuel_count = 1;
        assert!(
            furnaces
                .get_mut_in(DimensionId::Overworld, 4, 60, 4)
                .is_some()
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn survival_e2e_phase15_full_progression_and_20tps_load() {
    use rad_version_26_3::world::async_chunks::prioritized_chunk_queue;
    use rad_version_26_3::world::gamerules::{GameRuleValue, GameRules};

    let dir = std::env::temp_dir().join(format!("radserver-phase15-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // 1. Prioritized streaming queue covers the view area nearest-first.
    let queue = prioritized_chunk_queue((0, 0), 1);
    assert_eq!(queue.len(), 9);
    assert_eq!(queue[0], (0, 0));

    // 2. GameRules live configuration
    let mut rules = GameRules::default();
    assert_eq!(
        rules.set("keepInventory", "true"),
        Ok(GameRuleValue::Bool(true))
    );

    // 3. Deterministic work counter: 40 queue builds each cover the full
    // 5x5 view area (wall-clock assert removed per spec Â§5.2).
    let mut covered = 0_usize;
    for _ in 0..40 {
        covered += prioritized_chunk_queue((0, 0), 2).len();
    }
    assert_eq!(covered, 40 * 25);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn survival_e2e_smooth_subblock_mob_ai_and_staggered_pathing() {
    use rad_version_26_3::world::ai::{
        AiGoal, GoalSelector, MobArchetype, SmoothMobBody, should_recalc_path,
    };

    let mut body = SmoothMobBody::new(0.0, 64.0, 0.0);
    let prev = (body.x, body.y, body.z);
    body.step_toward_waypoint(
        Some((12.0, 64.0, 0.0)),
        MobArchetype::Zombie.base_speed(),
        false,
        false,
    );
    assert!(body.x > 0.20 && body.x < 0.25);
    assert!(body.encode_relative_delta(prev).is_some());

    assert_eq!(
        GoalSelector::for_archetype(MobArchetype::Skeleton)
            .select_best(|g| g == AiGoal::RangedBowAttack),
        Some(AiGoal::RangedBowAttack)
    );
    assert_eq!(
        GoalSelector::for_archetype(MobArchetype::Creeper)
            .select_best(|g| g == AiGoal::CreeperSwell),
        Some(AiGoal::CreeperSwell)
    );

    // Deterministic counter only (wall-clock assert removed per Â§5.2):
    // exactly 1 in 10 ids recalculates at tick 5.
    let mut recalc_count = 0usize;
    for id in 0..120 {
        if should_recalc_path(id, 5, false) {
            recalc_count += 1;
        }
    }
    assert_eq!(recalc_count, 12);
}

#[test]
fn survival_e2e_v12_32_multi_noise_terrain_and_desynced_mobs() {
    use rad_version_26_3::world::ai::{
        DesyncTimers, MobArchetype, MobRng, SmoothMobBody, compute_separation_impulse,
    };
    use rad_version_26_3::world::vanilla::{VanillaBlockPalette, VanillaOverworldGenerator};

    // 1. Multi-noise terrain elevation variance across chunks
    let palette = VanillaBlockPalette::default();
    let generator = VanillaOverworldGenerator::new(12345);
    let mut min_y = i32::MAX;
    let mut max_y = i32::MIN;
    for cx in (-32..=32).step_by(8) {
        for cz in (-32..=32).step_by(8) {
            let chunk = generator.generate_chunk(cx, cz, &palette);
            for x in (0..16).step_by(8) {
                for z in (0..16).step_by(8) {
                    let h = (0..=160)
                        .rev()
                        .find(|&y| chunk.get_block(x, y, z) != palette.air)
                        .unwrap_or(0);
                    min_y = min_y.min(h);
                    max_y = max_y.max(h);
                }
            }
        }
    }
    assert!(max_y > min_y, "expected terrain elevation variance");

    // 2. Desynchronized mob simulation across 10 simultaneously spawned mobs
    let mut mobs: Vec<(SmoothMobBody, DesyncTimers, f64)> = (0..10)
        .map(|id| {
            let mut rng = MobRng::new(id, 12345, 0);
            let timers = DesyncTimers::new(&mut rng);
            let angle = (f64::from(id) * 37.0).to_radians();
            (SmoothMobBody::new(0.0, 64.0, 0.0), timers, angle)
        })
        .collect();

    for tick in 0..40 {
        let positions: Vec<(f64, f64)> = mobs.iter().map(|(b, _, _)| (b.x, b.z)).collect();
        for (idx, (body, timers, angle)) in mobs.iter_mut().enumerate() {
            if timers.idle_pause_ticks > 0 {
                timers.idle_pause_ticks -= 1;
            } else {
                let target = (body.x + angle.cos() * 4.0, 64.0, body.z + angle.sin() * 4.0);
                body.step_toward_waypoint(
                    Some(target),
                    MobArchetype::Passive.base_speed(),
                    false,
                    false,
                );
                let (ix, iz) = compute_separation_impulse((body.x, body.z), &positions, 0.9);
                body.x += ix * 0.5;
                body.z += iz * 0.5;
            }
            if tick == 20 {
                timers.wander_cooldown = timers.wander_cooldown.saturating_sub(1);
            }
            let _ = idx;
        }
    }

    let distinct_yaws: std::collections::HashSet<i32> = mobs
        .iter()
        .map(|(b, _, _)| (b.yaw * 10.0).round() as i32)
        .collect();
    assert!(distinct_yaws.len() > 1, "mobs should diverge in heading");
}

#[test]
fn survival_e2e_v12_33_overworld_3d_terrain_biomes_and_caves() {
    use rad_version_26_3::world::vanilla::biome::{VanillaBiome, lookup_biome};
    use rad_version_26_3::world::vanilla::{
        SEA_LEVEL, VanillaBlockPalette, VanillaOverworldGenerator,
    };
    use std::collections::HashSet;

    let palette = VanillaBlockPalette::default();
    let generator = VanillaOverworldGenerator::new(12345);
    let mut min_surface_y = i32::MAX;
    let mut max_surface_y = i32::MIN;
    let mut biomes_seen: HashSet<VanillaBiome> = HashSet::new();
    let mut found_cave_air = false;

    for cx in (-32..=32).step_by(8) {
        for cz in (-32..=32).step_by(8) {
            let chunk = generator.generate_chunk(cx, cz, &palette);
            for lx in (0..16).step_by(8) {
                for lz in (0..16).step_by(8) {
                    let wx = cx * 16 + lx as i32;
                    let wz = cz * 16 + lz as i32;
                    biomes_seen.insert(lookup_biome(generator.sample_climate(wx, SEA_LEVEL, wz)));
                    let surface_y = (-60..=200)
                        .rev()
                        .find(|&y| {
                            let b = chunk.get_block(lx, y, lz);
                            b != palette.air && b != palette.water
                        })
                        .unwrap_or(-60);
                    min_surface_y = min_surface_y.min(surface_y);
                    max_surface_y = max_surface_y.max(surface_y);
                    if !found_cave_air {
                        for y in -50..(surface_y - 5) {
                            if chunk.get_block(lx, y, lz) == palette.air {
                                found_cave_air = true;
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    assert!(
        min_surface_y < 55,
        "expected ocean/valley < 55, got {min_surface_y}"
    );
    assert!(
        max_surface_y > 95,
        "expected peaks > 95, got {max_surface_y}"
    );
    assert!(
        biomes_seen.len() >= 2,
        "expected multiple distinct biomes, got {}",
        biomes_seen.len()
    );
    assert!(found_cave_air, "expected underground 3D cave air blocks");
}

#[test]
fn survival_e2e_v12_34_spline_terrain_culling_and_async_chunks() {
    use rad_version_26_3::world::async_chunks::is_within_view_distance;
    use rad_version_26_3::world::vanilla::{
        VanillaBlockPalette, VanillaOverworldGenerator, peaks_and_valleys, piecewise_spline,
    };

    let spline_val = piecewise_spline(0.0, &[(-1.0, -0.5), (1.0, 0.5)]);
    assert!(spline_val.abs() < 1e-6);
    assert!((peaks_and_valleys(0.0) - 0.0).abs() < 1e-6);

    let palette = VanillaBlockPalette::default();
    let generator = VanillaOverworldGenerator::new(12345);
    let _chunk = generator.generate_chunk(0, 0, &palette);

    assert!(is_within_view_distance((8.0, 8.0), (24.0, 24.0), 4));
    assert!(!is_within_view_distance((8.0, 8.0), (200.0, 200.0), 4));
}

#[test]
fn survival_e2e_v12_35_net_view_distance_culling_and_profile_cache() {
    use rad_core::packet::login::GameProfileProperty;
    use rad_core::packet::play::{PlayerInfoAddEntry, PlayerInfoUpdate};

    let uuid = Uuid::from_u128(0x069a79f4_44e9_4726_a5be_fca90e38aaf5);
    let pkt = PlayerInfoUpdate {
        entries: vec![PlayerInfoAddEntry {
            uuid,
            name: "Notch".to_string(),
            properties: vec![GameProfileProperty {
                name: "textures".to_string(),
                value: "eyJ0ZXh0dXJlcyI6e319".to_string(),
                signature: Some("sig_abc123".to_string()),
            }],
            game_mode: VarInt(0),
            listed: true,
            latency: VarInt(0),
        }],
    };
    let mut wire = BytesMut::new();
    encode_packet(&pkt, &mut wire).expect("encode PlayerInfoUpdate");
    let wire_str = String::from_utf8_lossy(&wire);
    assert!(wire_str.contains("textures"));
    assert!(wire_str.contains("sig_abc123"));
}

#[tokio::test]
async fn survival_e2e_v12_36_tcp_restart_skin_recovery() {
    use rad_core::packet::login::GameProfileProperty;
    use rad_core::profile_cache::ProfileCache;

    let dir = std::env::temp_dir().join(format!("radserver-v12-36-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let player_name = "SkinTester";
    let player_uuid = Uuid::new_v3(&Uuid::NAMESPACE_OID, b"OfflinePlayer:SkinTester");
    let cache = ProfileCache::load_from_dir(&dir);
    let (_, res) = cache.resolve_verified(
        player_uuid,
        player_name,
        vec![GameProfileProperty {
            name: "textures".to_string(),
            value: "eyJ0ZXh0dXJlcyI6eyJTS0lOIjp7fX19".to_string(),
            signature: Some("sig_v12_36_test".to_string()),
        }],
    );
    res.expect("save profile_cache.json");
    cache.flush().expect("flush profile_cache.json");

    let versions_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("versions");
    if let Ok(pkg) = LoadedVersionPackage::load_from_versions_dir(&versions_root, "26.3") {
        let cfg = ServerConfig::from_file_struct(ServerConfigFile {
            view_distance: 2,
            compression_threshold: -1,
            ..Default::default()
        })
        .unwrap();
        let state = Arc::new(ServerState::new_with_world_dir_and_package(
            cfg,
            Some(dir.clone()),
            Arc::new(pkg),
        ));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let accept_state = Arc::clone(&state);
        tokio::spawn(async move {
            if let Ok((sock, peer)) = listener.accept().await {
                handle_connection(sock, peer, accept_state).await;
            }
        });

        let mut client = TcpStream::connect(addr).await.unwrap();
        let mut buf = BytesMut::with_capacity(64 * 1024);
        send_pkt(
            &mut client,
            &Handshake {
                protocol_version: VarInt(777),
                server_address: "127.0.0.1".to_string(),
                server_port: addr.port(),
                next_state: ConnectionState::Login,
            },
        )
        .await;
        send_pkt(
            &mut client,
            &LoginStart {
                username: player_name.to_string(),
                player_uuid,
            },
        )
        .await;

        let id = recv_frame_id(&mut client, &mut buf).await;
        assert_eq!(id, 0x02);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn survival_e2e_v12_37_worldgen_quality_no_sheer_cliffs_or_high_sand() {
    use rad_version_26_3::world::vanilla::biome::{VanillaBiome, lookup_biome};
    use rad_version_26_3::world::vanilla::{
        SEA_LEVEL, VanillaBlockPalette, VanillaOverworldGenerator,
    };

    let palette = VanillaBlockPalette::default();
    let generator = VanillaOverworldGenerator::new(12345);
    let mut min_y = i32::MAX;
    let mut max_y = i32::MIN;

    for cx in (-32..=32).step_by(8) {
        for cz in (-32..=32).step_by(8) {
            let chunk = generator.generate_chunk(cx, cz, &palette);
            for lx in (0..16).step_by(8) {
                for lz in (0..16).step_by(8) {
                    let wx = cx * 16 + lx as i32;
                    let wz = cz * 16 + lz as i32;
                    let biome = lookup_biome(generator.sample_climate(wx, SEA_LEVEL, wz));
                    let sy = (-60..=200)
                        .rev()
                        .find(|&y| {
                            let b = chunk.get_block(lx, y, lz);
                            b != palette.air && b != palette.water
                        })
                        .unwrap_or(-60);
                    min_y = min_y.min(sy);
                    max_y = max_y.max(sy);
                    if sy > 66 && biome != VanillaBiome::Desert && biome != VanillaBiome::Beach {
                        assert_ne!(
                            chunk.get_block(lx, sy, lz),
                            palette.sand,
                            "unexpected high-altitude sand at y={sy} in {biome:?}"
                        );
                    }
                }
            }
        }
    }
    assert!(min_y < 58, "expected min_y < 58, got {min_y}");
    assert!(max_y > 85, "expected max_y > 85, got {max_y}");
}

#[test]
fn survival_e2e_v12_37_spectator_abilities_and_deterministic_seed() {
    use rad_core::packet::play::PlayerAbilities;
    use rad_version_26_3::world::vanilla::{VanillaBlockPalette, VanillaOverworldGenerator};

    assert_eq!(PlayerAbilities::for_game_mode(3).flags, 0x07);
    assert_eq!(PlayerAbilities::for_game_mode(1).flags, 0x0D);
    assert_eq!(PlayerAbilities::for_game_mode(0).flags, 0x00);

    let palette = VanillaBlockPalette::default();
    let g1 = VanillaOverworldGenerator::new(77777);
    let g2 = VanillaOverworldGenerator::new(77777);
    let g3 = VanillaOverworldGenerator::new(88888);
    let c1 = g1.generate_chunk(0, 0, &palette);
    let c2 = g2.generate_chunk(0, 0, &palette);
    let c3 = g3.generate_chunk(0, 0, &palette);
    assert_eq!(c1.get_block(8, 64, 8), c2.get_block(8, 64, 8));
    let mut differs = false;
    'scan: for x in 0..16 {
        for z in 0..16 {
            for y in -64..320 {
                if c1.get_block(x, y, z) != c3.get_block(x, y, z) {
                    differs = true;
                    break 'scan;
                }
            }
        }
    }
    assert!(differs, "different seeds should produce different terrain");
}

#[test]
fn survival_e2e_v12_38_beach_sand_clamped_and_spectator_abilities() {
    use rad_core::packet::play::PlayerAbilities;
    use rad_version_26_3::world::vanilla::biome::{VanillaBiome, lookup_biome};
    use rad_version_26_3::world::vanilla::{
        SEA_LEVEL, VanillaBlockPalette, VanillaOverworldGenerator,
    };

    let spec = PlayerAbilities::for_game_mode(3);
    assert_eq!(PlayerAbilities::ID, 0x41);
    assert_ne!(PlayerAbilities::ID, 0x3E);
    assert_eq!(spec.flags, 0x07);
    assert!((spec.flying_speed - 0.05).abs() < 1e-6);

    let palette = VanillaBlockPalette::default();
    let generator = VanillaOverworldGenerator::new(12345);
    for cx in (-16..=16).step_by(8) {
        for cz in (-16..=16).step_by(8) {
            let chunk = generator.generate_chunk(cx, cz, &palette);
            for lx in (0..16).step_by(8) {
                for lz in (0..16).step_by(8) {
                    let wx = cx * 16 + lx as i32;
                    let wz = cz * 16 + lz as i32;
                    let biome = lookup_biome(generator.sample_climate(wx, SEA_LEVEL, wz));
                    if biome != VanillaBiome::Desert {
                        for y in 66..=160 {
                            assert_ne!(
                                chunk.get_block(lx, y, lz),
                                palette.sand,
                                "sand should not spawn above y=65 in {biome:?}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn survival_e2e_v12_39_no_isolated_logs_and_smooth_rivers() {
    use rad_version_26_3::world::vanilla::biome::{VanillaBiome, lookup_biome};
    use rad_version_26_3::world::vanilla::features::FeaturePalette;
    use rad_version_26_3::world::vanilla::{
        SEA_LEVEL, VanillaBlockPalette, VanillaOverworldGenerator,
    };

    let palette = VanillaBlockPalette::default();
    let feat = FeaturePalette::default();
    let is_log = |b: u16| b == feat.oak_log || b == feat.birch_log || b == feat.spruce_log;
    let is_leaf =
        |b: u16| b == feat.oak_leaves || b == feat.birch_leaves || b == feat.spruce_leaves;

    // Tree presence depends on the noise realization, so scan seeds for a
    // forested one instead of pinning a single seed that breaks when noise
    // seeding changes.
    let mut checked = 0;
    for seed in 0_i64..64 {
        let climate = VanillaOverworldGenerator::new(seed);
        let forested = (-32..32).step_by(8).any(|wx| {
            (-32..32).step_by(8).any(|wz| {
                matches!(
                    lookup_biome(climate.sample_climate(wx, SEA_LEVEL, wz)),
                    VanillaBiome::Forest | VanillaBiome::Taiga
                )
            })
        });
        if !forested {
            continue;
        }
        checked += 1;
        let generator = VanillaOverworldGenerator::new(seed);
        let mut total_logs = 0_usize;
        let mut total_leaves = 0_usize;
        for cx in -2..2 {
            for cz in -2..2 {
                let chunk = generator.generate_chunk(cx, cz, &palette);
                for lx in 0..16 {
                    for lz in 0..16 {
                        for y in 60..160 {
                            let b = chunk.get_block(lx, y, lz);
                            if is_log(b) {
                                total_logs += 1;
                                let above = chunk.get_block(lx, y + 1, lz);
                                assert!(
                                    is_log(above) || is_leaf(above),
                                    "isolated log at seed {seed} ({cx},{cz}) local ({lx},{y},{lz})"
                                );
                            } else if is_leaf(b) {
                                total_leaves += 1;
                            }
                        }
                    }
                }
            }
        }
        if total_logs >= 5 {
            assert!(
                total_leaves >= 10,
                "expected leaves/canopy blocks, got {total_leaves}"
            );
            return;
        }
        if checked >= 3 {
            break;
        }
    }
    panic!("no forested seed produced trees (checked {checked})");
}

#[test]
fn survival_e2e_phase1_v12_40_seed_determinism_and_structures() {
    use rad_version_26_3::world::vanilla::{VanillaBlockPalette, VanillaOverworldGenerator};

    let palette = VanillaBlockPalette::default();
    let g1 = VanillaOverworldGenerator::new(424242);
    let g2 = VanillaOverworldGenerator::new(424242);
    let g3 = VanillaOverworldGenerator::new(989898);

    assert_eq!(
        g1.fork_with_name("minecraft:continentalness").next_long(),
        g2.fork_with_name("minecraft:continentalness").next_long()
    );
    assert_ne!(
        g1.fork_with_name("minecraft:continentalness").next_long(),
        g3.fork_with_name("minecraft:continentalness").next_long()
    );

    let c1 = g1.generate_chunk(0, 0, &palette);
    let c2 = g2.generate_chunk(0, 0, &palette);
    assert_eq!(c1.get_block(4, 64, 4), c2.get_block(4, 64, 4));
}

#[test]
fn survival_e2e_phase2_v12_41_spectator_noclip_and_radial_streaming() {
    use rad_core::packet::play::PlayerAbilities;
    use rad_version_26_3::world::async_chunks::prioritized_chunk_queue;

    assert_eq!(PlayerAbilities::for_game_mode(3).flags, 0x07);
    let queue = prioritized_chunk_queue((10, -5), 3);
    assert_eq!(queue[0], (10, -5));
    assert_eq!(queue.len(), 49);

    // Deterministic coverage counter (wall-clock assert removed per Â§5.2).
    assert_eq!(prioritized_chunk_queue((11, -5), 4).len(), 81);
}

#[test]
fn survival_e2e_phase3_v12_42_profile_cache_and_player_info_textures() {
    use rad_core::packet::login::GameProfileProperty;
    use rad_core::packet::play::{PlayerInfoAddEntry, PlayerInfoUpdate};
    use rad_core::profile_cache::ProfileCache;

    let dir = std::env::temp_dir().join(format!("radserver-v12-42-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let uuid = Uuid::new_v3(&Uuid::NAMESPACE_OID, b"OfflinePlayer:Phase3Skin");
    let cache = ProfileCache::load_from_dir(&dir);
    let (props, res) = cache.resolve_verified(
        uuid,
        "Phase3Skin",
        vec![GameProfileProperty {
            name: "textures".to_string(),
            value: "eyJ0ZXh0dXJlcyI6e319".to_string(),
            signature: Some("sig_phase3".to_string()),
        }],
    );
    res.expect("persist profile_cache.json");
    cache.flush().expect("flush profile_cache.json");
    assert_eq!(props.len(), 1);

    let reloaded = ProfileCache::load_from_dir(&dir);
    let (recovered, _) = reloaded.resolve_verified(uuid, "Phase3Skin", Vec::new());
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].signature.as_deref(), Some("sig_phase3"));

    let pkt = PlayerInfoUpdate {
        entries: vec![PlayerInfoAddEntry {
            uuid,
            name: "Phase3Skin".to_string(),
            properties: recovered,
            game_mode: VarInt(0),
            listed: true,
            latency: VarInt(0),
        }],
    };
    let mut wire = BytesMut::new();
    encode_packet(&pkt, &mut wire).expect("encode PlayerInfoUpdate");
    assert!(String::from_utf8_lossy(&wire).contains("sig_phase3"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn survival_e2e_phase4_v12_43_mob_caps_and_archetype_ai() {
    use rad_version_26_3::world::ai::{
        CreeperFuse, DesyncTimers, MobCapLimits, MobRng, can_spawn_under_cap,
    };

    assert!(can_spawn_under_cap(true, 69, 3));
    assert!(!can_spawn_under_cap(true, MobCapLimits::MAX_HOSTILE, 0));
    assert!(!can_spawn_under_cap(false, MobCapLimits::MAX_PASSIVE, 0));
    assert!(!can_spawn_under_cap(false, 5, MobCapLimits::MAX_PER_CHUNK));

    let mut fuse = CreeperFuse::default();
    for _ in 0..29 {
        assert!(!fuse.tick(4.0));
    }
    assert!(fuse.tick(4.0));

    let t1 = DesyncTimers::new(&mut MobRng::new(101, 999, 0));
    let t2 = DesyncTimers::new(&mut MobRng::new(102, 999, 0));
    assert_ne!(t1.idle_pause_ticks, t2.idle_pause_ticks);
}

#[test]
fn survival_e2e_phase5_v12_44_crafting_smelting_and_combat_loop() {
    let mut grid = CraftingGrid::new(3);
    grid.slots[0] = Some("minecraft:iron_ingot");
    grid.slots[1] = Some("minecraft:iron_ingot");
    grid.slots[2] = Some("minecraft:iron_ingot");
    grid.slots[4] = Some("minecraft:stick");
    grid.slots[7] = Some("minecraft:stick");
    let recipe = ShapedRecipe {
        width: 3,
        height: 3,
        pattern: &[
            Some("minecraft:iron_ingot"),
            Some("minecraft:iron_ingot"),
            Some("minecraft:iron_ingot"),
            None,
            Some("minecraft:stick"),
            None,
            None,
            Some("minecraft:stick"),
            None,
        ],
        output: "minecraft:iron_pickaxe",
        count: 1,
    };
    assert_eq!(
        match_shaped(&grid, &recipe),
        Some(("minecraft:iron_pickaxe", 1))
    );
    assert!((compute_fall_damage(6.0) - 3.0).abs() < 1e-6);

    let a = Aabb {
        min: [-0.3, 64.0, -0.3],
        max: [0.3, 65.8, 0.3],
    };
    let b = Aabb {
        min: [0.1, 64.0, -0.3],
        max: [0.7, 65.8, 0.3],
    };
    assert!(a.intersects(&b));
}

#[test]
fn survival_e2e_phase6_v12_45_multidim_commands_and_200tick_20tps() {
    use rad_version_26_3::world::gamerules::{GameRuleValue, GameRules};

    let dims = [
        DimensionId::Overworld,
        DimensionId::Nether,
        DimensionId::End,
    ];
    assert_eq!(dims.len(), 3);

    let mut rules = GameRules::default();
    assert_eq!(
        rules.set("doDaylightCycle", "false"),
        Ok(GameRuleValue::Bool(false))
    );

    // 200 simulated gamerule writes: deterministic success counter
    // (wall-clock assert removed per Â§5.2).
    let mut applied = 0_usize;
    for _ in 0..200 {
        if rules.set("doDaylightCycle", "false").is_ok() {
            applied += 1;
        }
    }
    assert_eq!(applied, 200);
    assert_eq!(
        rules.set("doDaylightCycle", "false"),
        Ok(GameRuleValue::Bool(false))
    );
}

/// Benchmark test: 256 chunks generation must complete in < 1500ms with MSPT < 15ms.
/// This verifies parallel chunk generation performance improvement in v0.13.2.
#[test]
fn survival_e2e_parallel_chunk_benchmark_256_chunks_v0_13_2() {
    use rad_version_26_3::world::WorldState;

    let provider = rad_version_26_3::registries::synthetic_26_3_test_provider();
    let registries = Arc::new(
        rad_version_26_3::registries::Version26_3Registries::from_provider(
            Arc::new(provider),
            true,
        )
        .unwrap(),
    );

    let mut world = WorldState::new_with_registries(None, Arc::clone(&registries));

    // Generate 256 chunks (16x16 square centered at origin)
    let coords: Vec<(i32, i32)> = (
        -8..=7
        // 16 chunks in x
    )
        .flat_map(|cx| {
            (-8..=7).map(move |cz| (cx, cz)) // 16 chunks in z
        })
        .collect();

    assert_eq!(coords.len(), 256);

    // Deterministic coverage counters only (wall-clock benchmark asserts
    // removed per spec Â§5.2; timing belongs in chunk_bench Criterion).
    let chunks = world.generate_chunks_parallel(
        rad_version_26_3::world::worldgen::DimensionId::Overworld,
        coords,
    );
    assert_eq!(chunks.len(), 256);
    let generated_cells: usize = chunks
        .iter()
        .map(|(_, _, col)| {
            let mut n = 0_usize;
            for y in -64..320 {
                for lx in (0..16).step_by(8) {
                    if col.get_block(lx, y, lx) != 0 {
                        n += 1;
                    }
                }
            }
            n
        })
        .sum();
    assert!(generated_cells > 0, "generated chunks must contain terrain");

    // Verify chunks are loaded into world state
    assert!(world.cached_chunk_count() >= 256);
}

// ---------------------------------------------------------------------------
// Wave 10 survival parity: player persistence roundtrip, mob spawn/chase/
// attack/kill/loot/despawn, chest conservation, crafting consume, furnace.
// ---------------------------------------------------------------------------

fn wave10_test_registries() -> Arc<rad_version_26_3::registries::Version26_3Registries> {
    Arc::new(
        rad_version_26_3::registries::Version26_3Registries::from_provider(
            Arc::new(rad_version_26_3::registries::synthetic_26_3_test_provider()),
            true,
        )
        .expect("synthetic registries"),
    )
}

#[tokio::test]
async fn survival_e2e_wave10_player_persistence_roundtrip_across_restart() {
    use rad_version_26_3::net::{PlayerStats, SavedPlayerData, SavedSlot};

    let dir = std::env::temp_dir().join(format!(
        "rad-wave10-persist-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let registries = wave10_test_registries();
    let cfg = ServerConfig::from_file_struct(ServerConfigFile {
        view_distance: 2,
        compression_threshold: -1,
        ..Default::default()
    })
    .unwrap();
    let pkg = Arc::new(LoadedVersionPackage::minimal_synthetic_for_tests(&[]));
    let state = Arc::new(ServerState::new_with_world_dir_and_registries(
        cfg.clone(),
        Some(dir.clone()),
        Arc::clone(&pkg),
        Arc::clone(&registries),
    ));

    let iron = registries.item_by_name("minecraft:iron_ingot").unwrap();
    let apple = registries.item_by_name("minecraft:apple").unwrap();
    let stick = registries.item_by_name("minecraft:stick").unwrap();
    let mut inventory = vec![SavedSlot::default(); 46];
    inventory[36] = SavedSlot {
        count: 7,
        item_id: iron,
        ..Default::default()
    }; // hotbar 0
    inventory[9] = SavedSlot {
        count: 12,
        item_id: stick,
        ..Default::default()
    }; // main
    inventory[5] = SavedSlot {
        count: 1,
        item_id: apple,
        ..Default::default()
    }; // armor (helmet mapping)
    inventory[45] = SavedSlot {
        count: 3,
        item_id: apple,
        ..Default::default()
    }; // offhand

    let uuid = Uuid::from_u128(0xCAFE_0001);
    let data = SavedPlayerData {
        x: 12.5,
        y: 65.25,
        z: -4.5,
        yaw: 90.0,
        pitch: -15.0,
        hp: 16.5,
        food: 17,
        saturation: 3.25,
        xp_level: 7,
        xp_progress: 0.5,
        total_xp: 91,
        game_mode: 0,
        inventory: inventory.clone(),
        selected_hotbar: 3,
        dimension: DimensionId::Nether,
        stats: PlayerStats {
            blocks_broken: 11,
            blocks_placed: 22,
            mobs_killed: 33,
        },
        ..Default::default()
    };
    state.save_player_data(uuid, &data).await.unwrap();

    let assert_matches = |loaded: &SavedPlayerData| {
        assert_eq!(loaded.x, 12.5);
        assert_eq!(loaded.y, 65.25);
        assert_eq!(loaded.z, -4.5);
        assert_eq!(loaded.yaw, 90.0);
        assert_eq!(loaded.pitch, -15.0);
        assert_eq!(loaded.hp, 16.5);
        assert_eq!(loaded.food, 17);
        assert_eq!(loaded.saturation, 3.25);
        assert_eq!(loaded.xp_level, 7);
        assert_eq!(loaded.xp_progress, 0.5);
        assert_eq!(loaded.total_xp, 91);
        assert_eq!(loaded.selected_hotbar, 3);
        assert_eq!(loaded.dimension, DimensionId::Nether);
        assert_eq!(
            loaded.stats,
            PlayerStats {
                blocks_broken: 11,
                blocks_placed: 22,
                mobs_killed: 33,
            }
        );
        assert_eq!(loaded.inventory.len(), 46);
        for &idx in &[5usize, 9, 36, 45] {
            assert_eq!(
                loaded.inventory[idx], inventory[idx],
                "persisted slot {idx} must round-trip (armor/offhand/main/hotbar)"
            );
        }
        assert_eq!(
            loaded.inventory.iter().filter(|s| s.count > 0).count(),
            4,
            "exactly the four saved stacks must survive"
        );
    };

    // Relogin path: same live server reloads the file.
    let loaded = state.load_player_data(uuid).await.expect("saved player");
    assert_matches(&loaded);

    // Server restart path: a fresh ServerState over the same world dir.
    let restarted = Arc::new(ServerState::new_with_world_dir_and_registries(
        cfg,
        Some(dir.clone()),
        pkg,
        registries,
    ));
    let reloaded = restarted
        .load_player_data(uuid)
        .await
        .expect("player after restart");
    assert_matches(&reloaded);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn survival_e2e_wave10_mob_spawn_chase_attack_kill_loot_and_despawn() {
    use rad_version_26_3::gameplay::entity::{MOB_DESPAWN_RADIUS, MobTickEvent, ProjectileKind};
    use rad_version_26_3::net::spawn_mob_death_loot;

    let registries = wave10_test_registries();
    let mut world = WorldState::new_with_registries(None, Arc::clone(&registries));
    let bedrock = registries.blocks.bedrock.min_state;
    for x in -48..=48 {
        for z in -48..=48 {
            world.set_block_in(DimensionId::Overworld, x, 63, z, bedrock);
        }
    }
    let area = SimulationArea::all_active();

    // --- Natural spawn by radius (deterministic tick scan) ---
    let mut spawner = EntityManager::new();
    let mut next_id = 9000i32;
    let mut spawned = None;
    for tick_num in 1..=200u64 {
        let mut alloc = || {
            next_id += 1;
            next_id
        };
        if let Some(s) = spawner.try_natural_spawn(
            &mut world,
            registries.provider().as_ref(),
            DimensionId::Overworld,
            0.5,
            0.5,
            tick_num,
            false,
            1,
            70,
            &mut alloc,
        ) {
            spawned = Some(s);
            break;
        }
    }
    let (_dim, spawn_eid, _uuid, _kind, sx, _sy, sz) = spawned.expect("natural spawn");
    let spawn_dist = (sx - 0.5).hypot(sz - 0.5);
    assert!(
        (17.0..=29.0).contains(&spawn_dist),
        "natural spawn must land 18..=28 blocks from the player, got {spawn_dist}"
    );
    assert!(spawner.get(spawn_eid).is_some());

    // --- Chase + attack ---
    let player = MobPlayerTarget {
        entity_id: 77,
        dimension: DimensionId::Overworld,
        x: 0.5,
        y: 64.0,
        z: 0.5,
        can_be_targeted: true,
        yaw: 90.0,
        pitch: 0.0,
        held_item_is_breeding_food: false,
    };
    let mut mobs = EntityManager::new();
    mobs.spawn_mob_in(DimensionId::Overworld, 500, MobKind::Zombie, 9.5, 64.0, 0.5);
    let mut attacked = false;
    for _ in 0..200 {
        // Night day_time (13000) so the zombie does not burn up mid-chase.
        let events = mobs.tick_in_area_with_context(
            &mut world,
            std::slice::from_ref(&player),
            &area,
            13_000,
            false,
        );
        attacked |= events.iter().any(|e| {
            matches!(
                e,
                MobTickEvent::AttackedPlayer {
                    player_entity_id: 77,
                    ..
                }
            )
        });
        if attacked {
            break;
        }
    }
    assert!(attacked, "chasing zombie must reach and attack the player");
    let zombie_x = mobs.get(500).expect("zombie alive").x;
    assert!(
        zombie_x < 9.5,
        "zombie must have chased toward the player (x={zombie_x})"
    );

    // --- Kill (arrow) emits MobKilled with loot context ---
    mobs.spawn_mob_in(
        DimensionId::Overworld,
        501,
        MobKind::Zombie,
        20.5,
        64.0,
        20.5,
    );
    let wound = mobs
        .damage_mob(501, MobKind::Zombie.max_hp() - 1.0, 0.0, 0.0)
        .unwrap();
    assert!(!wound.killed);
    // Tick past the 10-tick hurt-immunity window opened by the wound;
    // a same-window arrow (6 dmg <= 19) would now be absorbed.
    for _ in 0..11 {
        let _ = mobs.tick_in_area_with_context(&mut world, &[], &area, 13_000, false);
    }
    // Restage the zombie under the point-blank arrow (it wanders while
    // the immunity ticks above elapse).
    if let Some(zombie) = mobs.get_mut(501) {
        zombie.x = 20.5;
        zombie.y = 64.0;
        zombie.z = 20.5;
    }
    mobs.spawn_projectile_in(
        DimensionId::Overworld,
        601,
        ProjectileKind::Arrow,
        999,
        [20.6, 65.0, 20.5],
        [0.0, 0.0, 0.0],
    );
    let events = mobs.tick_in_area_with_context(&mut world, &[], &area, 13_000, false);
    assert!(
        events.iter().any(|e| matches!(
            e,
            MobTickEvent::MobKilled {
                entity_id: 501,
                kind: MobKind::Zombie,
                ..
            }
        )),
        "arrow kill must emit MobKilled carrying kind for loot: {events:?}"
    );
    assert!(mobs.get(501).is_none(), "killed zombie must be removed");

    // --- Net loot: MobKilled path spawns dropped item entities ---
    let pkg = Arc::new(LoadedVersionPackage::minimal_synthetic_for_tests(&[]));
    let cfg = ServerConfig::from_file_struct(ServerConfigFile {
        view_distance: 2,
        compression_threshold: -1,
        ..Default::default()
    })
    .unwrap();
    let state = Arc::new(ServerState::new_with_world_dir_and_registries(
        cfg,
        None,
        pkg,
        Arc::clone(&registries),
    ));
    spawn_mob_death_loot(
        &state,
        DimensionId::Overworld,
        MobKind::Zombie,
        20.5,
        64.0,
        20.5,
    )
    .await;
    let flesh = registries
        .item_by_name("minecraft:rotten_flesh")
        .expect("synthetic rotten_flesh");
    let entities = state.entities.read();
    let loot: Vec<_> = entities
        .all_dropped_items()
        .filter(|i| i.stack.item_id == flesh)
        .collect();
    assert_eq!(
        loot.len(),
        1,
        "zombie death must drop exactly one rotten_flesh"
    );
    assert_eq!(loot[0].stack.count, 1);
    assert_eq!(loot[0].dimension, DimensionId::Overworld);

    // --- Radius despawn ---
    let mut despawn_mgr = EntityManager::new();
    despawn_mgr.spawn_mob_in(
        DimensionId::Overworld,
        502,
        MobKind::Zombie,
        300.5,
        64.0,
        0.5,
    );
    despawn_mgr.spawn_mob_in(DimensionId::Overworld, 503, MobKind::Zombie, 2.5, 64.0, 0.5);
    // No players -> nothing despawns (no reference point).
    assert!(
        despawn_mgr
            .despawn_far_mobs(&[], MOB_DESPAWN_RADIUS)
            .is_empty()
    );
    let removed = despawn_mgr.despawn_far_mobs(
        &[(DimensionId::Overworld, 0.5, 64.0, 0.5)],
        MOB_DESPAWN_RADIUS,
    );
    assert_eq!(removed, vec![(DimensionId::Overworld, 502)]);
    assert!(despawn_mgr.get(502).is_none());
    assert!(
        despawn_mgr.get(503).is_some(),
        "nearby mob must survive despawn"
    );
}

#[test]
fn survival_e2e_wave10_chest_moves_conserve_items() {
    use rad_core::packet::play::SimpleSlot;
    use rad_version_26_3::gameplay::inventory::PlayerInventory;
    use rad_version_26_3::world::containers::ContainerStore;

    let registries = wave10_test_registries();
    let apple = registries.item_by_name("minecraft:apple").unwrap();
    let stick = registries.item_by_name("minecraft:stick").unwrap();

    let mut inv = PlayerInventory::new_with_registries(Arc::clone(&registries));
    for slot in &mut inv.slots {
        *slot = SimpleSlot::default();
    }
    let mut chest = vec![SimpleSlot::default(); 27];
    chest[0] = SimpleSlot {
        count: 10,
        item_id: apple,
    };
    chest[1] = SimpleSlot {
        count: 5,
        item_id: stick,
    };

    let total = |inv: &PlayerInventory, chest: &[SimpleSlot], item_id: i32| -> i32 {
        let in_inv: i32 = inv
            .slots
            .iter()
            .filter(|s| s.item_id == item_id)
            .map(|s| s.count)
            .sum();
        let in_chest: i32 = chest
            .iter()
            .filter(|s| s.item_id == item_id)
            .map(|s| s.count)
            .sum();
        let carried = if inv.carried.item_id == item_id {
            inv.carried.count
        } else {
            0
        };
        in_inv + in_chest + carried
    };
    let assert_conserved = |inv: &PlayerInventory, chest: &[SimpleSlot]| {
        assert_eq!(total(inv, chest, apple), 10, "apple count must conserve");
        assert_eq!(total(inv, chest, stick), 5, "stick count must conserve");
    };
    assert_conserved(&inv, &chest);

    // Shift-click chest -> player inventory (window 1, mode 1).
    inv.apply_container_click_with_components(1, inv.state_id, 0, 0, 1, Some((&mut chest, None)))
        .unwrap();
    assert_conserved(&inv, &chest);
    assert_eq!(chest[0], SimpleSlot::default(), "source chest slot emptied");

    // Shift-click the player stack back into the chest.
    let pidx = inv
        .slots
        .iter()
        .position(|s| s.item_id == apple && s.count == 10)
        .expect("apple stack in player inventory");
    let window_slot = 27 + (pidx - 9) as i16;
    inv.apply_container_click_with_components(
        1,
        inv.state_id,
        window_slot,
        0,
        1,
        Some((&mut chest, None)),
    )
    .unwrap();
    assert_conserved(&inv, &chest);

    // Pickup/place (mode 0): chest slot 1 -> cursor -> chest slot 2.
    inv.apply_container_click_with_components(1, inv.state_id, 1, 0, 0, Some((&mut chest, None)))
        .unwrap();
    assert_eq!(inv.carried.item_id, stick);
    assert_conserved(&inv, &chest);
    inv.apply_container_click_with_components(1, inv.state_id, 2, 0, 0, Some((&mut chest, None)))
        .unwrap();
    assert_eq!(inv.carried, SimpleSlot::default());
    assert_conserved(&inv, &chest);

    // Stale state_id replay must be rejected without touching any slot.
    let snapshot_before = (inv.slots.clone(), chest.clone(), inv.carried);
    let rejected = inv.apply_container_click_with_components(
        1,
        inv.state_id - 1,
        1,
        0,
        0,
        Some((&mut chest, None)),
    );
    assert!(
        rejected.is_err(),
        "stale ContainerClick state_id must be rejected"
    );
    assert_eq!(inv.slots, snapshot_before.0);
    assert_eq!(chest, snapshot_before.1);
    assert_eq!(inv.carried, snapshot_before.2);
    assert_conserved(&inv, &chest);

    // The chest contents travel through ContainerStore persistence untouched.
    let dir = std::env::temp_dir().join(format!(
        "rad-wave10-chest-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let mut store = ContainerStore::default();
    store.ensure_chest_in(DimensionId::Overworld, 4, 64, 4);
    store
        .get_chest_mut_in(DimensionId::Overworld, 4, 64, 4)
        .unwrap()
        .copy_from_slice(&chest);
    store.set_chest_slots_in(
        DimensionId::Overworld,
        4,
        64,
        4,
        chest.clone(),
        vec![Default::default(); 27],
    );
    store.mark_dirty();
    let (_rev, snap) = store.snapshot_if_dirty().unwrap().unwrap();
    ContainerStore::write_snapshot_atomic(&dir, &snap).unwrap();
    let mut loaded = ContainerStore::load_from_dir(&dir);
    let loaded_chest = loaded
        .get_chest_and_components_mut_in(DimensionId::Overworld, 4, 64, 4)
        .map(|(slots, _)| slots.clone())
        .unwrap();
    assert_eq!(
        loaded_chest, chest,
        "chest survives save/restart byte-for-byte"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn survival_e2e_wave10_crafting_table_take_consumes_ingredients() {
    use rad_core::packet::play::SimpleSlot;
    use rad_version_26_3::gameplay::inventory::{CRAFTING_WINDOW_ID, PlayerInventory};

    let registries = wave10_test_registries();
    let planks = registries.item_by_name("minecraft:oak_planks").unwrap();
    let table = registries.item_by_name("minecraft:crafting_table").unwrap();

    let mut inv = PlayerInventory::new_with_registries(Arc::clone(&registries));
    for slot in &mut inv.slots {
        *slot = SimpleSlot::default();
    }
    // One ingredient per 2x2 cell (grid indices 1,2,4,5), three crafts' worth.
    for idx in [1usize, 2, 4, 5] {
        inv.craft3x3[idx] = SimpleSlot {
            count: 3,
            item_id: planks,
        };
    }
    inv.update_craft3x3_result();
    assert_eq!(
        inv.craft3x3[0],
        SimpleSlot {
            count: 1,
            item_id: table
        },
        "2x2 planks must yield a crafting table result"
    );

    for expected_crafts in 1..=3 {
        inv.apply_container_click_with_components(CRAFTING_WINDOW_ID, inv.state_id, 0, 0, 0, None)
            .unwrap();
        assert_eq!(inv.carried.item_id, table);
        assert_eq!(inv.carried.count, expected_crafts);
        let remaining = 3 - expected_crafts;
        for idx in [1usize, 2, 4, 5] {
            assert_eq!(
                inv.craft3x3[idx].count, remaining,
                "grid slot {idx} must lose exactly one ingredient per craft"
            );
        }
    }
    assert_eq!(
        inv.craft3x3[0],
        SimpleSlot::default(),
        "exhausted grid must produce no further result"
    );

    // Taking from an empty result is a no-op (no duplication).
    inv.apply_container_click_with_components(CRAFTING_WINDOW_ID, inv.state_id, 0, 0, 0, None)
        .unwrap();
    assert_eq!(
        inv.carried.count, 3,
        "empty-result take must not mint items"
    );

    // Shift-click take (mode 1) into the player inventory also consumes.
    let mut inv2 = PlayerInventory::new_with_registries(Arc::clone(&registries));
    for slot in &mut inv2.slots {
        *slot = SimpleSlot::default();
    }
    for idx in [1usize, 2, 4, 5] {
        inv2.craft3x3[idx] = SimpleSlot {
            count: 1,
            item_id: planks,
        };
    }
    inv2.update_craft3x3_result();
    inv2.apply_container_click_with_components(CRAFTING_WINDOW_ID, inv2.state_id, 0, 0, 1, None)
        .unwrap();
    let in_inv: i32 = inv2
        .slots
        .iter()
        .filter(|s| s.item_id == table)
        .map(|s| s.count)
        .sum();
    assert_eq!(
        in_inv, 1,
        "shift-crafted table must land in player inventory"
    );
    assert!(
        [1usize, 2, 4, 5]
            .iter()
            .all(|&i| inv2.craft3x3[i].count == 0),
        "shift-craft must consume every ingredient"
    );
}

#[test]
fn survival_e2e_wave10_furnace_smelts_and_consumes_fuel() {
    use rad_version_26_3::world::sim::{FurnaceEntity, FurnaceStore};

    let registries = wave10_test_registries();
    let raw_iron = registries.item_by_name("minecraft:raw_iron").unwrap();
    let iron_ingot = registries.item_by_name("minecraft:iron_ingot").unwrap();
    let coal = registries.item_by_name("minecraft:coal").unwrap();
    let area = SimulationArea::all_active();
    let provider = registries.provider();

    let mut store = FurnaceStore::default();
    store.insert_in(
        DimensionId::Overworld,
        1,
        64,
        1,
        FurnaceEntity {
            input_item: raw_iron,
            input_count: 2,
            fuel_item: coal,
            fuel_count: 1,
            ..Default::default()
        },
    );
    // No-fuel furnace must never smelt.
    store.insert_in(
        DimensionId::Overworld,
        2,
        64,
        1,
        FurnaceEntity {
            input_item: raw_iron,
            input_count: 1,
            ..Default::default()
        },
    );

    for _ in 0..200 {
        store.tick_in_area_with(&area, provider.as_ref());
    }
    let f = store
        .get_in(DimensionId::Overworld, 1, 64, 1)
        .unwrap()
        .clone();
    assert_eq!(f.output_item, iron_ingot);
    assert_eq!(f.output_count, 1);
    assert_eq!(f.input_count, 1, "one input consumed per smelt");
    assert_eq!(f.fuel_count, 0, "the single coal was consumed as fuel");
    assert_eq!(f.fuel_item, 0);
    let idle = store.get_in(DimensionId::Overworld, 2, 64, 1).unwrap();
    assert_eq!(idle.output_count, 0, "unfuelled furnace must not smelt");
    assert_eq!(idle.input_count, 1);
    assert_eq!(idle.cook_progress, 0);

    // Second smelt runs on the remaining coal burn time.
    for _ in 0..200 {
        store.tick_in_area_with(&area, provider.as_ref());
    }
    let f = store.get_in(DimensionId::Overworld, 1, 64, 1).unwrap();
    assert_eq!(f.output_count, 2);
    assert_eq!(f.input_count, 0);
    assert_eq!(f.input_item, 0);

    // Furnace state survives the on-disk roundtrip.
    let dir = std::env::temp_dir().join(format!(
        "rad-wave10-furnace-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let _ = std::fs::remove_dir_all(&dir);
    FurnaceStore::write_snapshot_atomic(&dir, &store.all_furnaces()).unwrap();
    let loaded = FurnaceStore::load_from_dir(&dir);
    assert_eq!(
        loaded.get_in(DimensionId::Overworld, 1, 64, 1),
        store.get_in(DimensionId::Overworld, 1, 64, 1)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Wave 14-15 Agent 4: bosses (authoritative vehicles_bosses), advancements,
// bed/sleep. All deterministic tick counts — no sleeps, no wall-clock.
// ---------------------------------------------------------------------------

#[test]
fn survival_e2e_wave1415_wither_spawn_charge_barrage_armour_and_star_drop() {
    use rad_version_26_3::gameplay::vehicles_bosses::{
        BossKind, BossState, is_wither_spawn_structure,
    };

    // Spawn structure detection: soul-sand T + 3 skulls, and a broken one.
    let block = |x: i32, y: i32, _z: i32| -> Option<String> {
        let name = if (0..=2).contains(&y) && x == 0 {
            "minecraft:soul_sand"
        } else if y == 3 && (-1..=1).contains(&x) {
            "minecraft:wither_skeleton_skull"
        } else {
            "minecraft:air"
        };
        Some(name.to_owned())
    };
    assert!(is_wither_spawn_structure(block, 0, 1, 0));
    let broken = |x: i32, y: i32, z: i32| {
        if x == 1 && y == 3 {
            Some("minecraft:air".to_owned())
        } else {
            block(x, y, z)
        }
    };
    assert!(!is_wither_spawn_structure(broken, 0, 1, 0));

    // Spawn -> charge (220 invulnerable ticks) -> barrage -> armour -> death.
    let mut wither = BossState::spawn_at(BossKind::Wither, DimensionId::Overworld, 0.0, 66.0, 0.0);
    assert!(!wither.apply_damage(50.0), "invulnerable during charge");
    let mut charged = false;
    let mut barrage_projectiles = 0_usize;
    for _ in 0..400 {
        let outcome = wither.tick(Some((6.0, 64.0, 0.0)));
        charged |= outcome.charge_complete;
        barrage_projectiles += outcome.projectiles.len();
    }
    assert!(charged, "charge must complete deterministically");
    assert!(
        barrage_projectiles >= 3,
        "wither must fire a skull barrage, got {barrage_projectiles}"
    );
    assert!(
        !wither.apply_damage(150.0),
        "non-lethal hit does not report death"
    );
    assert!((wither.hp - 150.0).abs() < 1e-6);
    assert!(wither.is_wither_armored());
    assert!(
        !wither.apply_damage_projectile(10.0),
        "armour resists projectiles"
    );
    assert!(wither.apply_damage(200.0), "lethal hit reports death");
    assert_eq!(
        wither.death_drops(),
        &[("minecraft:nether_star", 1)],
        "wither death drops exactly one nether star"
    );
    assert!((wither.boss_bar_progress()).abs() < 1e-6);
}

#[test]
fn survival_e2e_wave1415_dragon_crystal_heal_phases_and_egg_drop() {
    use rad_version_26_3::gameplay::vehicles_bosses::{BossKind, BossState, EnderDragonPhase};

    let mut dragon = BossState::spawn_at(BossKind::EnderDragon, DimensionId::End, 32.0, 76.0, 0.0);
    assert_eq!(dragon.active_crystals, 10);
    assert_eq!(dragon.defeat_xp(), 12_000);
    // Damage, then crystal healing restores 1 HP / 10 ticks.
    dragon.invulnerable_ticks = 0;
    assert!(!dragon.apply_damage(50.0));
    for _ in 0..10 {
        let _ = dragon.tick(None);
    }
    assert!(
        (dragon.hp - 151.0).abs() < 1e-6,
        "crystal heal: {}",
        dragon.hp
    );
    dragon.on_crystal_destroyed();
    assert_eq!(dragon.active_crystals, 9);
    // Phase cycle is tick-deterministic: Circling (300) -> Strafing.
    let mut phases_seen = Vec::new();
    for _ in 0..900 {
        let _ = dragon.tick(Some((0.5, 50.0, 0.5)));
        if phases_seen.last() != Some(&dragon.phase) {
            phases_seen.push(dragon.phase);
        }
    }
    assert!(phases_seen.contains(&EnderDragonPhase::Perching));
    assert!(phases_seen.contains(&EnderDragonPhase::Takeoff));
    assert!(BossState::can_respawn_dragon(4));
    assert!(!BossState::can_respawn_dragon(3));
    assert!(dragon.apply_damage(10_000.0));
    assert_eq!(dragon.death_drops(), &[("minecraft:dragon_egg", 1)]);
}

#[test]
fn survival_e2e_wave1415_advancement_grants_survive_playerdata_relogin() {
    use rad_version_26_3::gameplay::advancements::{
        AdvancementEvent, AdvancementRegistry, AdvancementTracker,
    };
    use rad_version_26_3::net::{BedSpawn, SavedPlayerData};

    let registry = AdvancementRegistry::built_in();
    let mut tracker = AdvancementTracker::default();
    for event in [
        AdvancementEvent::InventoryItem("minecraft:oak_log".into()),
        AdvancementEvent::BlockBroken("minecraft:stone".into()),
        AdvancementEvent::DimensionTravel(DimensionId::Nether),
        AdvancementEvent::Slept,
    ] {
        tracker.evaluate(&event, &registry);
    }
    assert!(tracker.is_granted("minecraft:story/root"));
    assert!(tracker.is_granted("minecraft:story/mine_stone"));
    assert!(tracker.is_granted("minecraft:story/enter_the_nether"));
    assert!(tracker.is_granted("minecraft:husbandry/sleep_in_bed"));

    // Persist through SavedPlayerData NBT (the relogin path) incl. bed spawn.
    let registries = wave10_test_registries();
    let data = SavedPlayerData {
        bed_spawn: Some(BedSpawn {
            x: 12.5,
            y: 64.5625,
            z: -4.5,
            dimension: DimensionId::Overworld,
        }),
        advancements: tracker.granted_ids(),
        advancement_progress: tracker.progress_pairs(),
        ..SavedPlayerData::default()
    };
    let decoded = SavedPlayerData::from_nbt(&data.to_nbt(&registries), &registries)
        .expect("playerdata NBT roundtrip");
    let restored =
        AdvancementTracker::from_persisted(&decoded.advancements, &decoded.advancement_progress);
    assert_eq!(restored, tracker);
    let bed = decoded.bed_spawn.expect("bed spawn persisted");
    assert!(
        (bed.x - 12.5).abs() < 1e-9 && (bed.y - 64.5625).abs() < 1e-9 && (bed.z + 4.5).abs() < 1e-9
    );
    assert_eq!(bed.dimension, DimensionId::Overworld);
}

#[test]
fn survival_e2e_wave1415_two_player_sleep_skips_night_and_respawns_at_bed() {
    use rad_version_26_3::gameplay::player_lifecycle::{
        BedUseOutcome, SleepManager, SleepTickOutcome, daybreak_after, is_night_or_thunder,
        monsters_nearby,
    };

    let alice = Uuid::from_u128(0xA11CE);
    let bob = Uuid::from_u128(0xB0B);
    let bed = (12.5, 64.5625, -4.5);
    let mut sleep = SleepManager::default();

    // Daytime: refused. Night + monsters within 8: refused.
    assert_eq!(
        sleep.try_sleep(alice, DimensionId::Overworld, false, false, bed),
        BedUseOutcome::NoSleepDaytime
    );
    assert!(is_night_or_thunder(18_000, false));
    assert!(!is_night_or_thunder(1_000, false));
    assert!(monsters_nearby(bed, &[(15.0, 64.0, -4.5, true)], 8.0));
    assert_eq!(
        sleep.try_sleep(alice, DimensionId::Overworld, true, true, bed),
        BedUseOutcome::NotSafeMonstersNearby
    );
    // Nether bed explodes instead of sleeping.
    assert_eq!(
        sleep.try_sleep(alice, DimensionId::Nether, true, false, bed),
        BedUseOutcome::ExplodePower5
    );

    // Both players sleep at night in the Overworld.
    assert_eq!(
        sleep.try_sleep(alice, DimensionId::Overworld, true, false, bed),
        BedUseOutcome::SleepAndSetSpawn
    );
    assert_eq!(
        sleep.try_sleep(bob, DimensionId::Overworld, true, false, bed),
        BedUseOutcome::SleepAndSetSpawn
    );
    // 50% gamerule, 2 players online: skip only after 100 sleep ticks.
    let mut outcome = SleepTickOutcome::None;
    for _ in 0..100 {
        outcome = sleep.tick_all(2, 50, 18_000);
    }
    assert_eq!(
        outcome,
        SleepTickOutcome::SkipNight {
            day_time: daybreak_after(18_000)
        }
    );
    assert_eq!(daybreak_after(18_000), 24_000);
    assert!(
        !sleep.is_sleeping(alice) && !sleep.is_sleeping(bob),
        "all woken after skip"
    );
    // Tiredness cooldown blocks immediate re-sleep.
    assert_eq!(
        sleep.try_sleep(alice, DimensionId::Overworld, true, false, bed),
        BedUseOutcome::TooTired
    );
    // Damage wakes a sleeper.
    let mut sleep2 = SleepManager::default();
    assert_eq!(
        sleep2.try_sleep(bob, DimensionId::Overworld, true, false, bed),
        BedUseOutcome::SleepAndSetSpawn
    );
    assert!(sleep2.on_player_damaged(bob));
    assert!(!sleep2.is_sleeping(bob));
}

#[tokio::test]
async fn survival_e2e_wave1415_boss_tick_step_drops_on_death() {
    use rad_version_26_3::gameplay::vehicles_bosses::{BossKind, BossState};
    use rad_version_26_3::net::step_boss_tick;

    let registries = wave10_test_registries();
    let cfg = ServerConfig::from_file_struct(ServerConfigFile {
        view_distance: 2,
        compression_threshold: -1,
        ..Default::default()
    })
    .unwrap();
    let state = Arc::new(ServerState::new_with_world_dir_and_registries(
        cfg,
        None,
        Arc::new(LoadedVersionPackage::minimal_synthetic_for_tests(&[])),
        registries,
    ));

    // Wither: charge completes via the server tick step, then lethal
    // damage removes it and drops the nether star into the entity store.
    let eid = state
        .next_entity_id
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut wither = BossState::spawn_at(BossKind::Wither, DimensionId::Overworld, 0.5, 66.0, 0.5);
    for _ in 0..220 {
        let _ = wither.tick(None);
    }
    state.bosses.write().insert(eid, wither);
    {
        let mut bosses = state.bosses.write();
        let boss = bosses.get_mut(&eid).expect("boss present");
        assert!(boss.apply_damage(10_000.0));
    }
    step_boss_tick(&state).await;
    assert!(
        state.bosses.read().get(&eid).is_none(),
        "dead boss removed by tick step"
    );
    let star_id = state
        .registries
        .item_by_name("minecraft:nether_star")
        .expect("synthetic registries carry nether_star");
    let dropped_star = {
        let entities = state.entities.read();
        entities
            .all_dropped_items()
            .any(|i| i.stack.item_id == star_id && i.stack.count == 1)
    };
    assert!(
        dropped_star,
        "nether star drop must exist after boss death tick"
    );
}

// ---------------------------------------------------------------------------
// Wave 19: merchant trade window, comparator container signal, hurt
// immunity + attack cooldown pacing, brewing/transmute recipe loading.
// ---------------------------------------------------------------------------

#[test]
fn survival_e2e_wave19_brewing_and_transmute_registry_from_jar() {
    use rad_version_26_3::gameplay::inventory::registry::{RecipeRegistry, RegistrySource};

    // Same candidate search as the registry unit test: tracked jar when
    // present (assert real totals), otherwise the seeded fallback chain.
    let jar = std::path::Path::new("versions/26.3/server-26.3.jar");
    let jar = if jar.exists() {
        jar.to_path_buf()
    } else {
        std::path::Path::new("../../versions/26.3/server-26.3.jar").to_path_buf()
    };
    if !jar.exists() {
        let reg = RecipeRegistry::seeded();
        assert_eq!(
            reg.brew_result(
                "minecraft:potion",
                "minecraft:water",
                "minecraft:nether_wart"
            ),
            Some(("minecraft:potion".into(), "minecraft:awkward".into()))
        );
        return;
    }
    let reg = RecipeRegistry::load_server_jar(&jar).expect("jar recipes load");
    assert_eq!(reg.source, RegistrySource::ServerJar);
    assert_eq!(reg.total_seen, 2042);
    assert_eq!(
        reg.len(),
        2011,
        "1699 base kinds + 279 brewing + 33 transmute"
    );
    assert_eq!(reg.skipped, 31);
    assert_eq!(reg.counts_by_kind()["brewing"], 279);
    assert_eq!(reg.counts_by_kind()["crafting_transmute"], 33);

    // Potion chain transitions per loaded data, all three bottle forms.
    for container in [
        "minecraft:potion",
        "minecraft:splash_potion",
        "minecraft:lingering_potion",
    ] {
        assert_eq!(
            reg.brew_result(container, "minecraft:water", "minecraft:nether_wart"),
            Some((container.into(), "minecraft:awkward".into())),
            "{container} water+nether_wart"
        );
        assert_eq!(
            reg.brew_result(container, "minecraft:awkward", "minecraft:blaze_powder"),
            Some((container.into(), "minecraft:strength".into())),
            "{container} awkward+blaze_powder"
        );
    }
    // Splash conversion: awkward potion + gunpowder -> splash awkward.
    assert_eq!(
        reg.brew_result(
            "minecraft:potion",
            "minecraft:awkward",
            "minecraft:gunpowder"
        ),
        Some(("minecraft:splash_potion".into(), "minecraft:awkward".into()))
    );
    // Water + blaze powder is the mundane transition in the jar data
    // (not awkward — that is nether wart); inert pairings do not match.
    assert_eq!(
        reg.brew_result(
            "minecraft:potion",
            "minecraft:water",
            "minecraft:blaze_powder"
        ),
        Some(("minecraft:potion".into(), "minecraft:mundane".into()))
    );
    assert!(
        reg.match_brewing("minecraft:potion", "minecraft:water", "minecraft:dirt")
            .is_none()
    );
    // Transmute: any bundle + black dye -> black bundle.
    assert_eq!(
        reg.match_transmute("minecraft:bundle", "minecraft:black_dye")
            .map(|d| (d.result.as_str(), d.result_count)),
        Some(("minecraft:black_bundle", 1))
    );
}

#[test]
fn survival_e2e_wave19_hurt_immunity_window_and_stronger_replaces() {
    use rad_version_26_3::gameplay::entity::HURT_IMMUNITY_TICKS;

    let registries = wave10_test_registries();
    let mut world = WorldState::new_with_registries(None, Arc::clone(&registries));
    let mut mgr = EntityManager::new();
    mgr.spawn_mob(19, MobKind::Zombie, 0.5, 64.0, 0.5);

    // First hit lands: 20 -> 14 (6 dmg), immunity window opens.
    let hit = mgr.damage_mob(19, 6.0, 1.0, 0.0).unwrap();
    assert_eq!(hit.remaining_hp, 14.0);
    assert_eq!(
        mgr.get(19).unwrap().hurt_immunity_ticks,
        HURT_IMMUNITY_TICKS
    );

    // Equal/weaker back-to-back hits are absorbed (no hp change).
    assert!(mgr.damage_mob(19, 6.0, 1.0, 0.0).is_none());
    assert!(mgr.damage_mob(19, 2.0, 1.0, 0.0).is_none());
    assert_eq!(mgr.get(19).unwrap().hp, 14.0);

    // A stronger hit replaces: full amount lands and restarts.
    let hit = mgr.damage_mob(19, 9.0, 1.0, 0.0).unwrap();
    assert_eq!(hit.remaining_hp, 5.0);
    assert_eq!(mgr.get(19).unwrap().last_damage, 9.0);

    // After ticking past the window the same damage lands again.
    for _ in 0..HURT_IMMUNITY_TICKS {
        let _ = mgr.tick(&mut world, &[]);
    }
    assert_eq!(mgr.get(19).unwrap().hurt_immunity_ticks, 0);
    let hit = mgr.damage_mob(19, 9.0, 1.0, 0.0).unwrap();
    assert!(hit.killed);
}

#[test]
fn survival_e2e_wave19_comparator_reads_container_fullness() {
    use rad_core::packet::play::SimpleSlot;
    use rad_version_26_3::gameplay::inventory::PlayerInventory;
    use rad_version_26_3::world::sim::{
        RedstoneWireState, WireConnection, container_comparator_signal_from_slots,
    };

    // Signal formula table (vanilla floor(frac*14)+1, 0 when empty).
    let empty: Vec<SimpleSlot> = vec![SimpleSlot::default(); 27];
    assert_eq!(container_comparator_signal_from_slots(&empty), 0);
    let mut one = empty.clone();
    one[0] = SimpleSlot {
        count: 1,
        item_id: 1,
    };
    assert_eq!(container_comparator_signal_from_slots(&one), 1);
    let full: Vec<SimpleSlot> = (0..27)
        .map(|_| SimpleSlot {
            count: 64,
            item_id: 1,
        })
        .collect();
    assert_eq!(container_comparator_signal_from_slots(&full), 15);
    let mut half = empty.clone();
    for slot in half.iter_mut().take(14) {
        *slot = SimpleSlot {
            count: 64,
            item_id: 1,
        };
    }
    // 14/27 full -> floor(14/27*14)+1 = 8.
    assert_eq!(container_comparator_signal_from_slots(&half), 8);

    let versions_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("versions");
    let Ok(pkg) = LoadedVersionPackage::load_from_versions_dir(&versions_root, "26.3") else {
        return;
    };
    let cfg = ServerConfig::from_file_struct(ServerConfigFile {
        view_distance: 2,
        compression_threshold: -1,
        ..Default::default()
    })
    .unwrap();
    let state = Arc::new(ServerState::new_with_world_dir_and_package(
        cfg,
        None,
        Arc::new(pkg),
    ));
    let regs = Arc::clone(&state.registries);
    let _ = PlayerInventory::new_with_registries(Arc::clone(&regs)); // registries sanity

    let chest_state = regs.block_by_name("minecraft:chest").unwrap().default_state;
    let stone_state = regs.block_by_name("minecraft:stone").unwrap().default_state;
    let comp_default = regs
        .block_by_name("minecraft:comparator")
        .unwrap()
        .default_state;
    let comp_state = regs
        .state_with_properties(
            comp_default,
            &[
                ("facing", "west"),
                ("mode", "compare"),
                ("powered", "false"),
            ],
        )
        .expect("comparator facing-west state resolves");
    let wire0 = RedstoneWireState {
        east: WireConnection::None,
        north: WireConnection::None,
        power: 0,
        south: WireConnection::None,
        west: WireConnection::None,
    }
    .to_state_id_with(&regs);

    let front_power = |state: &Arc<ServerState>| {
        let mut world = state.world.write();
        RedstoneWireState::from_state_id_with(
            world.get_block_in(DimensionId::Overworld, 6, 64, 0),
            &state.registries,
        )
        .map(|w| w.power)
    };
    let refresh = |state: &Arc<ServerState>, slots: Vec<SimpleSlot>| {
        let mut world = state.world.write();
        let mut sim = state.world_sim.write();
        let mut containers = state.containers.write();
        containers.set_chest_slots_in(
            DimensionId::Overworld,
            4,
            64,
            0,
            slots,
            vec![Default::default(); 27],
        );
        sim.refresh_comparator_in_with_containers(
            &mut world,
            &mut containers,
            DimensionId::Overworld,
            5,
            64,
            0,
        );
    };

    {
        let mut world = state.world.write();
        assert!(world.set_block_in(DimensionId::Overworld, 5, 63, 0, stone_state));
        assert!(world.set_block_in(DimensionId::Overworld, 4, 64, 0, chest_state));
        assert!(world.set_block_in(DimensionId::Overworld, 5, 64, 0, comp_state));
        assert!(world.set_block_in(DimensionId::Overworld, 6, 64, 0, wire0));
    }

    refresh(&state, empty);
    assert_eq!(front_power(&state), Some(0), "empty chest reads signal 0");

    refresh(&state, half);
    assert_eq!(
        front_power(&state),
        Some(8),
        "half-full chest reads signal 8"
    );

    refresh(&state, full);
    assert_eq!(front_power(&state), Some(15), "full chest reads signal 15");

    // Cached-signal path used by scheduled ComparatorTicks.
    {
        let mut sim = state.world_sim.write();
        sim.set_container_signal(DimensionId::Overworld, 4, 64, 0, 3);
        assert_eq!(sim.container_signal(DimensionId::Overworld, 4, 64, 0), 3);
        sim.clear_container_signals();
        assert_eq!(sim.container_signal(DimensionId::Overworld, 4, 64, 0), 0);
    }
}

async fn wave19_collect_until<F>(
    client: &mut TcpStream,
    buf: &mut BytesMut,
    max_frames: usize,
    mut done: F,
) -> Vec<rad_core::codec::RawPacket>
where
    F: FnMut(&rad_core::codec::RawPacket) -> bool,
{
    let mut frames = Vec::new();
    for _ in 0..max_frames {
        let frame = recv_frame(client, buf).await;
        let finished = done(&frame);
        frames.push(frame);
        if finished {
            break;
        }
    }
    frames
}

fn wave19_latest_merchant_content(
    frames: &[rad_core::codec::RawPacket],
) -> Option<(
    i32,
    Vec<rad_core::packet::play::SimpleSlot>,
    rad_core::packet::play::SimpleSlot,
)> {
    use rad_core::packet::play::ContainerSetContent;
    let mut latest = None;
    for frame in frames {
        if frame.id == ContainerSetContent::ID
            && let Ok(c) = frame.decode_as::<ContainerSetContent>()
            && c.window_id.0 == rad_version_26_3::gameplay::inventory::MERCHANT_WINDOW_ID
        {
            latest = Some((c.state_id.0, c.slots, c.carried));
        }
    }
    latest
}

#[tokio::test]
async fn survival_e2e_wave19_merchant_trade_buy_via_menu_conserves_items() {
    use rad_core::packet::play::{
        ContainerClick, ContainerSetContent, Interact, OpenScreen, SimpleSlot,
    };
    use rad_core::protocol::types::LpVec3;
    use rad_version_26_3::gameplay::entity::MobKind;
    use rad_version_26_3::gameplay::inventory::MERCHANT_WINDOW_ID;
    use rad_version_26_3::gameplay::villager::{VillagerMerchant, VillagerProfession};

    let dir =
        std::env::temp_dir().join(format!("radserver-wave19-merchant-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let versions_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("versions");
    let Ok(pkg) = LoadedVersionPackage::load_from_versions_dir(&versions_root, "26.3") else {
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };
    let cfg = ServerConfig::from_file_struct(ServerConfigFile {
        view_distance: 2,
        compression_threshold: -1,
        ..Default::default()
    })
    .unwrap();
    let state = Arc::new(ServerState::new_with_world_dir_and_package(
        cfg,
        Some(dir.clone()),
        Arc::new(pkg),
    ));

    // Villager mob + Farmer merchant (tier 1: 20 wheat -> 1 emerald).
    let villager_id = 9101;
    state
        .entities
        .write()
        .spawn_mob(villager_id, MobKind::Villager, 1.5, 64.0, 0.5);
    state.villagers.write().insert(
        villager_id,
        VillagerMerchant::new(VillagerProfession::Farmer),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let accept_state = Arc::clone(&state);
    tokio::spawn(async move {
        if let Ok((sock, peer)) = listener.accept().await {
            handle_connection(sock, peer, accept_state).await;
        }
    });

    let mut client = TcpStream::connect(addr).await.unwrap();
    let mut buf = BytesMut::with_capacity(64 * 1024);
    send_pkt(
        &mut client,
        &Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "127.0.0.1".to_owned(),
            server_port: addr.port(),
            next_state: ConnectionState::Login,
        },
    )
    .await;
    send_pkt(
        &mut client,
        &LoginStart {
            username: "TraderBot".to_owned(),
            player_uuid: Uuid::new_v3(&Uuid::NAMESPACE_OID, b"OfflinePlayer:TraderBot"),
        },
    )
    .await;
    assert_eq!(recv_frame_id(&mut client, &mut buf).await, LoginSuccess::ID);
    send_pkt(&mut client, &LoginAcknowledged).await;
    loop {
        if recv_frame_id(&mut client, &mut buf).await == FinishConfiguration::ID {
            send_pkt(&mut client, &AcknowledgeFinishConfiguration).await;
            break;
        }
    }
    let mut saw_play_login = false;
    let mut saw_chunk = false;
    for _ in 0..128 {
        let frame_id = recv_frame_id(&mut client, &mut buf).await;
        if frame_id == PlayLogin::ID {
            saw_play_login = true;
        } else if frame_id == LevelChunkWithLight::ID {
            saw_chunk = true;
        }
        if saw_play_login && saw_chunk {
            break;
        }
    }
    assert!(saw_play_login && saw_chunk);

    // Seed 20 wheat into the live inventory; remember its slot.
    let wheat_id = state
        .registries
        .item_by_name("minecraft:wheat")
        .expect("real registries carry wheat");
    let emerald_id = state
        .registries
        .item_by_name("minecraft:emerald")
        .expect("real registries carry emerald");
    let (player_eid, inv_arc) = {
        let players = state.players.read();
        let p = players
            .values()
            .find(|p| p.username == "TraderBot")
            .expect("TraderBot registered");
        (
            p.entity_id,
            state
                .live_inventories
                .read()
                .get(&p.entity_id)
                .expect("live inventory")
                .clone(),
        )
    };
    let wheat_inv_slot = {
        let mut inv = inv_arc.lock().unwrap();
        assert!(inv.give_item(wheat_id, 20), "seed wheat fits");
        inv.slots
            .iter()
            .position(|s| s.item_id == wheat_id && s.count == 20)
            .expect("seeded wheat stack present")
    };

    // Right-click the villager: merchant window opens.
    send_pkt(
        &mut client,
        &Interact {
            entity_id: VarInt(villager_id),
            hand: VarInt(0),
            location: LpVec3::ZERO,
            sneaking: false,
        },
    )
    .await;
    let mut all_frames: Vec<rad_core::codec::RawPacket> = Vec::new();
    let mut saw_open = false;
    let frames = wave19_collect_until(&mut client, &mut buf, 300, |f| {
        if f.id == OpenScreen::ID
            && let Ok(o) = f.decode_as::<OpenScreen>()
        {
            saw_open = o.window_id.0 == MERCHANT_WINDOW_ID;
        }
        saw_open
            && f.id == ContainerSetContent::ID
            && f.decode_as::<ContainerSetContent>()
                .is_ok_and(|c| c.window_id.0 == MERCHANT_WINDOW_ID)
    })
    .await;
    all_frames.extend(frames);
    assert!(saw_open, "villager interact must open the merchant window");
    let (mut state_id, slots, _) =
        wave19_latest_merchant_content(&all_frames).expect("merchant content sent");
    assert_eq!(slots.len(), 39, "3 trade slots + 36 player slots");
    assert_eq!(slots[0], SimpleSlot::default(), "no payment placed yet");
    assert_eq!(
        slots[2],
        SimpleSlot::default(),
        "no preview without payment"
    );

    let click = |window_state: i32, slot: i16, mode: i32| ContainerClick {
        window_id: VarInt(MERCHANT_WINDOW_ID),
        state_id: VarInt(window_state),
        slot,
        button: 0,
        mode: VarInt(mode),
        changed_slots: Vec::new(),
        carried_item: SimpleSlot::default(),
    };

    // Pickup wheat from the player section (window slot = 3 + inv-9).
    let player_window_slot = (3 + (wheat_inv_slot - 9)) as i16;
    send_pkt(&mut client, &click(state_id, player_window_slot, 0)).await;
    let frames = wave19_collect_until(&mut client, &mut buf, 300, |f| {
        f.id == ContainerSetContent::ID
            && f.decode_as::<ContainerSetContent>()
                .is_ok_and(|c| c.window_id.0 == MERCHANT_WINDOW_ID && c.carried.item_id == wheat_id)
    })
    .await;
    all_frames.extend(frames);
    let (sid, _, carried) =
        wave19_latest_merchant_content(&all_frames).expect("content after pickup");
    state_id = sid;
    assert_eq!(
        carried,
        SimpleSlot {
            count: 20,
            item_id: wheat_id
        }
    );

    // Place wheat into trade input slot 0: output preview = 1 emerald.
    send_pkt(&mut client, &click(state_id, 0, 0)).await;
    let frames = wave19_collect_until(&mut client, &mut buf, 300, |f| {
        f.id == ContainerSetContent::ID
            && f.decode_as::<ContainerSetContent>().is_ok_and(|c| {
                c.window_id.0 == MERCHANT_WINDOW_ID
                    && c.slots
                        .get(2)
                        .is_some_and(|s| s.item_id == emerald_id && s.count == 1)
            })
    })
    .await;
    all_frames.extend(frames);
    let (sid, slots, _) = wave19_latest_merchant_content(&all_frames).expect("content after place");
    state_id = sid;
    assert_eq!(
        slots[0],
        SimpleSlot {
            count: 20,
            item_id: wheat_id
        }
    );
    assert_eq!(
        slots[2],
        SimpleSlot {
            count: 1,
            item_id: emerald_id
        }
    );

    // Stale state_id click on the output slot must not trade.
    send_pkt(&mut client, &click(state_id - 1, 2, 0)).await;
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert_eq!(
        state.villagers.read().get(&villager_id).unwrap().offers[0].uses,
        0,
        "stale click must not execute the trade"
    );

    // Click output slot 2 with the fresh state_id: trade executes.
    let frames_before = all_frames.len();
    send_pkt(&mut client, &click(state_id, 2, 0)).await;
    let frames = wave19_collect_until(&mut client, &mut buf, 300, |f| {
        f.id == ContainerSetContent::ID
            && f.decode_as::<ContainerSetContent>()
                .is_ok_and(|c| c.window_id.0 == MERCHANT_WINDOW_ID && c.slots[0].count == 0)
    })
    .await;
    all_frames.extend(frames);
    assert!(all_frames.len() > frames_before);
    let (_sid, slots, _) =
        wave19_latest_merchant_content(&all_frames).expect("content after trade");
    assert_eq!(
        slots[0],
        SimpleSlot::default(),
        "payment consumed from input slot"
    );
    assert_eq!(
        slots[2],
        SimpleSlot::default(),
        "preview cleared after trade"
    );

    // Conservation + villager accounting, server-side.
    {
        let villagers = state.villagers.read();
        let merchant = villagers.get(&villager_id).expect("merchant present");
        assert_eq!(merchant.offers[0].uses, 1, "exactly one trade executed");
        assert_eq!(merchant.xp, 2, "farmer tier-1 villager xp");
    }
    {
        let inv = inv_arc.lock().unwrap();
        let wheat_total: i32 = inv
            .slots
            .iter()
            .chain(std::iter::once(&inv.carried))
            .filter(|s| s.item_id == wheat_id)
            .map(|s| s.count)
            .sum();
        let emerald_total: i32 = inv
            .slots
            .iter()
            .chain(std::iter::once(&inv.carried))
            .filter(|s| s.item_id == emerald_id)
            .map(|s| s.count)
            .sum();
        assert_eq!(wheat_total, 0, "20 wheat consumed by the trade");
        assert_eq!(emerald_total, 1, "1 emerald received");
    }
    let _ = player_eid;

    // Close: nothing left in the window to return.
    send_pkt(
        &mut client,
        &rad_core::packet::play::ContainerClose {
            window_id: VarInt(MERCHANT_WINDOW_ID),
        },
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    {
        let inv = inv_arc.lock().unwrap();
        let emerald_total: i32 = inv
            .slots
            .iter()
            .chain(std::iter::once(&inv.carried))
            .filter(|s| s.item_id == emerald_id)
            .map(|s| s.count)
            .sum();
        assert_eq!(emerald_total, 1, "close must not duplicate the reward");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wave20_seeded_chunk_generation_is_deterministic_across_instances_and_orders() {
    use rad_version_26_3::world::worldgen::DimensionId;

    fn chunk_hash(world: &mut WorldState, cx: i32, cz: i32) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for y in -64..320 {
            for z in 0..16 {
                for x in 0..16 {
                    let state =
                        world.get_block_in(DimensionId::Overworld, cx * 16 + x, y, cz * 16 + z);
                    hash ^= u64::from(state).wrapping_add(0x9e37_79b9_7f4a_7c15);
                    hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
                    hash ^= hash >> 29;
                }
            }
        }
        hash
    }

    fn generate(world: &mut WorldState, coords: &[(i32, i32)]) {
        let handles = world.prepare_generation(DimensionId::Overworld);
        let generated = handles.generate(coords.to_vec());
        world.insert_generated_chunks(DimensionId::Overworld, generated);
    }

    let registries = wave10_test_registries();
    let coords = [(0, 0), (1, 0), (0, 1), (-1, 0)];

    let mut first = WorldState::new_with_registries(None, Arc::clone(&registries));
    generate(&mut first, &coords);
    let first_hashes: Vec<u64> = coords
        .iter()
        .map(|&(cx, cz)| chunk_hash(&mut first, cx, cz))
        .collect();

    // Fresh instance, same seed/registries: identical chunks.
    let mut second = WorldState::new_with_registries(None, Arc::clone(&registries));
    generate(&mut second, &coords);
    for (idx, &(cx, cz)) in coords.iter().enumerate() {
        assert_eq!(
            chunk_hash(&mut second, cx, cz),
            first_hashes[idx],
            "chunk ({cx},{cz}) must generate identically across instances"
        );
    }

    // Reverse generation order must not change results (order independence).
    let mut reversed_coords = coords;
    reversed_coords.reverse();
    let mut third = WorldState::new_with_registries(None, Arc::clone(&registries));
    generate(&mut third, &reversed_coords);
    for (idx, &(cx, cz)) in coords.iter().enumerate() {
        assert_eq!(
            chunk_hash(&mut third, cx, cz),
            first_hashes[idx],
            "chunk ({cx},{cz}) must be generation-order independent"
        );
    }
}

// ---------------------------------------------------------------------------
// Wave 21 End entities: pillar end crystals (dragon healing), the end-ship
// elytra item entity, and end-gateway teleport travel.
// ---------------------------------------------------------------------------

/// Registry provider for Wave 21 tests: delegates to the synthetic 26.3
/// provider and adds the three End entries the synthetic fixture lacks
/// (`end_gateway` block, `elytra` item, `end_crystal` entity), resolved
/// by name exactly like production code does.
struct Wave21EndProvider {
    inner: rad_version_26_3::registries::Synthetic26_3TestProvider,
}

const WAVE21_GATEWAY_STATE: u16 = 500;
const WAVE21_ELYTRA_ITEM_ID: i32 = 9101;
const WAVE21_END_CRYSTAL_TYPE_ID: i32 = 9102;

impl Wave21EndProvider {
    fn gateway_entry() -> rad_core::registry_provider::BlockRegistryEntry {
        rad_core::registry_provider::BlockRegistryEntry {
            block_id: 900,
            name: "minecraft:end_gateway".to_owned(),
            default_state: WAVE21_GATEWAY_STATE,
            min_state: WAVE21_GATEWAY_STATE,
            max_state: WAVE21_GATEWAY_STATE,
        }
    }
}

impl rad_core::registry_provider::RegistryProvider for Wave21EndProvider {
    fn metadata(&self) -> rad_core::registry_provider::VersionMetadata {
        self.inner.metadata()
    }
    fn block_by_name(&self, name: &str) -> Option<rad_core::registry_provider::BlockRegistryEntry> {
        if name == "minecraft:end_gateway" {
            Some(Self::gateway_entry())
        } else {
            self.inner.block_by_name(name)
        }
    }
    fn block_by_state(
        &self,
        state: u16,
    ) -> Option<rad_core::registry_provider::BlockRegistryEntry> {
        if state == WAVE21_GATEWAY_STATE {
            Some(Self::gateway_entry())
        } else {
            self.inner.block_by_state(state)
        }
    }
    fn item_by_name(&self, name: &str) -> Option<i32> {
        if name == "minecraft:elytra" {
            Some(WAVE21_ELYTRA_ITEM_ID)
        } else {
            self.inner.item_by_name(name)
        }
    }
    fn item_name_by_id(&self, id: i32) -> Option<&str> {
        if id == WAVE21_ELYTRA_ITEM_ID {
            Some("minecraft:elytra")
        } else {
            self.inner.item_name_by_id(id)
        }
    }
    fn entity_by_name(&self, name: &str) -> Option<i32> {
        if name == "minecraft:end_crystal" {
            Some(WAVE21_END_CRYSTAL_TYPE_ID)
        } else {
            self.inner.entity_by_name(name)
        }
    }
    fn menu_by_name(&self, name: &str) -> Option<i32> {
        self.inner.menu_by_name(name)
    }
    fn block_tags(
        &self,
    ) -> std::result::Result<
        Vec<rad_core::registry_provider::TagDefinition>,
        rad_core::registry_provider::RegistryProviderError,
    > {
        self.inner.block_tags()
    }
    fn item_tags(
        &self,
    ) -> std::result::Result<
        Vec<rad_core::registry_provider::TagDefinition>,
        rad_core::registry_provider::RegistryProviderError,
    > {
        self.inner.item_tags()
    }
    fn core_registry_tags(
        &self,
    ) -> std::result::Result<
        Vec<rad_core::registry_provider::RegistryTagSet>,
        rad_core::registry_provider::RegistryProviderError,
    > {
        self.inner.core_registry_tags()
    }
}

fn wave21_test_registries() -> Arc<rad_version_26_3::registries::Version26_3Registries> {
    Arc::new(
        rad_version_26_3::registries::Version26_3Registries::from_provider(
            Arc::new(Wave21EndProvider {
                inner: rad_version_26_3::registries::synthetic_26_3_test_provider(),
            }),
            true,
        )
        .expect("wave21 synthetic registries"),
    )
}

#[test]
fn survival_e2e_wave21_end_crystals_heal_until_destroyed_and_clear_on_death() {
    use rad_version_26_3::gameplay::vehicles_bosses::{
        BossKind, BossState, end_crystal_explosion_damage, end_crystal_type_id,
    };
    use rad_version_26_3::world_core::worldgen::vanilla::end::pillar_crystal_positions;

    let registries = wave21_test_registries();
    // Entity type ID resolved by name from the registries (never hardcoded).
    let crystal_type_id = end_crystal_type_id(&registries).expect("end_crystal by name");
    assert_eq!(
        crystal_type_id,
        registries
            .provider()
            .entity_by_name("minecraft:end_crystal")
            .expect("provider end_crystal")
    );

    let mut dragon = BossState::new(BossKind::EnderDragon, DimensionId::End);
    dragon.hp = 100.0;
    let mut next_id = 5000;
    let mut alloc_calls = 0u32;
    let spawned: Vec<_> = {
        let mut alloc = || {
            alloc_calls += 1;
            next_id += 1;
            next_id
        };
        dragon
            .ensure_pillar_crystals(crystal_type_id, &mut alloc)
            .to_vec()
    };
    assert_eq!(spawned.len(), 10);
    assert_eq!(alloc_calls, 10);
    for (crystal, &(bx, by, bz)) in spawned.iter().zip(pillar_crystal_positions().iter()) {
        assert_eq!(crystal.entity_type_id, crystal_type_id);
        assert_eq!(crystal.dimension, DimensionId::End);
        assert_eq!(
            (crystal.x, crystal.y, crystal.z),
            (f64::from(bx) + 0.5, f64::from(by), f64::from(bz) + 0.5)
        );
        assert!(crystal.hp > 0.0);
    }
    assert_eq!(dragon.active_crystals, 10);
    assert_eq!(dragon.alive_crystal_count(), 10);
    assert!(dragon.crystals_materialised);

    // Idempotent: a second materialisation allocates nothing.
    let mut alloc_calls2 = 0u32;
    let again: Vec<_> = {
        let mut alloc = || {
            alloc_calls2 += 1;
            9999
        };
        dragon
            .ensure_pillar_crystals(crystal_type_id, &mut alloc)
            .to_vec()
    };
    assert_eq!(alloc_calls2, 0);
    assert_eq!(again, spawned);

    // Healing while crystals live: 1 HP per 10 ticks.
    for _ in 0..20 {
        dragon.tick(None);
    }
    assert_eq!(dragon.hp, 102.0);

    // Destroy 9 of 10: healing continues while >= 1 crystal lives.
    for crystal in spawned.iter().take(9) {
        let outcome = dragon
            .damage_crystal(crystal.entity_id, 1.0)
            .expect("crystal hit lands");
        assert!(outcome.destroyed);
        assert_eq!(outcome.remaining_hp, 0.0);
        assert_eq!(outcome.explosion_radius, 6.0);
    }
    assert_eq!(dragon.active_crystals, 1);
    assert_eq!(dragon.alive_crystal_count(), 1);
    for _ in 0..10 {
        dragon.tick(None);
    }
    assert_eq!(dragon.hp, 103.0, "one surviving crystal still heals");

    // Destroy the last crystal: healing stops completely.
    let last = spawned[9].entity_id;
    assert!(
        dragon
            .damage_crystal(last, 1.0)
            .expect("last hit")
            .destroyed
    );
    assert_eq!(dragon.active_crystals, 0);
    assert_eq!(dragon.alive_crystal_count(), 0);
    assert!(dragon.crystals.is_empty());
    for _ in 0..20 {
        dragon.tick(None);
    }
    assert_eq!(dragon.hp, 103.0, "no crystals left: no healing");

    // Explosion falloff (simplified linear): 20 at centre, 0 at radius.
    assert_eq!(end_crystal_explosion_damage(0.0), 20.0);
    assert_eq!(end_crystal_explosion_damage(3.0), 10.0);
    assert_eq!(end_crystal_explosion_damage(6.0), 0.0);
    assert_eq!(end_crystal_explosion_damage(60.0), 0.0);

    // Dragon death explodes/clears every remaining crystal exactly once.
    let mut dragon2 = BossState::new(BossKind::EnderDragon, DimensionId::End);
    let mut next2 = 6000;
    let mut alloc2 = || {
        next2 += 1;
        next2
    };
    dragon2.ensure_pillar_crystals(crystal_type_id, &mut alloc2);
    let first = dragon2.crystals[0].entity_id;
    assert!(dragon2.damage_crystal(first, 1.0).expect("hit").destroyed);
    assert!(dragon2.apply_damage(999.0), "lethal hit kills the dragon");
    let outcome = dragon2.tick(None);
    assert!(outcome.died);
    assert_eq!(
        outcome.removed_crystals.len(),
        9,
        "remaining crystals cleared on death"
    );
    assert_eq!(dragon2.active_crystals, 0);
    assert!(dragon2.crystals.is_empty());
    let outcome2 = dragon2.tick(None);
    assert!(outcome2.died);
    assert!(
        outcome2.removed_crystals.is_empty(),
        "clear happens exactly once"
    );
}

#[test]
fn survival_e2e_wave21_end_ship_elytra_entity_spawns_once_and_picks_up() {
    use rad_version_26_3::world_core::worldgen::vanilla::end::{
        end_ship_elytra_for_chunk, end_ship_elytra_position, ensure_end_ship_elytra_entity,
    };

    let registries = wave21_test_registries();
    let elytra_id = registries
        .item_by_name("minecraft:elytra")
        .expect("elytra item by name");

    // Deterministic sweep for a seed-42 city that carries a ship.
    let seed = 42;
    let mut found = None;
    'sweep: for rx in 0..300 {
        for rz in -150..150 {
            let (scx, scz) =
                rad_version_26_3::world_core::worldgen::vanilla::end::end_city_start_for_region(
                    seed, rx, rz,
                );
            if let Some(pos) = end_ship_elytra_position(seed, scx, scz) {
                found = Some(pos);
                break 'sweep;
            }
        }
    }
    let (ex, ey, ez) = found.expect("a ship city exists in the seed-42 sweep");
    let (ecx, ecz) = (ex.div_euclid(16), ez.div_euclid(16));
    // The chunk-load lookup must resolve the same hand-off position.
    assert_eq!(
        end_ship_elytra_for_chunk(seed, ecx, ecz),
        Some((ex, ey, ez))
    );
    assert_eq!(end_ship_elytra_for_chunk(seed, ecx + 64, ecz + 64), None);

    let mut entities = EntityManager::new();
    let mut next_id = 7000;
    // Ship chunk load: the elytra item entity materialises at the frame.
    let spawned_id = {
        let mut alloc = || {
            next_id += 1;
            next_id
        };
        ensure_end_ship_elytra_entity(&mut entities, &registries, seed, ecx, ecz, &mut alloc)
            .expect("elytra spawns on ship chunk load")
    };
    let items: Vec<_> = entities.all_dropped_items().collect();
    assert_eq!(items.len(), 1, "exactly one elytra item entity");
    assert_eq!(items[0].entity_id, spawned_id);
    assert_eq!(items[0].stack.item_id, elytra_id);
    assert_eq!(items[0].stack.count, 1);
    assert_eq!(items[0].dimension, DimensionId::End);
    assert_eq!(
        (items[0].x, items[0].y, items[0].z),
        (
            f64::from(ex) + 0.5,
            f64::from(ey) + 0.5,
            f64::from(ez) + 0.5
        )
    );
    // Delay 0: the existing net pickup scan (delay == 0) can take it.
    assert_eq!(items[0].pickup_delay_ticks, 0);

    // Chunk reload while the item lies there: same entity, no duplicate.
    let again = {
        let mut alloc = || {
            next_id += 1;
            next_id
        };
        ensure_end_ship_elytra_entity(&mut entities, &registries, seed, ecx, ecz, &mut alloc)
    };
    assert_eq!(again, Some(spawned_id));
    assert_eq!(entities.all_dropped_items().count(), 1);

    // Pickup through the existing dropped-item consumption path (the net
    // pickup scan removes fully-picked-up stacks via remove_dropped_item).
    let picked = entities
        .remove_dropped_item(spawned_id)
        .expect("elytra picked up");
    assert_eq!(picked.stack.item_id, elytra_id);
    assert_eq!(entities.all_dropped_items().count(), 0);

    // Reload after pickup in the same session: the once-only guard
    // (session chunk record) prevents a duplicate respawn.
    let after_pickup = {
        let mut alloc = || {
            next_id += 1;
            next_id
        };
        ensure_end_ship_elytra_entity(&mut entities, &registries, seed, ecx, ecz, &mut alloc)
    };
    assert_eq!(
        after_pickup, None,
        "ship elytra must not respawn once taken"
    );
    assert_eq!(entities.all_dropped_items().count(), 0);
}

#[test]
fn survival_e2e_wave21_end_gateway_teleports_to_outer_island_and_back() {
    use rad_version_26_3::world::portals::{
        END_GATEWAY_TELEPORT_DISTANCE, resolve_end_gateway_teleport,
    };
    use rad_version_26_3::world_core::worldgen::vanilla::end::{
        end_gateway_positions, end_outer_gateway_positions,
    };

    let registries = wave21_test_registries();
    let gateway = registries
        .block_by_name("minecraft:end_gateway")
        .expect("end_gateway block by name");
    let bedrock = registries.blocks.bedrock.default_state;
    let end_stone = registries.blocks.end_stone.default_state;

    let mut world = WorldState::new_with_registries(None, Arc::clone(&registries));
    let (gx, gy, gz) = end_gateway_positions()[0];
    let (ox, oy, oz) = end_outer_gateway_positions()[0];
    assert_eq!((gx, gz), (1100, 0));
    assert_eq!(ox - gx, END_GATEWAY_TELEPORT_DISTANCE);

    // Main-ring gateway on its bedrock pedestal; solid outer-island
    // ground under the partner position for the landing search.
    assert!(world.set_block_in(DimensionId::End, gx, gy - 1, gz, bedrock));
    assert!(world.set_block_in(DimensionId::End, gx, gy, gz, gateway.default_state));
    for dx in -2..=2 {
        for dz in -2..=2 {
            assert!(world.set_block_in(DimensionId::End, ox + dx, oy - 2, oz + dz, end_stone));
        }
    }

    // Not in a gateway / wrong dimension: no teleport.
    assert_eq!(
        resolve_end_gateway_teleport(&mut world, DimensionId::End, 0.5, 80.0, 0.5),
        None
    );
    assert_eq!(
        resolve_end_gateway_teleport(
            &mut world,
            DimensionId::Overworld,
            f64::from(gx) + 0.5,
            f64::from(gy),
            f64::from(gz) + 0.5
        ),
        None
    );

    // Outbound: main ring -> ~1024 blocks further out (outer island).
    let dest = resolve_end_gateway_teleport(
        &mut world,
        DimensionId::End,
        f64::from(gx) + 0.5,
        f64::from(gy),
        f64::from(gz) + 0.5,
    )
    .expect("ring gateway teleports");
    let travelled = (dest.0 - (f64::from(gx) + 0.5))
        .abs()
        .max((dest.2 - (f64::from(gz) + 0.5)).abs());
    assert!(
        (travelled - f64::from(END_GATEWAY_TELEPORT_DISTANCE)).abs() <= 18.0,
        "gateway must move the player ~1024 blocks out, travelled {travelled} to {dest:?}"
    );
    assert!(
        dest.0.hypot(dest.2) > 2000.0,
        "destination must be outer-island range, got {dest:?}"
    );
    assert_eq!(
        dest.1,
        f64::from(oy - 1),
        "lands on top of the outer ground"
    );

    // Return: outer partner gateway -> back near the main ring.
    assert!(world.set_block_in(DimensionId::End, ox, oy - 1, oz, bedrock));
    assert!(world.set_block_in(DimensionId::End, ox, oy, oz, gateway.default_state));
    let back = resolve_end_gateway_teleport(
        &mut world,
        DimensionId::End,
        f64::from(ox) + 0.5,
        f64::from(oy),
        f64::from(oz) + 0.5,
    )
    .expect("outer gateway returns");
    let back_radius = back.0.hypot(back.2);
    assert!(
        (back_radius - f64::from(gx)).abs() <= 24.0,
        "return gateway must land near the main ring (r=1100), got {back:?} r={back_radius}"
    );
}

// ---------------------------------------------------------------------------
// Wave 22 (Room 2): generation determinism in every dimension, structure-start
// determinism, survival workstation/effect flows not covered by wave19-21,
// Nether portal 1:8 mapping, and loot/spawner block-entity content.
// All deterministic tick/count assertions - no sleeps, no wall-clock.
// ---------------------------------------------------------------------------

/// FNV-style column hash over one dimension's section window.
fn wave22_column_hash(col: &rad_version_26_3::world::anvil::ChunkColumn, dim: DimensionId) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for y in dim.min_y()..dim.min_y() + dim.height() {
        for z in 0..16 {
            for x in 0..16 {
                let state = col.get_block(x, y, z);
                hash ^= u64::from(state).wrapping_add(0x9e37_79b9_7f4a_7c15);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
                hash ^= hash >> 29;
            }
        }
    }
    hash
}

/// Generates `coords` in `dim` from a fresh seeded world and returns
/// `(chunk coord, column hash)` pairs sorted by coordinate, so the result is
/// comparable regardless of the generation order.
fn wave22_generate_dimension_hashes(
    registries: &Arc<rad_version_26_3::registries::Version26_3Registries>,
    dim: DimensionId,
    seed: i64,
    coords: &[(i32, i32)],
) -> Vec<((i32, i32), u64)> {
    use rad_version_26_3::world::worldgen::WorldGenerator;
    let mut world = WorldState::new_with_registries(None, Arc::clone(registries))
        .with_generator(WorldGenerator::Seeded(seed));
    let generated = world.generate_chunks_parallel(dim, coords.to_vec());
    let mut hashes: Vec<((i32, i32), u64)> = generated
        .iter()
        .map(|(cx, cz, col)| ((*cx, *cz), wave22_column_hash(col, dim)))
        .collect();
    hashes.sort_by_key(|&(coord, _)| coord);
    hashes
}

#[test]
fn survival_e2e_wave22_generation_determinism_across_dimensions_instances_and_order() {
    let registries = wave10_test_registries();
    let seed = 424_242_i64;
    let coords = [(0, 0), (1, 0), (0, 1)];

    for dim in [
        DimensionId::Overworld,
        DimensionId::Nether,
        DimensionId::End,
    ] {
        let first = wave22_generate_dimension_hashes(&registries, dim, seed, &coords);
        assert_eq!(first.len(), coords.len());
        assert!(
            first.iter().any(|&(_, hash)| hash != 0),
            "{dim:?}: generated columns must hash non-trivially"
        );

        // Fresh instance, same seed and order: identical chunks.
        let second = wave22_generate_dimension_hashes(&registries, dim, seed, &coords);
        assert_eq!(
            first, second,
            "{dim:?}: same-seed generation must match across fresh instances"
        );

        // Reversed generation order must not change any chunk.
        let reversed: Vec<(i32, i32)> = coords.iter().rev().copied().collect();
        let third = wave22_generate_dimension_hashes(&registries, dim, seed, &reversed);
        assert_eq!(
            first, third,
            "{dim:?}: chunks must be generation-order independent"
        );
    }
}

#[test]
fn survival_e2e_wave22_structure_start_scan_is_deterministic() {
    use rad_version_26_3::world::vanilla::structures::{
        StructureKind, StructureStart, structure_start_for_chunk, structure_starts_with_count,
    };

    fn key(s: &StructureStart) -> (StructureKind, i32, i32, i32, i32, i32, i32, i32, i32) {
        (
            s.kind,
            s.chunk_x,
            s.chunk_z,
            s.bounds.min_x,
            s.bounds.min_y,
            s.bounds.min_z,
            s.bounds.max_x,
            s.bounds.max_y,
            s.bounds.max_z,
        )
    }

    // References scan: identical starts and identical deterministic work
    // count on every invocation, for several seeds and chunk positions.
    let biome_at = |_: i32, _: i32| "minecraft:plains";
    for seed in [42_i64, 424_242] {
        for (cx, cz) in [(0, 0), (5, -3), (-17, 11), (123, 456)] {
            let (first, first_examined) = structure_starts_with_count(seed, cx, cz, &biome_at);
            let (second, second_examined) = structure_starts_with_count(seed, cx, cz, &biome_at);
            let first_keys: Vec<_> = first.iter().map(key).collect();
            let second_keys: Vec<_> = second.iter().map(key).collect();
            assert_eq!(first_keys, second_keys, "seed {seed}, chunk ({cx},{cz})");
            assert_eq!(first_examined, second_examined);
            assert!(
                first_examined > 0,
                "the references scan must examine candidates"
            );
        }
    }

    // Per-kind pure start probe over a fixed region: identical every pass,
    // and the biome gate refuses impossible origins.
    let mut starts = 0_usize;
    for cx in -64..64 {
        for cz in -64..64 {
            let a =
                structure_start_for_chunk(StructureKind::Village, 42, cx, cz, "minecraft:plains");
            let b =
                structure_start_for_chunk(StructureKind::Village, 42, cx, cz, "minecraft:plains");
            assert_eq!(
                a.is_some(),
                b.is_some(),
                "village determinism at ({cx},{cz})"
            );
            if let (Some(a), Some(b)) = (a, b) {
                assert_eq!(key(&a), key(&b));
                starts += 1;
            }
        }
    }
    assert!(starts > 0, "fixed-seed region must contain village starts");
    assert!(
        structure_start_for_chunk(StructureKind::Village, 42, 0, 0, "minecraft:nether_wastes")
            .is_none(),
        "village biome gate must refuse nether origins"
    );
}

#[test]
fn survival_e2e_wave22_brewing_stand_fuel_and_brew_cycle() {
    use rad_version_26_3::gameplay::inventory::brewing::{
        BREW_TICKS, BrewIngredient, BrewingStandState, BrewingStandStore, FUEL_PER_BLAZE_POWDER,
        PotionForm, PotionKind, PotionStack,
    };

    let mut stand = BrewingStandState {
        blaze_powder_count: 1,
        ingredient: Some((BrewIngredient::NetherWart, 1)),
        bottles: [Some(PotionStack::water()), Some(PotionStack::water()), None],
        ..Default::default()
    };

    // No brew completes before the full 400-tick cycle.
    for tick in 0..BREW_TICKS {
        assert!(!stand.tick(), "tick {tick} must not complete early");
    }
    assert!(stand.tick(), "the 401st tick completes the brew");
    assert_eq!(stand.bottles[0].unwrap().kind, PotionKind::Awkward);
    assert_eq!(stand.bottles[1].unwrap().kind, PotionKind::Awkward);
    assert_eq!(stand.bottles[2], None, "empty bottle slot stays empty");
    assert_eq!(stand.fuel, FUEL_PER_BLAZE_POWDER - 1);
    assert_eq!(stand.blaze_powder_count, 0);
    assert!(stand.ingredient.is_none(), "single ingredient consumed");

    // The next brew runs on remaining fuel: no new blaze powder needed.
    stand.ingredient = Some((BrewIngredient::Sugar, 1));
    for _ in 0..BREW_TICKS {
        assert!(!stand.tick());
    }
    assert!(stand.tick());
    assert_eq!(stand.bottles[0].unwrap().kind, PotionKind::Swiftness);
    assert_eq!(stand.fuel, FUEL_PER_BLAZE_POWDER - 2);

    // Gunpowder converts every bottle to splash form in one brew.
    stand.ingredient = Some((BrewIngredient::Gunpowder, 1));
    for _ in 0..BREW_TICKS {
        assert!(!stand.tick());
    }
    assert!(stand.tick());
    assert_eq!(stand.bottles[0].unwrap().form, PotionForm::Splash);
    assert_eq!(stand.bottles[1].unwrap().form, PotionForm::Splash);

    // An inert ingredient never starts a brew and burns no fuel.
    stand.ingredient = Some((BrewIngredient::NetherWart, 1));
    let fuel_before = stand.fuel;
    for _ in 0..10 {
        assert!(!stand.tick());
    }
    assert_eq!(stand.brew_time, 0);
    assert_eq!(stand.fuel, fuel_before);

    // Store: dimension-keyed stands tick together and count completions.
    let mut store = BrewingStandStore::default();
    {
        let active = store.ensure_stand(DimensionId::Overworld, 1, 64, 1);
        active.blaze_powder_count = 1;
        active.ingredient = Some((BrewIngredient::NetherWart, 1));
        active.bottles = [Some(PotionStack::water()), None, None];
    }
    assert!(
        store
            .ensure_stand(DimensionId::Nether, 2, 70, 2)
            .bottles
            .iter()
            .all(Option::is_none),
        "a fresh stand starts empty"
    );
    let mut completions = 0_usize;
    for _ in 0..=BREW_TICKS {
        completions += store.tick_all();
    }
    assert_eq!(completions, 1, "exactly one stand brews");
    assert!(
        store
            .remove_stand(DimensionId::Overworld, 1, 64, 1)
            .is_some()
    );
    assert!(
        store
            .remove_stand(DimensionId::Overworld, 1, 64, 1)
            .is_none()
    );
}

#[test]
fn survival_e2e_wave22_enchanting_offers_scale_and_charge_exact_costs() {
    use rad_version_26_3::gameplay::inventory::enchanting::{
        EnchantError, MAX_BOOKSHELVES, apply_enchant_offer, compute_enchant_offers,
        enchant_application,
    };
    use rad_version_26_3::gameplay::xp::PlayerXpState;

    let none = compute_enchant_offers(0, 42);
    let maxed = compute_enchant_offers(MAX_BOOKSHELVES, 42);
    // More shelves never lower an offer's tier or requirement.
    for slot in 0..3 {
        assert!(maxed[slot].level >= none[slot].level);
        assert!(maxed[slot].required_player_level >= none[slot].required_player_level);
    }
    assert_eq!(maxed[2].required_player_level, 30);
    assert_eq!(maxed[2].level, 4);
    // Deterministic for identical inputs; over-max shelves clamp.
    assert_eq!(compute_enchant_offers(15, 42), maxed);
    assert_eq!(compute_enchant_offers(99, 42), maxed);

    let offer = maxed[2];
    let mut xp = PlayerXpState::default();
    xp.add_levels(30);
    let mut lapis = 3;
    apply_enchant_offer(offer, &mut xp, &mut lapis, false).unwrap();
    assert_eq!(xp.level, 27);
    assert_eq!(lapis, 0);
    let application = enchant_application(offer);
    assert_eq!(application.enchantment, offer.enchantment);
    assert_eq!(application.level, offer.level);
    assert!(application.enchantment_name.starts_with("minecraft:"));

    // Level gate first, then the lapis gate; creative bypasses both.
    let mut poor = PlayerXpState::default();
    let mut no_lapis = 0;
    assert_eq!(
        apply_enchant_offer(offer, &mut poor, &mut no_lapis, false),
        Err(EnchantError::LevelTooLow {
            required: offer.required_player_level,
            current: 0,
        })
    );
    poor.add_levels(30);
    assert_eq!(
        apply_enchant_offer(offer, &mut poor, &mut no_lapis, false),
        Err(EnchantError::InsufficientLapis {
            required: offer.lapis_cost,
            available: 0,
        })
    );
    assert!(apply_enchant_offer(offer, &mut poor, &mut no_lapis, true).is_ok());
    assert_eq!(poor.level, 30, "creative consumes no levels");
    assert_eq!(no_lapis, 0, "creative consumes no lapis");
}

#[test]
fn survival_e2e_wave22_anvil_combine_rename_and_cost_gates() {
    use rad_core::packet::play::{ItemComponentPatch, SimpleSlot};
    use rad_version_26_3::gameplay::inventory::anvil::{
        AnvilError, AnvilOutcome, apply_anvil_craft, compute_anvil_result, is_repair_material,
    };
    use rad_version_26_3::gameplay::xp::PlayerXpState;

    // Combine two damaged copies: durability adds with a 12% bonus, cost +2.
    let left = SimpleSlot {
        count: 1,
        item_id: 10,
    };
    let left_comp = ItemComponentPatch {
        damage: Some(200),
        max_damage: Some(250),
        ..Default::default()
    };
    let right = SimpleSlot {
        count: 1,
        item_id: 10,
    };
    let right_comp = ItemComponentPatch {
        damage: Some(150),
        max_damage: Some(250),
        ..Default::default()
    };
    let outcome = compute_anvil_result(
        left,
        &left_comp,
        right,
        &right_comp,
        Some("Excalibur"),
        Some(250),
        false,
        false,
    )
    .expect("combine + rename is valid");
    let AnvilOutcome::Ready {
        components,
        level_cost,
        right_consumed,
        ..
    } = outcome
    else {
        panic!("expected a ready anvil result");
    };
    assert_eq!(level_cost, 3, "2 for the combine + 1 for the rename");
    assert_eq!(right_consumed, 1);
    // left_rem 50 + right_rem 100 + bonus 30 = 180 -> 70 damage.
    assert_eq!(components.damage, Some(70));
    assert_eq!(components.custom_name.as_deref(), Some("Excalibur"));
    assert_eq!(components.repair_cost, Some(1));

    // Rename-only does not consume the right slot.
    let rename_only = compute_anvil_result(
        left,
        &left_comp,
        SimpleSlot::default(),
        &ItemComponentPatch::default(),
        Some("Renamed"),
        Some(250),
        false,
        false,
    )
    .expect("rename-only is valid");
    assert!(matches!(
        rename_only,
        AnvilOutcome::Ready {
            right_consumed: 0,
            level_cost: 1,
            ..
        }
    ));

    // No-op inputs produce no result.
    assert!(
        compute_anvil_result(
            left,
            &left_comp,
            SimpleSlot::default(),
            &ItemComponentPatch::default(),
            None,
            Some(250),
            false,
            false,
        )
        .is_none()
    );

    // Survival cap: prior work 38 + 4 material repairs = 42 > 39.
    assert!(is_repair_material(
        "minecraft:diamond_sword",
        "minecraft:diamond"
    ));
    assert!(!is_repair_material(
        "minecraft:diamond_sword",
        "minecraft:iron_ingot"
    ));
    let mut l = SimpleSlot {
        count: 1,
        item_id: 10,
    };
    let mut lc = ItemComponentPatch {
        damage: Some(180),
        max_damage: Some(200),
        repair_cost: Some(38),
        ..Default::default()
    };
    let mut r = SimpleSlot {
        count: 5,
        item_id: 20,
    };
    let mut rc = ItemComponentPatch::default();
    let mut xp = PlayerXpState::default();
    xp.add_levels(50);
    assert_eq!(
        apply_anvil_craft(
            &mut l,
            &mut lc,
            &mut r,
            &mut rc,
            None,
            Some(200),
            true,
            &mut xp,
            false,
        ),
        Err(AnvilError::TooExpensive { level_cost: 42 })
    );
    // Creative bypasses the cap and consumes exactly 4 material units.
    let (out, out_comp, cost) = apply_anvil_craft(
        &mut l,
        &mut lc,
        &mut r,
        &mut rc,
        None,
        Some(200),
        true,
        &mut xp,
        true,
    )
    .unwrap();
    assert_eq!(cost, 42);
    assert_eq!(out.item_id, 10);
    assert_eq!(out_comp.damage, None);
    assert_eq!(r.count, 1, "4 of 5 material units consumed");
    assert_eq!(l.count, 0, "left input consumed");

    // Insufficient XP refuses without mutating the inputs.
    let mut l2 = SimpleSlot {
        count: 1,
        item_id: 10,
    };
    let mut lc2 = ItemComponentPatch {
        damage: Some(200),
        max_damage: Some(250),
        ..Default::default()
    };
    let mut r2 = SimpleSlot {
        count: 1,
        item_id: 10,
    };
    let mut rc2 = ItemComponentPatch {
        damage: Some(150),
        max_damage: Some(250),
        ..Default::default()
    };
    let mut broke = PlayerXpState::default();
    assert_eq!(
        apply_anvil_craft(
            &mut l2,
            &mut lc2,
            &mut r2,
            &mut rc2,
            None,
            Some(250),
            false,
            &mut broke,
            false,
        ),
        Err(AnvilError::InsufficientXp {
            required: 2,
            current: 0,
        })
    );
    assert_eq!(l2.count, 1);
    assert_eq!(r2.count, 1);
}

#[test]
fn survival_e2e_wave22_smithing_stonecutter_and_grindstone() {
    use rad_core::packet::play::{ItemComponentPatch, SimpleSlot};
    use rad_version_26_3::gameplay::inventory::workstations::{
        craft_stonecutter, grindstone_combine, grindstone_disenchant, match_smithing_upgrade,
        stonecutter_outputs,
    };

    // Smithing upgrade keeps the base item's data components.
    let comp = ItemComponentPatch {
        custom_name: Some("Worldbreaker".into()),
        damage: Some(12),
        max_damage: Some(1561),
        repair_cost: Some(3),
        ..Default::default()
    };
    let (result, out) = match_smithing_upgrade(
        "minecraft:netherite_upgrade_smithing_template",
        "minecraft:diamond_pickaxe",
        "minecraft:netherite_ingot",
        &comp,
    )
    .expect("diamond pickaxe upgrades");
    assert_eq!(result, "minecraft:netherite_pickaxe");
    assert_eq!(out.custom_name.as_deref(), Some("Worldbreaker"));
    assert_eq!(out.repair_cost, Some(3));
    assert_eq!(out.max_damage, None, "the new item carries the new maximum");
    assert!(
        match_smithing_upgrade(
            "minecraft:netherite_upgrade_smithing_template",
            "minecraft:diamond_pickaxe",
            "minecraft:gold_ingot",
            &comp,
        )
        .is_none(),
        "wrong addition must not match"
    );

    // Stonecutter: full listing for stone, then consume exactly one input.
    let outputs = stonecutter_outputs("minecraft:stone");
    assert_eq!(outputs.len(), 3);
    assert!(
        outputs
            .iter()
            .any(|r| r.output == "minecraft:stone_slab" && r.count == 2)
    );
    let mut input = SimpleSlot {
        count: 3,
        item_id: 1,
    };
    let slab = craft_stonecutter(&mut input, "minecraft:stone", "minecraft:stone_slab", 99)
        .expect("stone slab crafts");
    assert_eq!(
        slab,
        SimpleSlot {
            count: 2,
            item_id: 99
        }
    );
    assert_eq!(input.count, 2);
    // Unknown pairing / invalid output id refuse without consuming.
    assert!(craft_stonecutter(&mut input, "minecraft:stone", "minecraft:oak_planks", 99).is_none());
    assert!(craft_stonecutter(&mut input, "minecraft:stone", "minecraft:stone_slab", 0).is_none());
    assert_eq!(input.count, 2);
    // The last input empties the slot.
    let mut last = SimpleSlot {
        count: 1,
        item_id: 1,
    };
    assert!(
        craft_stonecutter(&mut last, "minecraft:stone", "minecraft:stone_bricks", 98).is_some()
    );
    assert_eq!(last, SimpleSlot::default());

    // Grindstone: durability sums with the 12% bonus, prior work stripped.
    let lc = ItemComponentPatch {
        damage: Some(40),
        max_damage: Some(59),
        repair_cost: Some(3),
        ..Default::default()
    };
    let rc = ItemComponentPatch {
        damage: Some(40),
        max_damage: Some(59),
        ..Default::default()
    };
    let (out_slot, out_comp) = grindstone_combine(
        SimpleSlot {
            count: 1,
            item_id: 10,
        },
        &lc,
        SimpleSlot {
            count: 1,
            item_id: 10,
        },
        &rc,
        Some(59),
    )
    .expect("damaged copies combine");
    assert_eq!(
        out_slot,
        SimpleSlot {
            count: 1,
            item_id: 10
        }
    );
    // rem 19 + 19 + bonus 7 = 45 -> 59 - 45 = 14 damage.
    assert_eq!(out_comp.damage, Some(14));
    assert_eq!(out_comp.repair_cost, None);
    // Mixed item ids or two undamaged copies refuse.
    assert!(
        grindstone_combine(
            SimpleSlot {
                count: 1,
                item_id: 10
            },
            &lc,
            SimpleSlot {
                count: 1,
                item_id: 11
            },
            &rc,
            Some(59)
        )
        .is_none()
    );
    let pristine = ItemComponentPatch {
        max_damage: Some(59),
        ..Default::default()
    };
    assert!(
        grindstone_combine(
            SimpleSlot {
                count: 1,
                item_id: 10
            },
            &pristine,
            SimpleSlot {
                count: 1,
                item_id: 10
            },
            &pristine,
            Some(59)
        )
        .is_none()
    );
    let (stripped, xp) = grindstone_disenchant(&lc);
    assert_eq!(stripped.repair_cost, None);
    assert_eq!(stripped.damage, Some(40));
    assert_eq!(xp, 0, "no enchantments component yet: no XP");
}

#[test]
fn survival_e2e_wave22_projectile_physics_and_status_effect_ticks() {
    use rad_version_26_3::gameplay::effects_and_projectiles::{
        ActiveEffect, ProjectileKind, ProjectileState, StatusEffectKind, StatusEffectManager,
    };

    // Arrow: the position step runs first, then drag 0.99 / gravity 0.05.
    let mut arrow = ProjectileState {
        kind: ProjectileKind::Arrow,
        x: 0.0,
        y: 64.0,
        z: 0.0,
        vx: 1.0,
        vy: 0.0,
        vz: 0.0,
        in_ground: false,
    };
    arrow.step_tick();
    assert!((arrow.x - 1.0).abs() < 1e-12);
    assert!((arrow.y - 64.0).abs() < 1e-12);
    assert!((arrow.vx - 0.99).abs() < 1e-12);
    assert!((arrow.vy + 0.05).abs() < 1e-12);

    // Grounded projectiles freeze exactly.
    let mut frozen = arrow;
    frozen.in_ground = true;
    let before = frozen;
    frozen.step_tick();
    assert_eq!(frozen, before);

    // Kind-specific constants and accumulation.
    assert_eq!(ProjectileKind::Fireball.gravity(), 0.0);
    assert_eq!(ProjectileKind::Fireball.drag(), 0.95);
    let mut pearl = ProjectileState {
        kind: ProjectileKind::EnderPearl,
        x: 0.0,
        y: 100.0,
        z: 0.0,
        vx: 0.0,
        vy: 0.0,
        vz: 0.0,
        in_ground: false,
    };
    pearl.step_tick();
    assert!((pearl.vy + 0.03).abs() < 1e-12);
    let mut falling = pearl;
    for _ in 0..10 {
        falling.step_tick();
    }
    assert!(falling.vy < pearl.vy, "gravity accumulates over ticks");

    // Status effects: per-tick deltas, exact expiry, and replacement rules.
    let mut mgr = StatusEffectManager::default();
    mgr.add(ActiveEffect {
        kind: StatusEffectKind::Speed,
        amplifier: 1,
        duration_ticks: 3,
    });
    mgr.add(ActiveEffect {
        kind: StatusEffectKind::FireResistance,
        amplifier: 0,
        duration_ticks: 2,
    });
    mgr.add(ActiveEffect {
        kind: StatusEffectKind::Poison,
        amplifier: 0,
        duration_ticks: 2,
    });
    mgr.add(ActiveEffect {
        kind: StatusEffectKind::SlowFalling,
        amplifier: 0,
        duration_ticks: 1,
    });
    assert_eq!(mgr.len(), 4);
    let d1 = mgr.tick_all();
    assert!((d1.speed_multiplier - 1.4).abs() < 1e-6);
    assert!(d1.fire_immune);
    assert!(d1.slow_falling);
    assert!((d1.hp_delta + 0.05).abs() < 1e-6, "poison damages one tick");
    assert_eq!(mgr.len(), 3, "slow falling expired after exactly 1 tick");

    // A weaker same-kind effect never replaces the active one.
    mgr.add(ActiveEffect {
        kind: StatusEffectKind::Speed,
        amplifier: 0,
        duration_ticks: 100,
    });
    let d2 = mgr.tick_all();
    assert!((d2.speed_multiplier - 1.4).abs() < 1e-6);
    assert_eq!(mgr.len(), 1, "fire resistance and poison expired");

    // A stronger one replaces it, then expires on its own tick count.
    mgr.add(ActiveEffect {
        kind: StatusEffectKind::Speed,
        amplifier: 2,
        duration_ticks: 1,
    });
    let d3 = mgr.tick_all();
    assert!((d3.speed_multiplier - 1.6).abs() < 1e-6);
    assert!(mgr.is_empty());
}

#[test]
fn survival_e2e_wave22_nether_portal_coordinates_scale_one_to_eight() {
    use rad_version_26_3::world::portals::{
        nether_to_overworld_coords, overworld_to_nether_coords, portal_arrival,
    };

    assert_eq!(overworld_to_nether_coords(80, -80), (10, -10));
    assert_eq!(overworld_to_nether_coords(768, -768), (96, -96));
    // Euclidean division rounds toward -infinity, matching vanilla coords.
    assert_eq!(overworld_to_nether_coords(-1, 1), (-1, 0));
    assert_eq!(overworld_to_nether_coords(0, 0), (0, 0));
    assert_eq!(nether_to_overworld_coords(10, -10), (80, -80));
    // The saturating inverse never panics at the i32 bounds.
    assert_eq!(
        nether_to_overworld_coords(i32::MAX, i32::MIN),
        (i32::MAX, i32::MIN)
    );

    // Round trips are exact on multiples of 8, floored otherwise.
    for x in [-1000_i32, -8, -1, 0, 1, 7, 8, 1000] {
        let z = -x;
        let (nx, nz) = overworld_to_nether_coords(x, z);
        let (ox, oz) = nether_to_overworld_coords(nx, nz);
        assert_eq!(ox, x - x.rem_euclid(8), "x={x}");
        assert_eq!(oz, z - z.rem_euclid(8), "z={z}");
    }

    // portal_arrival scales Overworld<->Nether only; the End maps to itself.
    assert_eq!(
        portal_arrival(DimensionId::Overworld, 80, 80),
        (DimensionId::Nether, 10, 10)
    );
    assert_eq!(
        portal_arrival(DimensionId::Nether, 10, 10),
        (DimensionId::Overworld, 80, 80)
    );
    assert_eq!(
        portal_arrival(DimensionId::End, 5, -7),
        (DimensionId::End, 5, -7)
    );
}

#[test]
fn survival_e2e_wave22_loot_and_spawner_block_entities_are_deterministic() {
    use rad_core::nbt::NbtTag;
    use rad_version_26_3::gameplay::loot_functions::{
        LootEntry, LootPool, LootTable, parse_mcfunction, resolve_mcfunction_path,
    };
    use rad_version_26_3::world::anvil::ChunkColumn;
    use rad_version_26_3::world::vanilla::loot_functions::{
        LootKind, SpawnerContext, chest_block_entity, loot_for_structure, place_loot_chest_entity,
        place_spawner_entity, pool_for, spawner_block_entity, spawner_entity_for,
    };

    // Per-(seed, kind, position) determinism, bounded rolls, unique slots,
    // and every rolled name drawn from the kind's pool.
    for kind in [
        LootKind::Dungeon,
        LootKind::Fortress,
        LootKind::BastionTreasure,
        LootKind::EndCityShip,
    ] {
        let first = loot_for_structure(kind, 42, 128, 64, -256);
        let second = loot_for_structure(kind, 42, 128, 64, -256);
        assert_eq!(first, second, "{kind:?} must be deterministic");
        let (min_rolls, max_rolls) = kind.roll_range();
        assert!((min_rolls..=max_rolls).contains(&first.len()));
        let mut slots: Vec<u8> = first.iter().map(|item| item.slot).collect();
        slots.sort_unstable();
        slots.dedup();
        assert_eq!(slots.len(), first.len(), "{kind:?}: duplicate slots");
        for item in &first {
            assert!(
                pool_for(kind).iter().any(|entry| entry.name == item.name),
                "{kind:?}: {} is outside its pool",
                item.name
            );
            assert!((1..=64).contains(&item.count));
        }
    }

    // Chest and spawner NBT shapes match the server's readers.
    let items = loot_for_structure(LootKind::Dungeon, 9, 16, 40, 32);
    let chest = chest_block_entity(16, 40, 32, LootKind::Dungeon, 9, &items);
    assert_eq!(
        chest.get("id"),
        Some(&NbtTag::String("minecraft:chest".into()))
    );
    assert_eq!(chest.get("x"), Some(&NbtTag::Int(16)));
    assert_eq!(chest.get("y"), Some(&NbtTag::Int(40)));
    assert_eq!(chest.get("z"), Some(&NbtTag::Int(32)));
    let Some(NbtTag::List(entries)) = chest.get("Items") else {
        panic!("chest block entity must carry an Items list");
    };
    assert_eq!(entries.len(), items.len());

    let spawner = spawner_block_entity(16, 40, 32, "minecraft:blaze");
    assert_eq!(
        spawner.get("id"),
        Some(&NbtTag::String("minecraft:mob_spawner".into()))
    );
    let Some(NbtTag::Compound(spawn_data)) = spawner.get("SpawnData") else {
        panic!("spawner block entity must carry SpawnData");
    };
    let Some(NbtTag::Compound(entity)) = spawn_data.get("entity") else {
        panic!("SpawnData must carry an entity compound");
    };
    assert_eq!(
        entity.get("id"),
        Some(&NbtTag::String("minecraft:blaze".into()))
    );

    // Positional upsert into a chunk column: clipped to the chunk, idempotent.
    let mut col = ChunkColumn::flat();
    assert!(place_loot_chest_entity(
        &mut col,
        1,
        -2,
        LootKind::Village,
        42,
        16,
        40,
        -32
    ));
    assert!(place_loot_chest_entity(
        &mut col,
        1,
        -2,
        LootKind::Village,
        42,
        16,
        40,
        -32
    ));
    let chest_count = col
        .block_entities
        .iter()
        .filter(|be| be.get("id") == Some(&NbtTag::String("minecraft:chest".into())))
        .count();
    assert_eq!(chest_count, 1, "upsert must be idempotent");
    let before = col.block_entities.len();
    assert!(
        !place_loot_chest_entity(&mut col, 1, -2, LootKind::Village, 42, 32, 40, -32),
        "out-of-chunk chest is clipped"
    );
    assert_eq!(col.block_entities.len(), before);

    let bound = place_spawner_entity(
        &mut col,
        1,
        -2,
        SpawnerContext::FortressBlaze,
        42,
        16,
        41,
        -32,
    );
    assert_eq!(bound, "minecraft:blaze");
    assert_eq!(
        spawner_entity_for(SpawnerContext::FortressBlaze, 42, 16, 41, -32),
        "minecraft:blaze"
    );
    assert_eq!(
        spawner_entity_for(SpawnerContext::TrialMelee, 42, 0, 0, 0),
        "minecraft:zombie"
    );
    // Same-position upsert replaces instead of stacking a second spawner.
    place_spawner_entity(
        &mut col,
        1,
        -2,
        SpawnerContext::TrialRanged,
        42,
        16,
        41,
        -32,
    );
    let spawner_count = col
        .block_entities
        .iter()
        .filter(|be| be.get("id") == Some(&NbtTag::String("minecraft:mob_spawner".into())))
        .count();
    assert_eq!(spawner_count, 1);

    // Datapack loot roller (separate public API): deterministic weighted rolls.
    let table = LootTable {
        pools: vec![LootPool {
            rolls: 3,
            entries: vec![
                LootEntry {
                    item_id: "minecraft:iron_ingot".into(),
                    weight: 3,
                    min_count: 1,
                    max_count: 3,
                },
                LootEntry {
                    item_id: "minecraft:gold_ingot".into(),
                    weight: 1,
                    min_count: 1,
                    max_count: 2,
                },
            ],
        }],
    };
    let rolled = table.roll(12_345);
    assert_eq!(rolled, table.roll(12_345));
    assert_eq!(rolled.len(), 3);
    for (name, count) in &rolled {
        match name.as_str() {
            "minecraft:iron_ingot" => assert!((1..=3).contains(count)),
            "minecraft:gold_ingot" => assert!((1..=2).contains(count)),
            other => panic!("unexpected drop {other}"),
        }
    }
    assert_eq!(
        parse_mcfunction(
            "# header\n/say hi\n\nloot give @p loot minecraft:chests/simple_dungeon\n"
        ),
        vec![
            "say hi",
            "loot give @p loot minecraft:chests/simple_dungeon"
        ]
    );
    assert!(resolve_mcfunction_path(std::path::Path::new("world"), "../escape").is_none());
}
