use super::*;
use crate::config::{ServerConfig, ServerForwardingMode};
use crate::registries::{Version26_3Registries, synthetic_26_3_test_provider};
use rad_core::codec::DEFAULT_MAX_PACKET_SIZE;
use rad_core::packet::play::CommandNodeKind;
use rad_core::version_package::LoadedVersionPackage;
use std::collections::HashSet;
use std::sync::Arc;

fn test_server_state() -> ServerState {
    let cfg = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        tcp_fast_open: false,
        forwarding_mode: ServerForwardingMode::None,
        forwarding_secret: b"server-test-secret".to_vec(),
        allow_direct_lan: true,
        motd: "RadServer Test".into(),
        favicon: None,
        max_players: 50,
        view_distance: 2,
        simulation_distance: 2,
        tps: 20,
        game_mode: 0,
        spawn_x: 0.5,
        spawn_y: 64.0,
        spawn_z: 0.5,
        brand: "RadServer".into(),
        lobby_server: None,
        max_packet_size: DEFAULT_MAX_PACKET_SIZE,
        compression_threshold: -1,
        max_global_outbound_bytes: 256 * 1024 * 1024,
        max_concurrent_logins: 64,
        login_timeout_secs: 10,
        forwarding_timeout_secs: 5,
        configuration_timeout_secs: 10,
        play_read_timeout_secs: 35,
        admins: HashSet::new(),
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
    };
    let pkg = Arc::new(LoadedVersionPackage::minimal_synthetic_for_tests(&[
        ("minecraft:air", 0),
        ("minecraft:stone", 1),
        ("minecraft:diamond", 2),
        ("minecraft:diamond_sword", 3),
    ]));
    let registries = Arc::new(
        Version26_3Registries::from_provider(Arc::new(synthetic_26_3_test_provider()), true)
            .expect("synthetic 26.3 registries"),
    );
    ServerState::new_with_world_dir_and_registries(cfg, None, pkg, registries)
}

fn node_name(node: &CommandNode) -> Option<&str> {
    match &node.kind {
        CommandNodeKind::Root => None,
        CommandNodeKind::Literal { name }
        | CommandNodeKind::GreedyStringArg { name }
        | CommandNodeKind::WordStringArg { name } => Some(name.as_str()),
    }
}

fn root_literal_names(pkt: &DeclareCommands) -> Vec<String> {
    let root = &pkt.nodes[pkt.root_index.0 as usize];
    root.children
        .iter()
        .filter_map(|&idx| node_name(&pkt.nodes[idx.0 as usize]).map(str::to_owned))
        .collect()
}

fn child_names_of(pkt: &DeclareCommands, literal: &str) -> Vec<String> {
    let root = &pkt.nodes[pkt.root_index.0 as usize];
    let Some(&node_idx) = root
        .children
        .iter()
        .find(|&&idx| node_name(&pkt.nodes[idx.0 as usize]) == Some(literal))
    else {
        return Vec::new();
    };
    pkt.nodes[node_idx.0 as usize]
        .children
        .iter()
        .filter_map(|&idx| node_name(&pkt.nodes[idx.0 as usize]).map(str::to_owned))
        .collect()
}

