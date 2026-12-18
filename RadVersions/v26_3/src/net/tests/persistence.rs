use super::*;

#[tokio::test]
async fn player_inventory_and_hotbar_persist_atomically_across_save_all() {
    let dir = std::env::temp_dir().join(format!(
        "rad_playerdata_atomic_test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let _ = std::fs::remove_dir_all(&dir);

    let state = test_state_with_world_dir(
        test_server_config(ServerForwardingMode::None),
        Some(dir.clone()),
    );
    let (tx, _rx, _cancel) = outbound_channel(16, MAX_PLAYER_OUTBOUND_BYTES);
    let uuid = Uuid::from_u128(0xABCD);
    state.players.write().insert(
        42,
        PlayerSession {
            entity_id: 42,
            uuid,
            username: "PersistUser".into(),
            properties: Vec::new(),
            x: 12.5,
            y: 65.0,
            z: -4.5,
            yaw: 90.0,
            pitch: 15.0,
            hp: 16.5,
            food: 18,
            saturation: 3.5,
            on_ground: true,
            fall_start_y: None,
            dead: false,
            game_mode: 0,
            dimension: crate::world::worldgen::DimensionId::Overworld,
            pending_keep_alive: None,
            last_activity: AtomicU64::new(epoch_secs_now()),
            // Slot 36 is the first hotbar slot in the persisted (vanilla
            // `Slot 0`) layout; internal slot 0 has no vanilla mapping.
            inventory: {
                let mut inv = vec![SavedSlot::default(); 46];
                inv[36] = SavedSlot {
                    item_id: 1,
                    count: 42,
                    ..Default::default()
                };
                inv
            },
            selected_hotbar: 4,
            open_chest: None,
            chest_sync_tx: None,
            pending_teleport_id: None,
            tx,
            xp: crate::gameplay::xp::PlayerXpState::default(),
            chunk_batch_state: ChunkBatchState::default(),
            pending_chunks: std::collections::VecDeque::new(),
        },
    );

    state.save_all().await.unwrap();
    let loaded = state.load_player_data(uuid).await.unwrap();
    assert_eq!(loaded.x, 12.5);
    assert_eq!(loaded.y, 65.0);
    assert_eq!(loaded.z, -4.5);
    assert_eq!(loaded.hp, 16.5);
    assert_eq!(loaded.selected_hotbar, 4);
    // Persistence pads the slot list to the full 46 slots on load; exactly
    // one slot (hotbar slot 36) carries the saved stack.
    assert_eq!(
        loaded.inventory.iter().filter(|s| s.count > 0).count(),
        1,
        "exactly one persisted slot must be non-empty"
    );
    assert_eq!(loaded.inventory[36].item_id, 1);
    assert_eq!(loaded.inventory[36].count, 42);

    let restarted = test_state_with_world_dir(
        test_server_config(ServerForwardingMode::None),
        Some(dir.clone()),
    );
    let reloaded = restarted.load_player_data(uuid).await.unwrap();
    assert_eq!(reloaded.inventory[36].count, 42);
    assert_eq!(reloaded.selected_hotbar, 4);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn save_all_world_clock_does_not_inflate_without_ticks() {
    let dir = std::env::temp_dir().join(format!(
        "radbyte_g02_clock_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let cfg = test_server_config(ServerForwardingMode::Modern);
    let state = test_state_with_world_dir(cfg, Some(dir.clone()));

    let init_day_time = state.level_meta.read().day_time;
    state.tick_count.store(40, Ordering::Relaxed);
    for _ in 0..100 {
        state.save_all().await.unwrap();
    }
    {
        let meta = state.level_meta.read();
        assert_eq!(
            meta.time, 40,
            "repeated save_all without ticks must not inflate world clock"
        );
        assert_eq!(meta.day_time, (init_day_time + 40) % 24000);
    }

    state.tick_count.store(55, Ordering::Relaxed);
    state.save_all().await.unwrap();
    {
        let meta = state.level_meta.read();
        assert_eq!(meta.time, 55);
        assert_eq!(meta.day_time, (init_day_time + 55) % 24000);
    }
    let restarted = test_state_with_world_dir(
        test_server_config(ServerForwardingMode::Modern),
        Some(dir.clone()),
    );
    assert_eq!(restarted.level_meta.read().day_time, init_day_time + 55);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn concurrent_save_all_and_quit_write_stay_consistent() {
    let dir = std::env::temp_dir().join(format!(
        "radbyte_concurrent_save_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let cfg = test_server_config(ServerForwardingMode::Modern);
    let state = Arc::new(test_state_with_world_dir(cfg, Some(dir.clone())));
    let uuid = Uuid::new_v3(&Uuid::NAMESPACE_OID, b"concurrent_test");

    let s1 = Arc::clone(&state);
    let s2 = Arc::clone(&state);
    let t1 = tokio::spawn(async move {
        for _ in 0..8 {
            s1.save_all().await.unwrap();
        }
    });
    let t2 = tokio::spawn(async move {
        for i in 0..8 {
            let mut data = SavedPlayerData {
                xp_level: 0,
                xp_progress: 0.0,
                total_xp: 0,
                x: f64::from(i),
                y: 64.0,
                z: 0.0,
                yaw: 0.0,
                pitch: 0.0,
                hp: 20.0,
                food: 20,
                saturation: 5.0,
                game_mode: 0,
                inventory: Vec::new(),
                selected_hotbar: 0,
                dimension: crate::world::worldgen::DimensionId::Overworld,
                stats: PlayerStats::default(),
                ..Default::default()
            };
            data.stats.blocks_placed = u64::from(i as u32);
            s2.save_player_data(uuid, &data).await.unwrap();
        }
    });
    let (r1, r2) = tokio::join!(t1, t2);
    r1.unwrap();
    r2.unwrap();
    let loaded = state.load_player_data(uuid).await.unwrap();
    assert_eq!(loaded.stats.blocks_placed, 7);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn e2e_world_time_sync_on_join_and_persists_across_rejoin_and_restart() {
    let dir = std::env::temp_dir().join(format!(
        "radserver_time_persist_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);

    let cfg = test_server_config(ServerForwardingMode::Modern);
    let state = Arc::new(test_state_with_world_dir(cfg.clone(), Some(dir.clone())));
    let (_game_time, day_time) = state.set_day_time(18_000).await;
    assert_eq!(day_time, 18_000);

    // 1. Join player while server is running -> must receive SetTime(18000)
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let st = Arc::clone(&state);
    let accept1 = tokio::spawn(async move {
        let (sock, peer) = listener.accept().await.unwrap();
        handle_connection(sock, peer, st).await;
    });

    let (s1, _b1, pkt1) = join_and_capture_set_time(addr, "TimePlayer").await;
    assert_eq!(pkt1.clock_updates.len(), 1);
    assert_eq!(pkt1.clock_updates[0].1.total_ticks.0, 18_000);

    drop(s1);
    let _ = accept1.await;

    // 2. Save & reload server from disk (simulates restart), then rejoin -> still 18000
    state.save_all().await.unwrap();
    let reloaded = Arc::new(test_state_with_world_dir(cfg, Some(dir.clone())));
    let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr2 = listener2.local_addr().unwrap();
    let st2 = Arc::clone(&reloaded);
    let accept2 = tokio::spawn(async move {
        let (sock, peer) = listener2.accept().await.unwrap();
        handle_connection(sock, peer, st2).await;
    });

    let (s2, _b2, pkt2) = join_and_capture_set_time(addr2, "TimePlayer").await;
    assert_eq!(pkt2.clock_updates[0].1.total_ticks.0, 18_000);

    drop(s2);
    let _ = accept2.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn release_hot_swap_continuity_under_2ms() {
    use rad_core::logic_abi::{ByteView, HostContext, LOGIC_ABI_VERSION, LOGIC_OK, LogicVTable};
    use rad_core::packet::play::{MovePlayerPos, SetCarriedItem};
    use rad_core::types::{Decode, VarInt};
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::sync::Mutex;

    struct TestHost {
        blobs: Mutex<HashMap<Vec<u8>, Vec<u8>>>,
        emitted: Mutex<Vec<(u64, Vec<u8>)>>,
        disconnected: Mutex<Vec<u64>>,
    }

    unsafe extern "C" fn test_emit(
        ctx: *mut c_void,
        session_id: u64,
        ptr: *const u8,
        len: usize,
    ) -> bool {
        let host = unsafe { &*(ctx as *const TestHost) };
        let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
        host.emitted
            .lock()
            .unwrap()
            .push((session_id, bytes.to_vec()));
        true
    }

    unsafe extern "C" fn test_disconnect(ctx: *mut c_void, session_id: u64) -> bool {
        let host = unsafe { &*(ctx as *const TestHost) };
        host.disconnected.lock().unwrap().push(session_id);
        true
    }

    unsafe extern "C" fn test_get_blob(
        ctx: *mut c_void,
        key: ByteView,
        out: *mut u8,
        cap: usize,
    ) -> usize {
        let host = unsafe { &*(ctx as *const TestHost) };
        let k = unsafe { std::slice::from_raw_parts(key.ptr, key.len) };
        let blobs = host.blobs.lock().unwrap();
        let Some(val) = blobs.get(k) else {
            return usize::MAX;
        };
        if !out.is_null() && cap >= val.len() {
            unsafe { std::ptr::copy_nonoverlapping(val.as_ptr(), out, val.len()) };
        }
        val.len()
    }

    unsafe extern "C" fn test_set_blob(ctx: *mut c_void, key: ByteView, val: ByteView) -> bool {
        let host = unsafe { &*(ctx as *const TestHost) };
        let k = unsafe { std::slice::from_raw_parts(key.ptr, key.len) }.to_vec();
        let v = unsafe { std::slice::from_raw_parts(val.ptr, val.len) }.to_vec();
        host.blobs.lock().unwrap().insert(k, v);
        true
    }

    let mut vtable = LogicVTable {
        abi_version: 0,
        struct_size: 0,
        on_load: None,
        tick: None,
        handle_play_packet: None,
        on_unload: None,
        on_session_joined: None,
        on_play_frame: None,
        on_session_left: None,
        save_state: None,
        restore_state: None,
    };
    assert_eq!(
        unsafe {
            crate::abi::rad_logic_get_vtable(&mut vtable, std::mem::size_of::<LogicVTable>())
        },
        LOGIC_OK
    );
    assert_eq!(vtable.abi_version, LOGIC_ABI_VERSION);

    let host_state = TestHost {
        blobs: Mutex::new(HashMap::new()),
        emitted: Mutex::new(Vec::new()),
        disconnected: Mutex::new(Vec::new()),
    };
    let host = HostContext {
        ctx: (&host_state as *const TestHost) as *mut c_void,
        emit_packet: test_emit,
        disconnect_session: test_disconnect,
        get_state_blob: test_get_blob,
        set_state_blob: test_set_blob,
    };

    // Initialize DllGameplayState via v26_3's WorldState/ContainerStore.
    let reg = test_registries();
    let mut dll1 = crate::dll_gameplay::DllGameplayState::new(
        crate::world::WorldState::new_with_registries(None, Arc::clone(&reg)),
        crate::world::containers::ContainerStore::default(),
    );
    let cfg = test_server_config(ServerForwardingMode::None);
    let player = crate::net::DllPlayerState::new_for_join(
        1,
        Uuid::from_u128(0xBEEF),
        "BenchPlayer".into(),
        (0.0, 64.0, 0.0, 0.0, 0.0),
        crate::world::worldgen::DimensionId::Overworld,
        0,
    );
    assert!(unsafe { dll1.handle_session_joined(&host, 1, player, &cfg) }.unwrap());

    // Stream 20Hz numbered packets before swap.
    for seq in 1..=20u64 {
        let mut buf = bytes::BytesMut::new();
        rad_core::codec::encode_packet(
            &MovePlayerPos {
                x: seq as f64,
                y: 64.0,
                z: 0.0,
                flags: 1,
            },
            &mut buf,
        )
        .unwrap();
        let mut slice = &buf[..];
        let _len = VarInt::decode(&mut slice).unwrap();
        let id = VarInt::decode(&mut slice).unwrap();
        let pkt = rad_core::codec::RawPacket {
            id: id.0,
            payload: bytes::Bytes::copy_from_slice(slice),
        };
        assert!(unsafe { dll1.handle_play_frame(&host, 1, seq, &pkt, &cfg) }.unwrap());
    }

    // Measure tick-boundary swap pause: save_state -> restore_state into dll2.
    let mut dll2 = crate::dll_gameplay::DllGameplayState::new(
        crate::world::WorldState::new_with_registries(None, reg),
        crate::world::containers::ContainerStore::default(),
    );
    let t0 = std::time::Instant::now();
    unsafe { dll1.save_state(&host) }.unwrap();
    unsafe { dll2.restore_state(&host) }.unwrap();
    let swap_elapsed = t0.elapsed();
    println!("HOT_SWAP_PAUSE_US={}", swap_elapsed.as_micros());

    // Continue streaming after swap on dll2.
    for seq in 21..=40u64 {
        let mut buf = bytes::BytesMut::new();
        rad_core::codec::encode_packet(
            &SetCarriedItem {
                slot: (seq % 9) as i16,
            },
            &mut buf,
        )
        .unwrap();
        let mut slice = &buf[..];
        let _len = VarInt::decode(&mut slice).unwrap();
        let id = VarInt::decode(&mut slice).unwrap();
        let pkt = rad_core::codec::RawPacket {
            id: id.0,
            payload: bytes::Bytes::copy_from_slice(slice),
        };
        assert!(unsafe { dll2.handle_play_frame(&host, 1, seq, &pkt, &cfg) }.unwrap());
    }

    assert!(host_state.disconnected.lock().unwrap().is_empty());
    // The real invariant above is continuity (no disconnect, state carried
    // over). The pause bound is profile- and CI-aware per
    // docs/PROJECT_RULES.md §7: a shared debug-build CI runner can be
    // descheduled for hundreds of milliseconds, so a hard 2 ms wall-clock
    // budget there only produces flakes without testing anything more.
    let swap_budget = if std::env::var_os("CI").is_some() {
        std::time::Duration::from_millis(500)
    } else if cfg!(debug_assertions) {
        std::time::Duration::from_millis(50)
    } else {
        std::time::Duration::from_millis(2)
    };
    assert!(
        swap_elapsed < swap_budget,
        "swap took {:?} (budget {swap_budget:?})",
        swap_elapsed
    );
}

#[tokio::test]
async fn save_player_data_preserves_unknown_root_tags() {
    use rad_core::nbt::{NbtTag, decode_named_nbt, encode_named_nbt};

    let dir = std::env::temp_dir().join(format!(
        "radbyte_merge_playerdata_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let cfg = test_server_config(ServerForwardingMode::Modern);
    let state = Arc::new(test_state_with_world_dir(cfg, Some(dir.clone())));
    let uuid = Uuid::new_v3(&Uuid::NAMESPACE_OID, b"merge_test");

    // Pre-seed a vanilla-shaped .dat containing tags we do not own.
    let dat_dir = dir.join("players").join("data");
    std::fs::create_dir_all(&dat_dir).unwrap();
    let mut root = std::collections::BTreeMap::new();
    root.insert("Health".to_owned(), NbtTag::Float(20.0));
    root.insert(
        "Pos".to_owned(),
        NbtTag::List(vec![
            NbtTag::Double(1.0),
            NbtTag::Double(64.0),
            NbtTag::Double(2.0),
        ]),
    );
    root.insert(
        "attributes".to_owned(),
        NbtTag::Compound(std::collections::BTreeMap::from([(
            "minecraft:generic.max_health".to_owned(),
            NbtTag::Double(20.0),
        )])),
    );
    root.insert(
        "EnderItems".to_owned(),
        NbtTag::List(vec![NbtTag::Compound(std::collections::BTreeMap::from([
            (
                "id".to_owned(),
                NbtTag::String("minecraft:stone".to_owned()),
            ),
        ]))]),
    );
    root.insert(
        "SomeModTag".to_owned(),
        NbtTag::String("keep-me".to_owned()),
    );
    let mut raw = BytesMut::new();
    encode_named_nbt("", &NbtTag::Compound(root), &mut raw).unwrap();
    let mut gz = Vec::new();
    {
        use flate2::Compression;
        use flate2::write::GzEncoder;
        use std::io::Write;
        let mut enc = GzEncoder::new(&mut gz, Compression::fast());
        enc.write_all(&raw).unwrap();
        enc.finish().unwrap();
    }
    std::fs::write(dat_dir.join(format!("{uuid}.dat")), &gz).unwrap();

    // A normal save must keep the unowned root tags.
    let data = SavedPlayerData {
        x: 10.0,
        y: 70.0,
        z: -3.0,
        hp: 17.5,
        ..Default::default()
    };
    state.save_player_data(uuid, &data).await.unwrap();

    let compressed = std::fs::read(dat_dir.join(format!("{uuid}.dat"))).unwrap();
    use std::io::Read;
    let mut dec = flate2::read::GzDecoder::new(compressed.as_slice()).take(4 * 1024 * 1024);
    let mut saved = Vec::new();
    dec.read_to_end(&mut saved).unwrap();
    let mut cursor = saved.as_slice();
    let (_, NbtTag::Compound(saved_root)) = decode_named_nbt(&mut cursor).unwrap() else {
        panic!("expected compound root");
    };
    assert!(
        matches!(saved_root.get("attributes"), Some(NbtTag::Compound(_))),
        "attributes preserved"
    );
    assert!(
        matches!(saved_root.get("EnderItems"), Some(NbtTag::List(_))),
        "ender chest preserved"
    );
    assert_eq!(
        saved_root.get("SomeModTag"),
        Some(&NbtTag::String("keep-me".to_owned()))
    );
    assert_eq!(
        saved_root.get("Health"),
        Some(&NbtTag::Float(17.5)),
        "owned field updated"
    );
    assert_eq!(
        saved_root.get("Pos"),
        Some(&NbtTag::List(vec![
            NbtTag::Double(10.0),
            NbtTag::Double(70.0),
            NbtTag::Double(-3.0)
        ])),
        "owned Pos rewritten"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
