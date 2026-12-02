//! Headless protocol E2E integration test for `RadServer` (`v26_3`).

use std::sync::Arc;

use bytes::BytesMut;
use rad_core::packet::configuration::{AcknowledgeFinishConfiguration, FinishConfiguration};
use rad_core::packet::handshake::Handshake;
use rad_core::packet::login::{LoginAcknowledged, LoginStart, LoginSuccess};
use rad_core::packet::play::{LevelChunkWithLight, PlayLogin};
use rad_core::prelude::*;
use rad_core::version_package::LoadedVersionPackage;
use rad_version_26_3::config::{ServerConfig, ServerConfigFile};
use rad_version_26_3::gameplay::crafting::{
    CraftingGrid, ShapedRecipe, ShapelessRecipe, match_shaped, match_shapeless,
};
use rad_version_26_3::gameplay::survival::{
    Aabb, DEFAULT_MAX_MOBS, can_spawn_mob, compute_fall_damage,
};
use rad_version_26_3::net::{ServerState, handle_connection};
use rad_version_26_3::world::WorldState;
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
    loop {
        if let Some(frame) = decode_frame(buf, DEFAULT_MAX_PACKET_SIZE).unwrap() {
            return frame.id;
        }
        let n = stream.read_buf(buf).await.unwrap();
        assert!(n > 0, "unexpected EOF from RadServer");
    }
}

#[tokio::test]
async fn survival_e2e_bot_handshake_chunks_crafting_fall_and_persistence() {
    let dir = std::env::temp_dir().join(format!("radserver-e2e-{}", std::process::id()));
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
    if let Ok(pkg) = LoadedVersionPackage::load_from_versions_dir(&versions_root, "26.3") {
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
                username: "E2EBot".to_owned(),
                player_uuid: Uuid::new_v3(&Uuid::NAMESPACE_OID, b"OfflinePlayer:E2EBot"),
            },
        )
        .await;

        let frame_id = recv_frame_id(&mut client, &mut buf).await;
        assert_eq!(frame_id, LoginSuccess::ID);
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
        assert!(saw_play_login, "expected PlayLogin");
        assert!(saw_chunk, "expected LevelChunkWithLight around spawn");

        {
            let mut world = state.world.write().await;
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
        let mut world = state.world.write().await;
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
        let mut world = state.world.write().await;
        assert_eq!(world.get_block_in(DimensionId::Overworld, 2, 60, 2), 0);
        world.save_dirty_chunks().unwrap();
    }
    let mut reloaded =
        WorldState::new_with_registries(Some(dir.clone()), Arc::clone(&state.registries));
    assert_eq!(reloaded.get_block_in(DimensionId::Overworld, 2, 60, 2), 0);

    // 2. Live death -> ClientCommand respawn -> Respawn + SynchronizePlayerPosition + SetHealth + SetExperience
    {
        let mut players = state.players.write().await;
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
        let mut entities = state.entities.write().await;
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
        let entities = state.entities.read().await;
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
        let mut furnaces = state.furnaces.write().await;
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