#[test]
fn declare_commands_includes_subcommands_suggestions_and_filters_by_permission() {
    let lvl0 = build_declare_commands_for_level(0);
    let cmds0 = root_literal_names(&lvl0);
    assert!(cmds0.contains(&"help".to_owned()));
    assert!(cmds0.contains(&"list".to_owned()));
    assert!(!cmds0.contains(&"gamemode".to_owned()));
    assert!(!cmds0.contains(&"kick".to_owned()));
    assert!(!cmds0.contains(&"op".to_owned()));

    let lvl2 = build_declare_commands_for_level(2);
    let cmds2 = root_literal_names(&lvl2);
    assert!(cmds2.contains(&"gamemode".to_owned()));
    assert!(cmds2.contains(&"time".to_owned()));
    assert!(cmds2.contains(&"give".to_owned()));
    assert!(!cmds2.contains(&"kick".to_owned()));
    assert!(!cmds2.contains(&"op".to_owned()));

    let lvl3 = build_declare_commands_for_level(3);
    let cmds3 = root_literal_names(&lvl3);
    assert!(cmds3.contains(&"kick".to_owned()));
    assert!(cmds3.contains(&"ban".to_owned()));
    assert!(cmds3.contains(&"whitelist".to_owned()));
    assert!(cmds3.contains(&"op".to_owned()));
    assert!(!cmds3.contains(&"stop".to_owned()));
    assert!(!cmds3.contains(&"rs".to_owned()));
    assert!(!cmds3.contains(&"radserver".to_owned()));

    let lvl4 = build_declare_commands_for_level(4);
    let cmds4 = root_literal_names(&lvl4);
    assert!(cmds4.contains(&"stop".to_owned()));
    assert!(cmds4.contains(&"save-all".to_owned()));
    assert!(cmds4.contains(&"reload".to_owned()));
    assert!(child_names_of(&lvl4, "rs").contains(&"reload".to_owned()));
    assert!(child_names_of(&lvl4, "radserver").contains(&"reload".to_owned()));

    let gm_children = child_names_of(&lvl4, "gamemode");
    assert!(gm_children.contains(&"survival".to_owned()));
    assert!(gm_children.contains(&"creative".to_owned()));
    assert!(gm_children.contains(&"adventure".to_owned()));
    assert!(gm_children.contains(&"spectator".to_owned()));

    let time_children = child_names_of(&lvl4, "time");
    assert!(time_children.contains(&"set".to_owned()));
    assert!(time_children.contains(&"add".to_owned()));
    assert!(time_children.contains(&"query".to_owned()));

    let dim_children = child_names_of(&lvl4, "dimension");
    assert!(dim_children.contains(&"overworld".to_owned()));
    assert!(dim_children.contains(&"nether".to_owned()));
    assert!(dim_children.contains(&"end".to_owned()));

    let wl_children = child_names_of(&lvl4, "whitelist");
    assert!(wl_children.contains(&"on".to_owned()));
    assert!(wl_children.contains(&"off".to_owned()));
    assert!(wl_children.contains(&"add".to_owned()));
    assert!(wl_children.contains(&"remove".to_owned()));

    assert!(
        lvl4.nodes
            .iter()
            .any(|n| n.suggestions_type.as_deref() == Some("minecraft:ask_server"))
    );
}

#[tokio::test]
async fn command_suggestions_are_filtered_by_permissions_and_suggest_arguments() {
    let state = test_server_state();
    let uuid = Uuid::new_v3(&Uuid::NAMESPACE_OID, b"test-player");

    // Non-operator (level 0) should only see level-0 commands and no /give suggestions.
    let root_lvl0 = build_command_suggestions(
        &state,
        "Guest",
        Some(uuid),
        &CommandSuggestionsRequest {
            id: VarInt(1),
            text: "/".to_owned(),
        },
    )
    .await;
    let texts0: Vec<&str> = root_lvl0.matches.iter().map(|m| m.text.as_str()).collect();
    assert!(texts0.contains(&"help"));
    assert!(!texts0.contains(&"give"));
    assert!(!texts0.contains(&"op"));

    let denied_give = build_command_suggestions(
        &state,
        "Guest",
        Some(uuid),
        &CommandSuggestionsRequest {
            id: VarInt(2),
            text: "/give dia".to_owned(),
        },
    )
    .await;
    assert!(denied_give.matches.is_empty());

    // Promote to level 2 operator and verify /gamemode + /give item suggestions.
    state.access.write().add_op(None, "Builder".to_owned(), 2);

    let gm_sug = build_command_suggestions(
        &state,
        "Builder",
        Some(uuid),
        &CommandSuggestionsRequest {
            id: VarInt(3),
            text: "/gamemode cr".to_owned(),
        },
    )
    .await;
    assert_eq!(gm_sug.start, VarInt(10));
    assert_eq!(gm_sug.length, VarInt(2));
    assert_eq!(gm_sug.matches.len(), 1);
    assert_eq!(gm_sug.matches[0].text, "creative");
    assert!(gm_sug.matches[0].tooltip.is_some());

    let give_item_sug = build_command_suggestions(
        &state,
        "Builder",
        Some(uuid),
        &CommandSuggestionsRequest {
            id: VarInt(4),
            text: "/give Builder dia".to_owned(),
        },
    )
    .await;
    let item_texts: Vec<&str> = give_item_sug
        .matches
        .iter()
        .map(|m| m.text.as_str())
        .collect();
    assert!(item_texts.contains(&"minecraft:diamond"));
    assert!(item_texts.contains(&"minecraft:diamond_sword"));
    assert!(!item_texts.contains(&"minecraft:stone"));
}

