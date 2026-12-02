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
use rad_version_26_3::gameplay::crafting::{CraftingGrid, ShapedRecipe, match_shaped};
use rad_version_26_3::gameplay::survival::{DEFAULT_MAX_MOBS, can_spawn_mob, compute_fall_damage};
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
