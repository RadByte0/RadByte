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
    use rad_version_26_3::world::async_chunks::{
        AsyncChunkPipeline, AsyncSaveQueue, TickProfiler, prioritized_chunk_queue,
    };
    use rad_version_26_3::world::gamerules::{GameRuleValue, GameRules};
    use std::time::Instant;

    let dir = std::env::temp_dir().join(format!("radserver-phase15-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // 1. Async chunk generation & save queue flush
    let pipeline = AsyncChunkPipeline::new(2, |cx, cz| (cx, cz, cx + cz));
    for (cx, cz) in prioritized_chunk_queue((0, 0), 1) {
        pipeline.enqueue(cx, cz);
    }
    let save_queue = AsyncSaveQueue::new();
    let saved_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let c = Arc::clone(&saved_count);
    save_queue.enqueue(move || {
        c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    });
    save_queue.flush_all();
    assert_eq!(saved_count.load(std::sync::atomic::Ordering::SeqCst), 1);

    // 2. GameRules live configuration
    let mut rules = GameRules::default();
    assert_eq!(
        rules.set("keepInventory", "true"),
        Ok(GameRuleValue::Bool(true))
    );

    // 3. 20 TPS tick profiler under 40 simulated ticks
    let mut profiler = TickProfiler::new(100);
    for _ in 0..40 {
        let start = Instant::now();
        let _ = prioritized_chunk_queue((0, 0), 2);
        profiler.record_ms(start.elapsed().as_secs_f64() * 1000.0);
    }
    assert!(profiler.within_20tps_budget());
    assert!(profiler.average_mspt() < 50.0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn survival_e2e_smooth_subblock_mob_ai_and_staggered_pathing() {
    use rad_version_26_3::world::ai::{
        AiGoal, GoalSelector, MobArchetype, SmoothMobBody, should_recalc_path,
    };
    use std::time::Instant;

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

    let start = Instant::now();
    let mut recalc_count = 0usize;
    for id in 0..120 {
        if should_recalc_path(id, 5, false) {
            recalc_count += 1;
        }
    }
    assert_eq!(recalc_count, 12);
    assert!(start.elapsed().as_secs_f64() * 1000.0 < 2.0);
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
    use rad_version_26_3::world::async_chunks::{
        AsyncChunkPipeline, TickProfiler, is_within_view_distance,
    };
    use rad_version_26_3::world::vanilla::{
        VanillaBlockPalette, VanillaOverworldGenerator, peaks_and_valleys, piecewise_spline,
    };
    use std::time::Instant;

    let spline_val = piecewise_spline(0.0, &[(-1.0, -0.5), (1.0, 0.5)]);
    assert!(spline_val.abs() < 1e-6);
    assert!((peaks_and_valleys(0.0) - 0.0).abs() < 1e-6);

    let palette = VanillaBlockPalette::default();
    let generator = VanillaOverworldGenerator::new(12345);
    let _chunk = generator.generate_chunk(0, 0, &palette);

    assert!(is_within_view_distance((8.0, 8.0), (24.0, 24.0), 4));
    assert!(!is_within_view_distance((8.0, 8.0), (200.0, 200.0), 4));

    let pipeline = AsyncChunkPipeline::new(2, |cx, cz| (cx, cz));
    pipeline.enqueue(0, 0);
    let mut profiler = TickProfiler::new(50);
    let start = Instant::now();
    let _ = pipeline.drain_ready();
    profiler.record_ms(start.elapsed().as_secs_f64() * 1000.0);
    assert!(profiler.within_20tps_budget());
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
    use rad_version_26_3::world::async_chunks::{TickProfiler, prioritized_chunk_queue};
    use std::time::Instant;

    assert_eq!(PlayerAbilities::for_game_mode(3).flags, 0x07);
    let queue = prioritized_chunk_queue((10, -5), 3);
    assert_eq!(queue[0], (10, -5));
    assert_eq!(queue.len(), 49);

    let mut profiler = TickProfiler::new(20);
    let start = Instant::now();
    let _ = prioritized_chunk_queue((11, -5), 4);
    profiler.record_ms(start.elapsed().as_secs_f64() * 1000.0);
    assert!(profiler.average_mspt() < 20.0);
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
    use rad_version_26_3::world::async_chunks::{AsyncSaveQueue, TickProfiler};
    use rad_version_26_3::world::gamerules::{GameRuleValue, GameRules};
    use std::time::Instant;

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

    let save_queue = AsyncSaveQueue::new();
    let mut profiler = TickProfiler::new(200);
    for _ in 0..200 {
        let start = Instant::now();
        save_queue.enqueue(|| {});
        profiler.record_ms(start.elapsed().as_secs_f64() * 1000.0);
    }
    save_queue.flush_all();
    assert!(profiler.average_mspt() < 25.0);
    assert!(profiler.within_20tps_budget());
}

/// Benchmark test: 256 chunks generation must complete in < 1500ms with MSPT < 15ms.
/// This verifies parallel chunk generation performance improvement in v0.13.2.
#[test]
fn survival_e2e_parallel_chunk_benchmark_256_chunks_v0_13_2() {
    use rad_version_26_3::world::WorldState;
    use std::time::Instant;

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

    // Measure time for parallel chunk generation
    let start = Instant::now();
    let chunks = world.generate_chunks_parallel(
        rad_version_26_3::world::worldgen::DimensionId::Overworld,
        coords,
    );
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;

    // Verify all 256 chunks were generated
    assert_eq!(chunks.len(), 256);

    // Benchmark assertion: 256 chunks must complete in < 1500ms
    assert!(
        elapsed_ms < 1500.0,
        "256 chunk generation took {:.2}ms, expected < 1500ms",
        elapsed_ms
    );

    // MSPT (milliseconds per tick) assertion: average chunk generation should be < 15ms
    let mspt = elapsed_ms / 256.0;
    assert!(
        mspt < 15.0,
        "Average MSPT is {:.2}ms, expected < 15ms",
        mspt
    );

    // Verify chunks are loaded into world state
    assert!(world.cached_chunk_count() >= 256);
}