#[tokio::test]
async fn seed_say_clear_and_kill_commands_enforce_permissions_and_mutate_state() {
    let state = test_server_state();
    let (tx, mut rx, _cancel) = outbound_channel(16, MAX_PLAYER_OUTBOUND_BYTES);
    let inv = std::sync::Mutex::new(PlayerInventory::new_with_registries(Arc::clone(
        &state.registries,
    )));
    let uuid = Uuid::from_u128(0xABCD);
    {
        let mut players = state.players.write();
        players.insert(
            10,
            PlayerSession {
                entity_id: 10,
                uuid,
                username: "Tester".into(),
                properties: Vec::new(),
                x: 0.0,
                y: 64.0,
                z: 0.0,
                yaw: 0.0,
                pitch: 0.0,
                hp: 20.0,
                food: 20,
                saturation: 5.0,
                xp: crate::gameplay::xp::PlayerXpState::default(),
                on_ground: true,
                game_mode: 0,
                dimension: crate::world::worldgen::DimensionId::Overworld,
                dead: false,
                fall_start_y: None,
                pending_teleport_id: None,
                pending_chunks: std::collections::VecDeque::new(),
                inventory: vec![SavedSlot {
                    count: 16,
                    item_id: 1,
                    components: Default::default(),
                }],
                selected_hotbar: 0,
                open_chest: None,
                chest_sync_tx: None,
                pending_keep_alive: None,
                chunk_batch_state: Default::default(),
                last_activity: AtomicU64::new(epoch_secs_now()),
                tx: tx.clone(),
            },
        );
    }

    // Level 0 player cannot run /seed
    handle_server_command(&state, &tx, "Tester", "seed", Some(&inv)).await;
    assert!(rx.recv().await.is_some());

    // Grant level 2 op and verify /seed, /say, /clear, /kill
    state.access.write().add_op(None, "Tester".into(), 2);
    handle_server_command(&state, &tx, "Tester", "seed", Some(&inv)).await;
    handle_server_command(&state, &tx, "Tester", "say hello world", Some(&inv)).await;
    handle_server_command(&state, &tx, "Tester", "clear Tester", Some(&inv)).await;
    {
        let p = state.players.read();
        assert!(p.get(&10).unwrap().inventory.iter().all(|s| s.count == 0));
        assert!(inv.lock().unwrap().slots.iter().all(|s| s.count == 0));
    }
    handle_server_command(&state, &tx, "Tester", "kill Tester", Some(&inv)).await;
    {
        let p = state.players.read();
        assert!(p.get(&10).unwrap().dead);
        assert_eq!(p.get(&10).unwrap().hp, 0.0);
    }

    handle_server_command(&state, &tx, "Tester", "difficulty hard", Some(&inv)).await;
    assert_eq!(state.difficulty.load(Ordering::Relaxed), 3);
    handle_server_command(&state, &tx, "Tester", "difficulty peaceful", Some(&inv)).await;
    assert_eq!(state.difficulty.load(Ordering::Relaxed), 0);

    handle_server_command(
        &state,
        &tx,
        "Tester",
        "xp add Tester 352 points",
        Some(&inv),
    )
    .await;
    {
        let p = state.players.read();
        assert_eq!(p.get(&10).unwrap().xp.level, 16);
        assert_eq!(p.get(&10).unwrap().xp.total_xp, 352);
    }
    handle_server_command(&state, &tx, "Tester", "xp set Tester 5 levels", Some(&inv)).await;
    {
        let p = state.players.read();
        assert_eq!(p.get(&10).unwrap().xp.level, 5);
    }

    handle_server_command(
        &state,
        &tx,
        "Tester",
        "scoreboard objectives add points dummy Points",
        Some(&inv),
    )
    .await;
    handle_server_command(
        &state,
        &tx,
        "Tester",
        "scoreboard players add Tester points 12",
        Some(&inv),
    )
    .await;
    assert_eq!(
        state.scoreboard.read().get_score("points", "Tester"),
        Some(12)
    );

    handle_server_command(
        &state,
        &tx,
        "Tester",
        "advancement grant Tester minecraft:story/root",
        Some(&inv),
    )
    .await;
    assert!(
        state
            .advancements
            .read()
            .get(&uuid)
            .unwrap()
            .is_granted("minecraft:story/root")
    );
}

#[test]
fn declare_commands_hides_dimension_below_level_two() {
    // Plan 6.5: /dimension is gated like /tp and /gamemode.
    let lvl0 = build_declare_commands_for_level(0);
    assert!(!root_literal_names(&lvl0).contains(&"dimension".to_owned()));
    let lvl2 = build_declare_commands_for_level(2);
    assert!(root_literal_names(&lvl2).contains(&"dimension".to_owned()));
}

#[tokio::test]
async fn dimension_requires_level_two_and_summon_cap_covers_bosses_and_vehicles() {
    let mut state = test_server_state();
    state.config.max_mobs = 1;
    let (tx, mut rx, _cancel) = outbound_channel(16, MAX_PLAYER_OUTBOUND_BYTES);
    let inv = std::sync::Mutex::new(PlayerInventory::new_with_registries(Arc::clone(
        &state.registries,
    )));
    let uuid = Uuid::from_u128(0xD1);
    {
        let mut players = state.players.write();
        players.insert(
            10,
            PlayerSession {
                entity_id: 10,
                uuid,
                username: "Tester".into(),
                properties: Vec::new(),
                x: 0.0,
                y: 64.0,
                z: 0.0,
                yaw: 0.0,
                pitch: 0.0,
                hp: 20.0,
                food: 20,
                saturation: 5.0,
                xp: crate::gameplay::xp::PlayerXpState::default(),
                on_ground: true,
                game_mode: 0,
                dimension: crate::world::worldgen::DimensionId::Overworld,
                dead: false,
                fall_start_y: None,
                pending_teleport_id: None,
                pending_chunks: std::collections::VecDeque::new(),
                inventory: Vec::new(),
                selected_hotbar: 0,
                open_chest: None,
                chest_sync_tx: None,
                pending_keep_alive: None,
                chunk_batch_state: Default::default(),
                last_activity: AtomicU64::new(epoch_secs_now()),
                tx: tx.clone(),
            },
        );
    }

    // Level 0 cannot switch dimension (plan 6.5).
    handle_server_command(&state, &tx, "Tester", "dimension nether", Some(&inv)).await;
    assert_eq!(
        state.players.read()[&10].dimension,
        crate::world::worldgen::DimensionId::Overworld
    );
    assert!(rx.recv().await.is_some());

    // Level 2 can.
    state.access.write().add_op(None, "Tester".into(), 2);
    handle_server_command(&state, &tx, "Tester", "dimension nether", Some(&inv)).await;
    assert_eq!(
        state.players.read()[&10].dimension,
        crate::world::worldgen::DimensionId::Nether
    );

    // Plan 6.7: bosses and vehicles share the max_mobs summon cap.
    handle_server_command(&state, &tx, "Tester", "summon wither", None).await;
    assert_eq!(state.bosses.read().len(), 1);
    handle_server_command(&state, &tx, "Tester", "summon boat", None).await;
    assert_eq!(state.vehicles.read().len(), 0);
    handle_server_command(&state, &tx, "Tester", "summon ender_dragon", None).await;
    assert_eq!(state.bosses.read().len(), 1);
    handle_server_command(&state, &tx, "Tester", "summon zombie", None).await;
    assert_eq!(state.entities.read().all_mobs().count(), 0);
}

#[tokio::test]
async fn function_command_executes_mcfunction_and_blocks_traversal() {
    let dir = std::env::temp_dir().join(format!(
        "rad_function_cmd_test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let fn_dir = dir.join("datapacks").join("functions").join("kit");
    std::fs::create_dir_all(&fn_dir).unwrap();
    std::fs::write(
            fn_dir.join("starter.mcfunction"),
            "# comment\n/scoreboard objectives add fn_score dummy\nscoreboard players set Tester fn_score 77\n",
        )
        .unwrap();

    let base = test_server_state();
    let state = ServerState::new_with_world_dir_and_registries(
        base.config.clone(),
        Some(dir.clone()),
        Arc::clone(&base.version_package),
        Arc::clone(&base.registries),
    );
    let (tx, _rx, _cancel) = outbound_channel(16, MAX_PLAYER_OUTBOUND_BYTES);
    state.access.write().add_op(None, "Tester".into(), 2);

    handle_server_command(&state, &tx, "Tester", "function ../secret", None).await;
    handle_server_command(
        &state,
        &tx,
        "Tester",
        "function minecraft:kit/starter",
        None,
    )
    .await;
    assert_eq!(
        state.scoreboard.read().get_score("fn_score", "Tester"),
        Some(77)
    );

    handle_server_command(&state, &tx, "Tester", "summon villager", None).await;
    handle_server_command(&state, &tx, "Tester", "summon wither", None).await;
    handle_server_command(&state, &tx, "Tester", "summon boat", None).await;
    assert_eq!(state.villagers.read().len(), 1);
    assert_eq!(state.bosses.read().len(), 1);
    assert_eq!(state.vehicles.read().len(), 1);

    let _ = std::fs::remove_dir_all(&dir);
}
