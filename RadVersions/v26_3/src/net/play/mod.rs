//! Play-state packet loop, movement validation, and world interactions.

mod containers;
pub(super) mod merchant;
mod mining;
mod use_item_on;

use super::play_helpers::{
    ChunkStream, ChunkStreamerHandle, ChunkSyncRequest, block_state_to_pick_item_id,
    initial_chunk_waves, is_spawn_protected, resolve_new_spawn_position, resolve_saved_y,
    surface_ground_y, sync_player_inventory,
};
use super::*;

/// Dead or spectator actors must not attack, feed, drop, or swap offhand
/// (plan 6.6). Same predicate mining uses (`dead || mode == 3`, where
/// mode 3 is spectator); a missing session is treated as inactive,
/// matching mining's `(true, ...)` default.
fn actor_inactive(dead: bool, game_mode: u8) -> bool {
    dead || game_mode == 3
}

/// Eye offset above the feet position for interaction reach (plan 6.2).
const EYE_HEIGHT: f64 = 1.62;

/// Vanilla interaction reach (plan 6.2): creative (mode 1) reaches 5.0
/// blocks; survival/adventure/spectator use 3.0. Measured from the eye to
/// the closest point of the target AABB (reach-to-face model), not to the
/// block/entity center.
fn interaction_reach(game_mode: u8) -> f64 {
    if game_mode == 1 { 5.0 } else { 3.0 }
}

/// Player melee attack cooldown (ticks) for the held item, from vanilla
/// attack speeds (sword 1.6/s, axe 1.0/s, pickaxe 1.2/s, shovel 1.0/s,
/// hoe 2.0/s, bare hand/other 4.0/s). Creative players are exempt at
/// the call site. The clock is the entity-manager tick, which advances
/// with the world tick in production and with manual tick steps in
/// tests — together with mob hurt immunity (10 ticks) this paces
/// follow-up hits so they land only after immunity expires.
fn player_attack_cooldown_ticks(
    held_item_id: i32,
    registries: &crate::registries::Version26_3Registries,
) -> u64 {
    let name = registries.item_name_by_id(held_item_id).unwrap_or("");
    let speed: f32 = if name.ends_with("_sword") {
        1.6
    } else if name.ends_with("_axe") {
        1.0
    } else if name.ends_with("_pickaxe") {
        1.2
    } else if name.ends_with("_shovel") {
        1.0
    } else if name.ends_with("_hoe") {
        2.0
    } else {
        4.0
    };
    (20.0 / speed).ceil() as u64
}

/// Unit look vector from yaw/pitch degrees (same convention as item drops).
fn look_direction(yaw_deg: f32, pitch_deg: f32) -> [f64; 3] {
    let yaw = f64::from(yaw_deg).to_radians();
    let pitch = f64::from(pitch_deg).to_radians();
    [
        -yaw.sin() * pitch.cos(),
        -pitch.sin(),
        yaw.cos() * pitch.cos(),
    ]
}

fn closest_point_on_box(point: [f64; 3], min: [f64; 3], max: [f64; 3]) -> [f64; 3] {
    [
        point[0].clamp(min[0], max[0]),
        point[1].clamp(min[1], max[1]),
        point[2].clamp(min[2], max[2]),
    ]
}

/// Full-block AABB bounds `[min, max]` for block cell `(x, y, z)`.
fn block_box_bounds(x: i32, y: i32, z: i32) -> ([f64; 3], [f64; 3]) {
    (
        [f64::from(x), f64::from(y), f64::from(z)],
        [f64::from(x) + 1.0, f64::from(y) + 1.0, f64::from(z) + 1.0],
    )
}

/// Entity AABB bounds `[min, max]` centered on `(x, z)` with base at `y`.
fn entity_box_bounds(x: f64, y: f64, z: f64, half_width: f64, height: f64) -> ([f64; 3], [f64; 3]) {
    (
        [x - half_width, y, z - half_width],
        [x + half_width, y + height, z + half_width],
    )
}

/// Reach + look predicate shared by block/entity interactions (plan 6.2).
///
/// This is deliberately *not* a strict crosshair raycast (no voxel
/// raycast helper exists in the codebase, and automated clients send
/// interactions without a preceding rotation packet): the target AABB
/// must be within mode reach of the eye, and its closest point must not
/// lie behind the eye plane (`dot(closest - eye, look) >= 0`; targets
/// exactly perpendicular to or containing the eye pass, so a rotation
/// packet landing a tick after an interact packet cannot cause false
/// rejects). Walls are handled separately by [`interaction_los_blocked`],
/// which samples the eye-to-closest-point segment against solid cells.
fn interaction_in_reach(
    eye: [f64; 3],
    look: [f64; 3],
    min: [f64; 3],
    max: [f64; 3],
    game_mode: u8,
) -> bool {
    let closest = closest_point_on_box(eye, min, max);
    let to = [
        closest[0] - eye[0],
        closest[1] - eye[1],
        closest[2] - eye[2],
    ];
    let reach = interaction_reach(game_mode);
    to[0] * to[0] + to[1] * to[1] + to[2] * to[2] <= reach * reach
        && to[0] * look[0] + to[1] * look[1] + to[2] * look[2] >= 0.0
}

/// Returns `true` when any interior sample of segment `from -> to` lands
/// in a blocking cell. The eye cell and `exclude` cell never block, and
/// the endpoint itself is not sampled.
fn segment_crosses_blocking<F: Fn(i32, i32, i32) -> bool>(
    from: [f64; 3],
    to: [f64; 3],
    exclude: Option<(i32, i32, i32)>,
    is_blocking: F,
) -> bool {
    let dist =
        ((to[0] - from[0]).powi(2) + (to[1] - from[1]).powi(2) + (to[2] - from[2]).powi(2)).sqrt();
    let steps = (dist / 0.1).ceil().max(1.0) as i32;
    let eye_cell = (
        from[0].floor() as i32,
        from[1].floor() as i32,
        from[2].floor() as i32,
    );
    for step in 1..steps {
        let t = f64::from(step) / f64::from(steps);
        let cell = (
            (from[0] + (to[0] - from[0]) * t).floor() as i32,
            (from[1] + (to[1] - from[1]) * t).floor() as i32,
            (from[2] + (to[2] - from[2]) * t).floor() as i32,
        );
        if Some(cell) == exclude || cell == eye_cell {
            continue;
        }
        if is_blocking(cell.0, cell.1, cell.2) {
            return true;
        }
    }
    false
}

/// Line-of-sight check for [`interaction_in_reach`]: samples the segment
/// from the eye to the target AABB's closest point and reports whether a
/// solid collision cell (air/fluids never block; `exclude` is the target
/// block cell for block interactions) intervenes. Uses a world *read*
/// lock with cached chunks only (no generation), so callers must not
/// hold the world lock; at most ~50 samples for creative reach.
fn interaction_los_blocked(
    state: &ServerState,
    dim: crate::world::worldgen::DimensionId,
    eye: [f64; 3],
    min: [f64; 3],
    max: [f64; 3],
    exclude: Option<(i32, i32, i32)>,
) -> bool {
    let closest = closest_point_on_box(eye, min, max);
    let world = state.world.read();
    let registries = &state.registries;
    segment_crosses_blocking(eye, closest, exclude, |x, y, z| {
        let block_state = world.cached_block_in(dim, x, y, z).unwrap_or(0);
        !registries.is_air_state(block_state)
            && !registries.is_fluid_state(block_state)
            && crate::world::physics::block_collision_boxes_with(
                block_state,
                registries.provider().as_ref(),
            )
            .is_none_or(|boxes| !boxes.is_empty())
    })
}

/// Re-verifies ban/whitelist at play registration (plan 2.13), mirroring
/// the login-time checks in `net/login.rs`. Returns `(is_op, deny_reason)`.
/// Untrusted identities get the generic reason (plan 2.9); trusted ones
/// keep the specific vanilla message. The caller must hold the access
/// read guard across the players-lock insert so a ban applied during
/// Configuration cannot slip between this check and registration.
fn registration_access_recheck(
    access: &AccessControl,
    username: &str,
    player_uuid: Uuid,
    trusted: bool,
    is_config_admin: bool,
) -> (bool, Option<&'static str>) {
    let perm_level = if is_config_admin {
        4
    } else {
        access.op_level_for_identity(username, Some(player_uuid), trusted)
    };
    let is_op = perm_level > 0;
    let specific_reason = if access.is_banned(username) {
        Some("You are banned from this server.")
    } else if !access.is_allowed_by_whitelist_identity(username, Some(player_uuid), is_op, trusted)
    {
        Some("You are not white-listed on this server!")
    } else {
        None
    };
    let deny_reason = specific_reason.map(|reason| {
        if trusted {
            reason
        } else {
            super::LOGIN_FAILED_REASON
        }
    });
    (is_op, deny_reason)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_play(
    stream: TcpStream,
    mut read_buf: BytesMut,
    peer_addr: SocketAddr,
    player_uuid: Uuid,
    username: String,
    properties: Vec<GameProfileProperty>,
    client_view_distance: Option<i32>,
    state: Arc<ServerState>,
    login_permit: Option<tokio::sync::OwnedSemaphorePermit>,
) {
    let cfg = &state.config;
    let mut effective_view_distance = client_view_distance
        .unwrap_or(cfg.view_distance)
        .clamp(2, cfg.view_distance);
    let entity_id = state.next_entity_id.fetch_add(1, Ordering::Relaxed);
    let (mut reader, mut writer) = stream.into_split();
    let (tx, mut rx, mut cancel_rx) = outbound_channel(4096, MAX_PLAYER_OUTBOUND_BYTES);

    let mut writer_cancel = cancel_rx.clone();
    let writer_tx = tx.clone();
    // Queued bytes are uncompressed frames (plan 8.9); this session's
    // writer is the single place that knows compression is active for
    // the connection (its `SetCompression` was sent during login), so it
    // reframes each queued batch with the server-wide threshold before
    // writing. Shared broadcast bytes are therefore reframed per writer.
    let writer_threshold = cfg.compression_config().map(|c| c.threshold);
    let writer_task = tokio::spawn(async move {
        loop {
            let maybe_bytes = tokio::select! {
                biased;
                _ = async { let _ = writer_cancel.wait_for(|&c| c).await; } => None,
                b = rx.recv() => b,
            };
            let Some(bytes) = maybe_bytes else {
                break;
            };
            let Some(wire_bytes) = reframe_bytes_with_compression(&bytes, writer_threshold) else {
                warn!(
                    queued_len = bytes.len(),
                    "outbound queue held non-frame bytes; disconnecting session"
                );
                writer_tx.disconnect();
                break;
            };
            match tokio::time::timeout(Duration::from_secs(10), writer.write_all(&wire_bytes)).await
            {
                Ok(Ok(())) => {}
                _ => {
                    writer_tx.disconnect();
                    break;
                }
            }
        }
    });

    // Legacy alias: offline UUIDs issued before the vanilla MD5-only
    // derivation used UUIDv3/DNS; fall back to those files when the
    // current UUID has no saved data.
    let legacy_uuid = Uuid::new_v3(
        &Uuid::NAMESPACE_DNS,
        format!("OfflinePlayer:{username}").as_bytes(),
    );
    let saved = state
        .load_player_data_with_legacy(player_uuid, legacy_uuid)
        .await;
    if let Some(ref s) = saved {
        // `or_insert`: a duplicate login racing a live session must not
        // clobber the live session's dimension/stats with stale saves.
        state
            .player_dimensions
            .write()
            .entry(player_uuid)
            .or_insert(s.dimension);
        state
            .player_stats
            .write()
            .entry(player_uuid)
            .or_insert(s.stats);
        if let Some(bed) = s.bed_spawn
            && bed.dimension == crate::world::worldgen::DimensionId::Overworld
        {
            state
                .bed_spawns
                .write()
                .entry(player_uuid)
                .or_insert((bed.x, bed.y, bed.z));
        }
        state
            .advancements
            .write()
            .entry(player_uuid)
            .or_insert_with(|| {
                crate::gameplay::advancements::AdvancementTracker::from_persisted(
                    &s.advancements,
                    &s.advancement_progress,
                )
            });
    }
    let mut init_x = saved.as_ref().map_or(cfg.spawn_x, |s| s.x);
    let mut init_y = saved.as_ref().map_or(cfg.spawn_y, |s| s.y);
    let mut init_z = saved.as_ref().map_or(cfg.spawn_z, |s| s.z);
    let init_yaw = saved.as_ref().map_or(0.0, |s| s.yaw);
    let init_pitch = saved.as_ref().map_or(0.0, |s| s.pitch);
    let init_hp = saved.as_ref().map_or(20.0, |s| s.hp);
    let init_food = saved.as_ref().map_or(20, |s| s.food);
    let init_sat = saved.as_ref().map_or(5.0, |s| s.saturation);
    let init_mode = if cfg.force_gamemode {
        cfg.game_mode
    } else {
        saved.as_ref().map_or(cfg.game_mode, |s| s.game_mode)
    };
    let init_dim = saved
        .as_ref()
        .map_or(crate::world::worldgen::DimensionId::Overworld, |s| {
            s.dimension
        });

    // Resolve a safe spawn Y against the actual terrain before any position
    // packet is sent: the configured spawn_y may be below the surface (new
    // players would suffocate inside blocks), and a saved position may have
    // been recorded while the feet/head were inside solid blocks. New
    // players always enter in the Overworld, so the dry-ground search runs
    // there; returning players keep their X/Z and only get lifted out of
    // solid blocks at the same column.
    let mut default_spawn_pos =
        BlockPos::new(cfg.spawn_x as i32, cfg.spawn_y as i32, cfg.spawn_z as i32);
    if saved.is_none() {
        let (safe_x, safe_y, safe_z) =
            resolve_new_spawn_position(&state, init_dim, cfg.spawn_x, cfg.spawn_y, cfg.spawn_z);
        init_x = safe_x;
        init_y = safe_y;
        init_z = safe_z;
        default_spawn_pos = BlockPos::new(
            safe_x.floor() as i32,
            safe_y.floor() as i32,
            safe_z.floor() as i32,
        );
    } else {
        init_y = resolve_saved_y(&state, init_dim, init_x, init_y, init_z);
        if let Some(top) = surface_ground_y(
            &state,
            init_dim,
            cfg.spawn_x.floor() as i32,
            cfg.spawn_z.floor() as i32,
        ) {
            default_spawn_pos = BlockPos::new(cfg.spawn_x as i32, top + 1, cfg.spawn_z as i32);
        }
    }

    let spawn_cx = (init_x / 16.0).floor() as i32;
    let spawn_cz = (init_z / 16.0).floor() as i32;

    // 1. Initial Play login + chunk streaming + spawn
    let mut init_batch = BytesMut::with_capacity(8192);
    let play_login = PlayLogin {
        entity_id,
        is_hardcore: cfg.hardcore,
        dimension_names: vec![
            "minecraft:overworld".into(),
            "minecraft:the_nether".into(),
            "minecraft:the_end".into(),
        ],
        max_players: VarInt(cfg.max_players),
        view_distance: VarInt(effective_view_distance),
        simulation_distance: VarInt(cfg.simulation_distance),
        reduced_debug_info: false,
        enable_respawn_screen: true,
        do_limited_crafting: false,
        dimension_type: VarInt(init_dim.type_id()),
        dimension_name: init_dim.resource_name().into(),
        hashed_seed: 0,
        game_mode: init_mode,
        previous_game_mode: -1,
        is_debug: false,
        is_flat: !cfg.world_type.eq_ignore_ascii_case("seeded")
            && !state
                .world
                .read()
                .world_dir()
                .is_some_and(|d| d.join("dimensions").is_dir()),
        portal_cooldown: VarInt(0),
        sea_level: VarInt(64),
        online_mode: false,
        enforces_secure_chat: false,
    };
    if encode_packet(&play_login, &mut init_batch).is_err() {
        writer_task.abort();
        return;
    }
    let _ = encode_packet(
        &SetChunkCacheRadius {
            view_distance: VarInt(effective_view_distance),
        },
        &mut init_batch,
    );
    let _ = encode_packet(
        &SetChunkCacheCenter {
            chunk_x: VarInt(spawn_cx),
            chunk_z: VarInt(spawn_cz),
        },
        &mut init_batch,
    );
    let _ = encode_packet(
        &SetDefaultSpawnPosition {
            dimension_name: init_dim.resource_name().into(),
            location: default_spawn_pos,
            yaw: 0.0,
            pitch: 0.0,
        },
        &mut init_batch,
    );
    let (game_time, day_time) = state.sync_level_time().await;
    let _ = encode_packet(
        &rad_core::packet::play::SetTime::overworld(game_time, day_time, 1.0),
        &mut init_batch,
    );
    let _ = encode_packet(
        &GameEvent {
            event: GameEvent::START_WAITING_FOR_CHUNKS,
            value: 0.0,
        },
        &mut init_batch,
    );
    let _ = encode_packet(
        &rad_core::packet::play::PlayerAbilities::for_game_mode(init_mode),
        &mut init_batch,
    );

    let mut inventory = PlayerInventory::new_with_registries(Arc::clone(&state.registries));
    inventory.set_recipes(crate::gameplay::inventory::registry::RecipeRegistry::load_best_cached());
    let mut open_chest_pos: Option<(crate::world::worldgen::DimensionId, i32, i32, i32)> = None;
    let mut open_furnace_pos: Option<(crate::world::worldgen::DimensionId, i32, i32, i32)> = None;
    let mut open_merchant: Option<merchant::MerchantSession> = None;
    let mut _anvil_rename: Option<String> = None;
    let mut last_projectile_tick: Option<u64> = None;
    let mut last_attack_tick: Option<u64> = None;
    inventory.custom_recipes = state.recipes.read().clone();
    if let Some(ref s) = saved {
        if !s.inventory.is_empty() {
            for (idx, saved_slot) in s.inventory.iter().enumerate().take(inventory.slots.len()) {
                inventory.slots[idx] = rad_core::packet::play::SimpleSlot {
                    count: saved_slot.count,
                    item_id: saved_slot.item_id,
                };
                inventory.slot_components[idx] = saved_slot.components.clone();
            }
        }
        inventory.set_selected_hotbar(i16::from(s.selected_hotbar));
    }
    let inventory = Arc::new(std::sync::Mutex::new(inventory));
    state
        .live_inventories
        .write()
        .insert(entity_id, Arc::clone(&inventory));
    let perm_level = state.permission_level(&username, Some(player_uuid)).await;
    let _ = encode_packet(
        &PermissionEvent {
            entity_id,
            level: perm_level,
        },
        &mut init_batch,
    );
    let _ = encode_packet(
        &commands::build_declare_commands_for_level(perm_level),
        &mut init_batch,
    );
    {
        let inv_guard = lock_or_recover(&inventory);
        let _ = encode_packet(
            &inv_guard.to_container_set_content_stacks(),
            &mut init_batch,
        );
        let _ = encode_packet(
            &SetHeldSlot {
                slot: VarInt(i32::from(inv_guard.selected_hotbar)),
            },
            &mut init_batch,
        );
    }
    let init_xp = saved
        .as_ref()
        .map_or_else(crate::gameplay::xp::PlayerXpState::default, |s| {
            crate::gameplay::xp::PlayerXpState::from_parts(s.xp_level, s.xp_progress, s.total_xp)
        });
    let _ = encode_packet(
        &SetHealth {
            health: init_hp,
            food: VarInt(init_food),
            food_saturation: init_sat,
        },
        &mut init_batch,
    );
    let _ = encode_packet(&init_xp.as_packet(), &mut init_batch);
    let _ = encode_packet(
        &SynchronizePlayerPosition {
            teleport_id: VarInt(1),
            x: init_x,
            y: init_y,
            z: init_z,
            vx: 0.0,
            vy: 0.0,
            vz: 0.0,
            yaw: init_yaw,
            pitch: init_pitch,
            flags: 0,
        },
        &mut init_batch,
    );

    let _ = tx.try_send(init_batch.freeze());

    let mut loaded_chunks: HashSet<(i32, i32)> = HashSet::new();
    {
        // Only the immediate neighbourhood streams synchronously here (before
        // the first post-login frame is read). The remaining view-distance
        // area is owned by the background chunk streamer below, which derives
        // it from the same center/view-distance desired state.
        let immediate_r = effective_view_distance.min(4);
        let all_coords = chunks_in_radius(spawn_cx, spawn_cz, effective_view_distance);
        let mut immediate_coords = Vec::new();
        for (cx, cz) in all_coords {
            if (cx - spawn_cx).abs().max((cz - spawn_cz).abs()) <= immediate_r {
                immediate_coords.push((cx, cz));
            }
        }
        state
            .ensure_chunks_extras_loaded(init_dim, &immediate_coords)
            .await;
        // Generate in waves without the world lock: a small nearest-first
        // first wave so the player can appear, then bounded waves. Packets are
        // only encoded once their planned neighbours exist.
        let mut stream = ChunkStream::new(&state, init_dim, &immediate_coords);
        for wave in initial_chunk_waves(&immediate_coords) {
            stream.generate_wave_async(&state, wave).await;
            let mut chunks_buf = BytesMut::with_capacity(wave.len() * 4096);
            let encoded = stream.encode_ready(&state, &mut chunks_buf);
            if encoded > 0 {
                // ChunkBatch framing: wrap chunks with start/finish markers for client flow control.
                // The client can now batch-apply chunks for instant join experience.
                let mut chunk_batch = BytesMut::with_capacity(chunks_buf.len() + 16);
                let _ = encode_packet(&rad_core::packet::play::ChunkBatchStart, &mut chunk_batch);
                chunk_batch.extend_from_slice(&chunks_buf);
                let _ = encode_packet(
                    &rad_core::packet::play::ChunkBatchFinished {
                        batch_size: VarInt(encoded as i32),
                    },
                    &mut chunk_batch,
                );
                if !tx.send_wait(chunk_batch.freeze()).await {
                    info!(
                        %peer_addr,
                        %username,
                        reason = "outbound_closed_during_initial_chunks",
                        "player disconnected before completing join"
                    );
                    writer_task.abort();
                    return;
                }
            }
            tokio::task::yield_now().await;
        }
        loaded_chunks.extend(stream.sent_chunks());
    }

    // 2. Register player & sync tab-list / existing players before join hook
    let (inv_snapshot, selected_hotbar) = {
        let inv_guard = lock_or_recover(&inventory);
        let snap = inv_guard
            .slots
            .iter()
            .zip(inv_guard.slot_components.iter())
            .map(|(s, c)| SavedSlot {
                count: s.count,
                item_id: s.item_id,
                components: c.clone(),
            })
            .collect();
        (snap, inv_guard.selected_hotbar)
    };
    let (chest_sync_tx, mut chest_sync_rx) = tokio::sync::mpsc::unbounded_channel();
    let session = PlayerSession {
        entity_id,
        uuid: player_uuid,
        username: username.clone(),
        properties: properties.clone(),
        x: init_x,
        y: init_y,
        z: init_z,
        yaw: init_yaw,
        pitch: init_pitch,
        hp: init_hp,
        food: init_food,
        saturation: init_sat,
        xp: init_xp,
        on_ground: true,
        fall_start_y: None,
        dead: init_hp <= 0.0,
        game_mode: init_mode,
        dimension: init_dim,
        inventory: inv_snapshot,
        selected_hotbar,
        open_chest: None,
        chest_sync_tx: Some(chest_sync_tx),
        pending_teleport_id: Some(1),
        pending_keep_alive: None,
        pending_chunks: std::collections::VecDeque::new(),
        last_activity: AtomicU64::new(epoch_secs_now()),
        tx: tx.clone(),
        chunk_batch_state: ChunkBatchState::default(),
    };

    {
        let mut ent_batch = BytesMut::with_capacity(4096);
        let max_chunk_dist = cfg.view_distance.max(1);
        {
            let entities = state.entities.read();
            for mob in entities.mobs_in_dimension(init_dim) {
                let mcx = (mob.x.floor() as i32).div_euclid(16);
                let mcz = (mob.z.floor() as i32).div_euclid(16);
                if (mcx - spawn_cx).abs() <= max_chunk_dist
                    && (mcz - spawn_cz).abs() <= max_chunk_dist
                {
                    let _ = encode_packet(
                        &mob.to_spawn_packet_with(&state.registries.entities),
                        &mut ent_batch,
                    );
                }
            }
            for item in entities.dropped_items_in_dimension(init_dim) {
                let icx = (item.x.floor() as i32).div_euclid(16);
                let icz = (item.z.floor() as i32).div_euclid(16);
                if (icx - spawn_cx).abs() <= max_chunk_dist
                    && (icz - spawn_cz).abs() <= max_chunk_dist
                {
                    let _ = encode_packet(
                        &item.to_spawn_packet_with(&state.registries.entities),
                        &mut ent_batch,
                    );
                    let _ = encode_packet(&item.to_metadata_packet(), &mut ent_batch);
                }
            }
        } // entities guard dropped here
        if !ent_batch.is_empty() && !tx.send_wait(ent_batch.freeze()).await {
            writer_task.abort();
            return;
        }
    }

    // Atomic registration claim computed under the players write lock
    // below: login-time checks alone are TOCTOU (concurrent logins can
    // both pass during the configuration phase).
    //
    // Plan 2.13: re-verify ban/whitelist here too — a ban applied during
    // Configuration must block registration. The access read guard is
    // held across the players insert (lock order access -> players,
    // matching `enforce_whitelist_online`), so a concurrent ban writer
    // cannot slip between the recheck and the insert.
    let max_players = usize::try_from(cfg.max_players).unwrap_or(usize::MAX);
    let mut registration_reject: Option<&'static str> = None;

    // Snapshot-then-encode (plan 8.16): minimal clones of the existing
    // players are taken under `players.read()`, every tab-list/spawn packet
    // is encoded with no players lock held, and the registration claim is
    // rechecked atomically under `access -> players` at insert time below.
    // Sends happen after the insert, in the original per-recipient order
    // (existing spawns then the full tab list to the newcomer; newcomer
    // info then newcomer spawn to each existing player).
    struct JoinTarget {
        entity_id: i32,
        dimension: crate::world::worldgen::DimensionId,
        tx: OutboundSender,
        spawn_uuid: Uuid,
        x: f64,
        y: f64,
        z: f64,
        yaw: f32,
        pitch: f32,
    }
    fn snapshot_existing_players(
        players: &FxHashMap<i32, PlayerSession>,
    ) -> (Vec<PlayerInfoAddEntry>, Vec<JoinTarget>) {
        let mut entries = Vec::with_capacity(players.len());
        let mut targets = Vec::with_capacity(players.len());
        for other in players.values() {
            entries.push(PlayerInfoAddEntry {
                uuid: other.uuid,
                name: other.username.clone(),
                properties: other.properties.clone(),
                game_mode: VarInt(i32::from(other.game_mode)),
                listed: true,
                latency: VarInt(0),
            });
            targets.push(JoinTarget {
                entity_id: other.entity_id,
                dimension: other.dimension,
                tx: other.tx.clone(),
                spawn_uuid: other.uuid,
                x: other.x,
                y: other.y,
                z: other.z,
                yaw: other.yaw,
                pitch: other.pitch,
            });
        }
        (entries, targets)
    }
    fn encode_join_spawn(
        state: &ServerState,
        target: &JoinTarget,
        init_dim: crate::world::worldgen::DimensionId,
    ) -> Option<Bytes> {
        if target.dimension != init_dim {
            return None;
        }
        encode_to_bytes(&SpawnEntity {
            entity_id: VarInt(target.entity_id),
            uuid: target.spawn_uuid,
            entity_type: VarInt(state.registries.entities.player),
            x: target.x,
            y: target.y,
            z: target.z,
            velocity: LpVec3::ZERO,
            pitch: deg_to_angle(target.pitch),
            yaw: deg_to_angle(target.yaw),
            head_yaw: deg_to_angle(target.yaw),
            data: VarInt(0),
        })
        .ok()
    }

    let (mut existing_entries, existing_targets) = {
        let players = state.players.read();
        snapshot_existing_players(&players)
    };
    let existing_ids: std::collections::HashSet<i32> =
        existing_targets.iter().map(|t| t.entity_id).collect();
    let existing_spawn_bytes: Vec<Option<Bytes>> = existing_targets
        .iter()
        .map(|t| encode_join_spawn(&state, t, init_dim))
        .collect();
    existing_entries.push(PlayerInfoAddEntry {
        uuid: player_uuid,
        name: username.clone(),
        properties: properties.clone(),
        game_mode: VarInt(i32::from(init_mode)),
        listed: true,
        latency: VarInt(0),
    });
    let info_bytes = encode_to_bytes(&PlayerInfoUpdate {
        entries: existing_entries,
    })
    .ok();
    let newcomer_packets = match (
        encode_to_bytes(&PlayerInfoUpdate {
            entries: vec![PlayerInfoAddEntry {
                uuid: player_uuid,
                name: username.clone(),
                properties: properties.clone(),
                game_mode: VarInt(i32::from(init_mode)),
                listed: true,
                latency: VarInt(0),
            }],
        }),
        encode_to_bytes(&SpawnEntity {
            entity_id: VarInt(entity_id),
            uuid: player_uuid,
            entity_type: VarInt(state.registries.entities.player),
            x: init_x,
            y: init_y,
            z: init_z,
            velocity: LpVec3::ZERO,
            pitch: 0,
            yaw: 0,
            head_yaw: 0,
            data: VarInt(0),
        }),
    ) {
        (Ok(new_info), Ok(new_spawn)) => Some((new_info, new_spawn)),
        _ => None,
    };

    // Atomic registration claim: access recheck + duplicate/full checks +
    // insert under one `access -> players` acquisition, exactly as before,
    // so a rejected login never ghosts itself to existing clients.
    let (mut late_entries, mut late_targets) = (Vec::new(), Vec::new());
    {
        // Scoped so the non-Send access guard is dropped at the end of
        // this block (which contains no awaits) before any later await.
        let trusted = state.trusts_forwarded_identity();
        let is_config_admin = state.config.admins.contains(&username.to_ascii_lowercase());
        let access_guard = state.access.read();
        let (is_op, access_reject) = registration_access_recheck(
            &access_guard,
            &username,
            player_uuid,
            trusted,
            is_config_admin,
        );
        let mut players = state.players.write();
        if let Some(reason) = access_reject {
            registration_reject = Some(reason);
        } else if players.values().any(|p| p.uuid == player_uuid) {
            registration_reject = Some("A connection with this account is already on the server.");
        } else if players.len() >= max_players && !is_op {
            registration_reject = Some("The server is full!");
        }
        if registration_reject.is_none() {
            // Players who completed registration between the snapshot and
            // this claim are not in the pre-encoded packets; snapshot them
            // now (still under the write lock) so neither side ghosts the
            // other. Their own join cannot have seen this newcomer (not
            // yet inserted), so these sends cannot duplicate theirs.
            let (entries, targets) = snapshot_existing_players(&players);
            for (entry, target) in entries.into_iter().zip(targets) {
                if !existing_ids.contains(&target.entity_id) {
                    late_entries.push(entry);
                    late_targets.push(target);
                }
            }
            players.insert(entity_id, session);
        }
    }
    if registration_reject.is_none() {
        // Existing players to the newcomer, then newcomer to existing
        // players — same packets in the same per-recipient order as the
        // former under-lock sends. Late joiners (see above) follow in the
        // same pattern: their spawns/info to the newcomer, then the
        // newcomer's info/spawn to them.
        for spawn_bytes in existing_spawn_bytes.iter().flatten() {
            let _ = tx.try_send(spawn_bytes.clone());
        }
        let late_spawn_bytes: Vec<Option<Bytes>> = late_targets
            .iter()
            .map(|t| encode_join_spawn(&state, t, init_dim))
            .collect();
        for spawn_bytes in late_spawn_bytes.iter().flatten() {
            let _ = tx.try_send(spawn_bytes.clone());
        }
        if let Some(info_bytes) = &info_bytes {
            let _ = tx.try_send(info_bytes.clone());
        }
        if !late_entries.is_empty()
            && let Ok(extra_info) = encode_to_bytes(&PlayerInfoUpdate {
                entries: late_entries,
            })
        {
            let _ = tx.try_send(extra_info);
        }
        if let Some((new_info, new_spawn)) = &newcomer_packets {
            for target in existing_targets.iter().chain(late_targets.iter()) {
                let _ = target.tx.try_send(new_info.clone());
                if target.dimension == init_dim {
                    let _ = target.tx.try_send(new_spawn.clone());
                }
            }
        }
    }
    if let Some(reason) = registration_reject {
        warn!(%peer_addr, %username, %reason, "rejected duplicate/overflow play registration");
        // Undo spawn-time registrations (normal cleanup is skipped on
        // this early return). Dimension/stats are only removed when no
        // live session owns the UUID (duplicate case).
        state.live_inventories.write().remove(&entity_id);
        let has_live_duplicate = state.players.read().values().any(|p| p.uuid == player_uuid);
        if !has_live_duplicate {
            state.player_dimensions.write().remove(&player_uuid);
            state.player_stats.write().remove(&player_uuid);
        }
        let json_reason = TextComponent::text(reason)
            .to_json()
            .unwrap_or_else(|_| format!(r#"{{"text":"{reason}"}}"#));
        if let Ok(bytes) = encode_to_bytes(&PlayDisconnect {
            reason: rad_core::nbt::NbtTag::String(json_reason),
        }) {
            // Wait for the writer to flush the reason before aborting.
            let _ = tx.send_wait(bytes).await;
        }
        tx.disconnect();
        writer_task.abort();
        return;
    }

    // Plan 7.8: the login limiter permit bounded only the unfinished
    // login; registration is complete, so release it now instead of
    // holding it for the whole play session.
    drop(login_permit);

    // Dispatch join hook after player registration with loaded stats so teleport/kick actions apply.
    {
        let join_ctx = ServerPlayerContext {
            entity_id,
            username: username.clone(),
            x: init_x,
            y: init_y,
            z: init_z,
            hp: init_hp,
        };
        let join_actions = state.radons.read().dispatch_join(&join_ctx);
        state.execute_radon_actions(join_actions).await;
    }

    info!(%peer_addr, %username, entity_id, "player joined RadServer");
    state
        .broadcast_except(
            &SystemChatMessage {
                content: super::vanilla_text::player_joined(&username),
                overlay: false,
            },
            None,
        )
        .await;

    // Background chunk streamer for everything after the synchronous
    // immediate join streaming: the initial request streams the remaining
    // view-distance area, and movement/teleport/view-distance changes only
    // record a new desired center (latest wins) instead of awaiting
    // generation in this play task.
    let chunk_streamer = ChunkStreamerHandle::spawn(
        Arc::clone(&state),
        tx.clone(),
        ChunkSyncRequest {
            dim: init_dim,
            cx: spawn_cx,
            cz: spawn_cz,
            view_distance: effective_view_distance,
            force: false,
        },
        loaded_chunks,
    );

    let mut cur_x = init_x;
    let mut cur_y = init_y;
    let mut cur_z = init_z;
    let mut cur_yaw = init_yaw;
    let mut cur_pitch = init_pitch;
    let mut last_move_at = Instant::now();
    // Token-bucket movement credit, refilled by wall-clock elapsed between
    // position packets (see `MovementBudget`). Deliberately not reset on
    // teleport confirmation / snapback, which would refund the burst.
    let mut move_budget = rad_version::physics::MovementBudget::new();
    // Per-session play rate limits (plan 6.4), all generous vs. human play:
    // chat bursts 3 then 1 msg/0.5s (vanilla-like); commands burst 5 then
    // 2/s (typing plus short admin bursts); suggestions burst/refill 20/s
    // (a request per keystroke while typing fast is ~10/s).
    let mut chat_bucket = super::outbound::TokenBucket::new(3.0, 2.0);
    let mut command_bucket = super::outbound::TokenBucket::new(5.0, 2.0);
    let mut suggestions_bucket = super::outbound::TokenBucket::new(20.0, 20.0);
    let mut mining_target = mining::MiningAttempt::default();
    let disconnect_reason;

    loop {
        let mut sync_pos_opt = None;
        let frame_opt = tokio::select! {
            biased;
            _ = cancel_rx.wait_for(|&c| c) => {
                disconnect_reason = "cancelled_or_write_failed";
                break;
            }
            Some(sync_pos) = chest_sync_rx.recv() => {
                sync_pos_opt = Some(sync_pos);
                None
            }
            res = tokio::time::timeout(
                Duration::from_secs(cfg.play_read_timeout_secs),
                read_raw_frame_with_compression(
                    &mut reader,
                    &mut read_buf,
                    FrameLimits::play(cfg.max_packet_size),
                    cfg.compression_config(),
                ),
            ) => match res {
                Ok(Some(f)) => Some(f),
                Ok(None) => {
                    disconnect_reason = "client_eof_or_frame_error";
                    break;
                }
                Err(_) => {
                    disconnect_reason = "read_timeout";
                    break;
                }
            },
        };
        // Only frames the tick loop actually processes (currently
        // chunk-batch acknowledgements) are enqueued, with their real
        // payload. All other inbound traffic -- keep-alive, movement,
        // animation, chest-sync wakeups -- is handled synchronously below
        // and must not consume bounded tick-input capacity or stall this
        // loop when that queue is full.
        if let Some(frame) = &frame_opt
            && let Some(tick_input) = super::tick::inbound_frame_tick_input(entity_id as u64, frame)
            && state.play_dispatch.send(tick_input).await.is_err()
        {
            disconnect_reason = "tick_dispatch_closed";
            break;
        }
        let outcome: Option<_> = {
            let cfg = &state.config;
            let outcome = async {
                if let Some(sync_pos) = sync_pos_opt {
                    if open_chest_pos == Some(sync_pos) {
                        let mut containers = state.containers.write();
                        if let Some((cslots, ccomps)) = containers
                            .get_chest_and_components_mut_in(sync_pos.0, sync_pos.1, sync_pos.2, sync_pos.3)
                            && let Ok(bytes) = {
                                let inv_guard = lock_or_recover(&inventory);
                                encode_to_bytes(
                                    &inv_guard.to_chest_container_set_content_stacks(1, cslots, ccomps),
                                )
                            }
                        {
                            let _ = tx.try_send(bytes);
                        }
                    }
                    return Some(());
                }
                let frame = frame_opt?;

        // Plan 8.4: refresh activity under a read lock only — the stamp
        // itself is atomic, so no `players` write lock is needed here.
        if frame.id != KeepAliveServerbound::ID
            && frame.id != ConfirmTeleportation::ID
            && frame.id != MovePlayerStatusOnly::ID
            && let Some(p) = state.players.read().get(&entity_id)
        {
            p.touch_activity();
        }
        if frame.id == KeepAliveServerbound::ID {
            if let Ok(ka) = frame.decode_as::<KeepAliveServerbound>() {
                let mut players = state.players.write();
                if let Some(p) = players.get_mut(&entity_id) {
                    if let Some((expected, _)) = p.pending_keep_alive
                        && ka.id != expected
                    {
                        debug!(%username, expected, got = ka.id, "mismatched keep-alive id");
                        return None;
                    }
                    p.pending_keep_alive = None;
                }
                debug!(%username, id = ka.id, "server keep-alive ack");
            }
        } else if frame.id == ConfirmTeleportation::ID {
            if let Ok(tp) = frame.decode_as::<ConfirmTeleportation>() {
                let confirmed_pos = {
                    let mut players = state.players.write();
                    if let Some(p) = players.get_mut(&entity_id)
                        && p.pending_teleport_id == Some(tp.teleport_id.0)
                    {
                        p.pending_teleport_id = None;
                        cur_x = p.x;
                        cur_y = p.y;
                        cur_z = p.z;
                        cur_yaw = p.yaw;
                        cur_pitch = p.pitch;
                        Some((p.x, p.y, p.z, p.yaw, p.pitch, p.on_ground, p.dimension))
                    } else {
                        None
                    }
                };
                if let Some((px, py, pz, pyaw, ppitch, on_ground, cur_dim)) = confirmed_pos {
                    let new_cx = (px / 16.0).floor() as i32;
                    let new_cz = (pz / 16.0).floor() as i32;
                    chunk_streamer.request(ChunkSyncRequest {
                        dim: cur_dim,
                        cx: new_cx,
                        cz: new_cz,
                        view_distance: effective_view_distance,
                        force: false,
                    });
                    {
                            let bytes = encode_to_bytes(&rad_core::packet::play::TeleportEntity {
                                entity_id: VarInt(entity_id),
                                x: px,
                                y: py,
                                z: pz,
                                vx: 0.0,
                                vy: 0.0,
                                vz: 0.0,
                                yaw: pyaw,
                                pitch: ppitch,
                                flags: 0,
                                on_ground,
                            })
                            .unwrap();
                            state
                                .broadcast_bytes_in_dimension_except(cur_dim, bytes, Some(entity_id))
                                .await;
                        }
                }
            }
        } else if frame.id == MovePlayerPos::ID {
            if let Ok(mv) = frame.decode_as::<MovePlayerPos>() {
                let elapsed = last_move_at.elapsed().as_secs_f64();
                last_move_at = Instant::now();
                handle_player_move(
                    &state,
                    entity_id,
                    &tx,
                    &chunk_streamer,
                    &mut cur_x,
                    &mut cur_y,
                    &mut cur_z,
                    &mut cur_yaw,
                    &mut cur_pitch,
                    Some((mv.x, mv.y, mv.z)),
                    None,
                    elapsed,
                    &mut move_budget,
                    effective_view_distance,
                )
                .await;
            }
        } else if frame.id == MovePlayerPosRot::ID {
            if let Ok(mv) = frame.decode_as::<MovePlayerPosRot>() {
                let elapsed = last_move_at.elapsed().as_secs_f64();
                last_move_at = Instant::now();
                handle_player_move(
                    &state,
                    entity_id,
                    &tx,
                    &chunk_streamer,
                    &mut cur_x,
                    &mut cur_y,
                    &mut cur_z,
                    &mut cur_yaw,
                    &mut cur_pitch,
                    Some((mv.x, mv.y, mv.z)),
                    Some((mv.yaw, mv.pitch)),
                    elapsed,
                    &mut move_budget,
                    effective_view_distance,
                )
                .await;
            }
        } else if frame.id == MovePlayerRot::ID {
            if let Ok(mv) = frame.decode_as::<MovePlayerRot>() {
                // Rotation-only: no position to budget, and advancing
                // `last_move_at` here would steal elapsed time from the
                // next position packet's credit accrual.
                handle_player_move(
                    &state,
                    entity_id,
                    &tx,
                    &chunk_streamer,
                    &mut cur_x,
                    &mut cur_y,
                    &mut cur_z,
                    &mut cur_yaw,
                    &mut cur_pitch,
                    None,
                    Some((mv.yaw, mv.pitch)),
                    0.0,
                    &mut move_budget,
                    effective_view_distance,
                )
                .await;
            }
        } else if frame.id == MovePlayerStatusOnly::ID {
            if let Ok(_mv) = frame.decode_as::<MovePlayerStatusOnly>() {
                // Status-only: no position to budget; leave `last_move_at`
                // untouched so the next position packet accrues full credit.
                handle_player_move(
                    &state,
                    entity_id,
                    &tx,
                    &chunk_streamer,
                    &mut cur_x,
                    &mut cur_y,
                    &mut cur_z,
                    &mut cur_yaw,
                    &mut cur_pitch,
                    None,
                    None,
                    0.0,
                    &mut move_budget,
                    effective_view_distance,
                )
                .await;
            }
        } else if frame.id == 0x0E
            && let Some(vd) = decode_client_view_distance(&frame.payload)
        {
            if let Some(loc) = rad_core::i18n::decode_client_locale(&frame.payload) {
                let detected = rad_core::i18n::ClientLang::from_locale(&loc);
                let _ = detected;
            }
            let new_vd = vd.clamp(2, cfg.view_distance);
            if new_vd != effective_view_distance {
                effective_view_distance = new_vd;
                if let Ok(bytes) = encode_to_bytes(&SetChunkCacheRadius {
                    view_distance: VarInt(effective_view_distance),
                }) {
                    let _ = tx.try_send(bytes);
                }
                let cur_dim = state
                    .players
                    .read()
                    .get(&entity_id)
                    .map_or(init_dim, |p| p.dimension);
                chunk_streamer.request(ChunkSyncRequest {
                    dim: cur_dim,
                    cx: (cur_x / 16.0).floor() as i32,
                    cz: (cur_z / 16.0).floor() as i32,
                    view_distance: effective_view_distance,
                    force: true,
                });
            }
        } else if frame.id == rad_core::packet::play::Interact::ID {
            if let Ok(interact) = frame.decode_as::<rad_core::packet::play::Interact>() {
                let (cur_dim, game_mode, actor_dead) = {
                    let players = state.players.read();
                    players
                        .get(&entity_id)
                        .map_or(
                            (crate::world::worldgen::DimensionId::Overworld, 0, true),
                            |p| (p.dimension, p.game_mode, p.dead),
                        )
                };
                let slot_idx = if interact.hand.0 == 1 {
                    45usize
                } else {
                    36usize + usize::from(lock_or_recover(&inventory).selected_hotbar)
                };
                let held_id = lock_or_recover(&inventory).slots[slot_idx].item_id;
                // Villager right-click opens the merchant window (main
                // hand, not sneaking); feeding is skipped for villagers.
                let villager_opened = interact.hand.0 == 0
                    && !interact.sneaking
                    && !actor_inactive(actor_dead, game_mode)
                    && merchant::handle_villager_interact(
                        &state,
                        entity_id,
                        interact.entity_id.0,
                        cur_dim,
                        cur_x,
                        cur_y,
                        cur_z,
                        cur_yaw,
                        cur_pitch,
                        game_mode,
                        &inventory,
                        &tx,
                        &mut open_merchant,
                    );
                if !villager_opened
                    && held_id > 0
                    && !actor_inactive(actor_dead, game_mode)
                    && let Some(item_name) = state.registries.item_name_by_id(held_id)
                {
                    // Plan 6.2: mode reach (eye -> mob AABB) + not-behind
                    // look + LOS, evaluated on a read-lock snapshot before
                    // the entities write lock (no nested world lock).
                    let eye = [cur_x, cur_y + EYE_HEIGHT, cur_z];
                    let look = look_direction(cur_yaw, cur_pitch);
                    let mob_snapshot = {
                        let entities = state.entities.read();
                        entities
                            .get(interact.entity_id.0)
                            .filter(|mob| mob.dimension == cur_dim)
                            .map(|mob| (mob.x, mob.y, mob.z, mob.kind))
                    };
                    let los_clear = mob_snapshot.is_some_and(|(x, y, z, kind)| {
                        let (half_width, height) = kind.dimensions();
                        let (min, max) = entity_box_bounds(x, y, z, half_width, height);
                        interaction_in_reach(eye, look, min, max, game_mode)
                            && !interaction_los_blocked(&state, cur_dim, eye, min, max, None)
                    });
                    let fed = if los_clear {
                        let mut entities = state.entities.write();
                        match entities
                            .get(interact.entity_id.0)
                            .filter(|mob| mob.dimension == cur_dim)
                        {
                            Some(mob) => {
                                let (half_width, height) = mob.kind.dimensions();
                                let (min, max) =
                                    entity_box_bounds(mob.x, mob.y, mob.z, half_width, height);
                                if interaction_in_reach(eye, look, min, max, game_mode) {
                                    entities.try_feed_mob(interact.entity_id.0, item_name)
                                } else {
                                    false
                                }
                            }
                            None => false,
                        }
                    } else {
                        false
                    };
                    if fed && game_mode != 1 {
                        let (state_id, updated_slot) = {
                            let mut inv = lock_or_recover(&inventory);
                            inv.slots[slot_idx].count -= 1;
                            if inv.slots[slot_idx].count <= 0 {
                                inv.slots[slot_idx] = rad_core::packet::play::SimpleSlot::default();
                                inv.slot_components[slot_idx] = Default::default();
                            }
                            inv.state_id = inv.state_id.wrapping_add(1);
                            (inv.state_id, inv.slots[slot_idx])
                        };
                        if let Ok(bytes) =
                            encode_to_bytes(&rad_core::packet::play::ContainerSetSlot {
                                window_id: VarInt(0),
                                state_id: VarInt(state_id),
                                slot: slot_idx as i16,
                                item: updated_slot,
                            })
                        {
                            let _ = tx.try_send(bytes);
                        }
                    }
                }
            }
        } else if frame.id == Attack::ID {
            // Dead/spectator actors cannot attack (plan 6.6); covers both
            // the mob and PvP branches below.
            let (attacker_inactive, attacker_mode) = {
                let players = state.players.read();
                players.get(&entity_id).map_or((true, 0), |p| {
                    (actor_inactive(p.dead, p.game_mode), p.game_mode)
                })
            };
            let target_id = frame.decode_as::<Attack>().ok().map(|a| a.entity_id.0);
            // Attack cooldown gate (creative exempt): swings landing
            // before the held item's cooldown expires are ignored, so
            // follow-up hits pace against mob hurt immunity instead of
            // same-tick packet spam landing every hit.
            let attack_tick = state.entities.read().tick_number();
            let cooldown_ticks = player_attack_cooldown_ticks(
                lock_or_recover(&inventory).held_item().item_id,
                &state.registries,
            );
            let cooldown_ready = attacker_mode == 1
                || last_attack_tick
                    .is_none_or(|prev| attack_tick.saturating_sub(prev) >= cooldown_ticks);
            if cooldown_ready && !attacker_inactive {
                last_attack_tick = Some(attack_tick);
            }
            if !attacker_inactive
                && cooldown_ready
                && let Some(target_id) = target_id
            {
                let cur_dim = state
                    .players
                    .read()
                    .get(&entity_id)
                    .map_or(crate::world::worldgen::DimensionId::Overworld, |p| {
                        p.dimension
                    });
                let attack_dmg = crate::gameplay::inventory::tool_attack_damage_with(
                    lock_or_recover(&inventory).held_item().item_id,
                    &state.registries.items,
                );
                // Plan 6.2: mode reach (eye -> mob AABB) + not-behind look
                // + LOS on a read-lock snapshot, before the entities
                // write lock; reach/look is re-checked on the fresh
                // position inside the write lock. Knockback direction
                // stays feet-relative as before.
                let eye = [cur_x, cur_y + EYE_HEIGHT, cur_z];
                let look = look_direction(cur_yaw, cur_pitch);
                // End-crystal branch: crystals are owned by the dragon's
                // BossState (not EntityManager), so route the hit there
                // first. A destroyed crystal removes the entity for every
                // viewer and applies the simplified explosion to nearby
                // players in the same dimension.
                let crystal_handled = if let Some((_, crystal_outcome)) = {
                    let mut bosses = state.bosses.write();
                    crate::gameplay::vehicles_bosses::damage_end_crystal_in_bosses(
                        &mut bosses,
                        target_id,
                        attack_dmg,
                    )
                } {
                    if let Ok(bytes) = encode_to_bytes(&rad_core::packet::play::HurtAnimation {
                        entity_id: VarInt(target_id),
                        yaw: cur_yaw,
                    }) {
                        state
                            .broadcast_bytes_in_dimension_except(cur_dim, bytes, None)
                            .await;
                    }
                    if crystal_outcome.destroyed {
                        if let Ok(bytes) =
                            encode_to_bytes(&rad_core::packet::play::RemoveEntities {
                                entity_ids: vec![VarInt(target_id)],
                            })
                        {
                            state
                                .broadcast_bytes_in_dimension_except(cur_dim, bytes, None)
                                .await;
                        }
                        let blast = [
                            crystal_outcome.x,
                            crystal_outcome.y,
                            crystal_outcome.z,
                        ];
                        let victims: Vec<(i32, f64)> = {
                            let players = state.players.read();
                            players
                                .iter()
                                .filter(|(_, p)| p.dimension == cur_dim && !p.dead)
                                .filter_map(|(&pid, p)| {
                                    let d = ((p.x - blast[0]).powi(2)
                                        + (p.y - blast[1]).powi(2)
                                        + (p.z - blast[2]).powi(2))
                                    .sqrt();
                                    (d <= crystal_outcome.explosion_radius).then_some((pid, d))
                                })
                                .collect()
                        };
                        for (pid, dist) in victims {
                            let dmg = crate::gameplay::vehicles_bosses::end_crystal_explosion_damage(
                                dist,
                            );
                            if dmg > 0.0 {
                                let dx = blast[0] - cur_x;
                                let dz = blast[2] - cur_z;
                                let len = (dx * dx + dz * dz).sqrt().max(0.001);
                                apply_player_damage(
                                    &state,
                                    pid,
                                    dmg,
                                    0.0,
                                    Some((dx / len, 0.4, dz / len)),
                                )
                                .await;
                            }
                        }
                    }
                    true
                } else {
                    false
                };
                // Boss branch (authoritative BossState in state.bosses):
                // melee damage within 8 blocks, tick loop handles the rest.
                let mut boss_handled = crystal_handled;
                {
                    let boss_snapshot = state
                        .bosses
                        .read()
                        .get(&target_id)
                        .filter(|b| b.dimension == cur_dim)
                        .map(|b| (b.x, b.y, b.z));
                    if let Some((bx, by, bz)) = boss_snapshot {
                        let dist2 = (bx - cur_x).powi(2)
                            + (by - cur_y).powi(2)
                            + (bz - cur_z).powi(2);
                        if dist2 <= 64.0 {
                            let death: Option<crate::gameplay::vehicles_bosses::BossState> = {
                                let mut bosses = state.bosses.write();
                                match bosses.get_mut(&target_id) {
                                    Some(boss) => {
                                        boss_handled = true;
                                        if boss.apply_damage(attack_dmg) {
                                            Some(boss.clone())
                                        } else {
                                            None
                                        }
                                    }
                                    None => None,
                                }
                            };
                            if boss_handled {
                                match death {
                                    Some(boss_clone) => {
                                        handle_boss_death(
                                            &state,
                                            target_id,
                                            &boss_clone,
                                            Some(player_uuid),
                                        )
                                        .await;
                                    }
                                    None => {
                                        state
                                            .broadcast_in_dimension_except(
                                                cur_dim,
                                                &HurtAnimation {
                                                    entity_id: VarInt(target_id),
                                                    yaw: cur_yaw,
                                                },
                                                None,
                                            )
                                            .await;
                                    }
                                }
                            }
                        }
                    }
                }
                let mob_snapshot = {
                    let entities = state.entities.read();
                    entities
                        .get(target_id)
                        .filter(|mob| mob.dimension == cur_dim)
                        .map(|mob| (mob.x, mob.y, mob.z, mob.kind))
                };
                let mob_los_clear = mob_snapshot.is_some_and(|(x, y, z, kind)| {
                    let (half_width, height) = kind.dimensions();
                    let (min, max) = entity_box_bounds(x, y, z, half_width, height);
                    interaction_in_reach(eye, look, min, max, attacker_mode)
                        && !interaction_los_blocked(&state, cur_dim, eye, min, max, None)
                });
                // Check mob attack first (must be in same dimension)
                let (mob_kind, mob_hit) = {
                    let mut entities = state.entities.write();
                    if let Some(mob) = entities.get(target_id)
                        && mob.dimension == cur_dim
                    {
                        let kind = mob.kind;
                        let dx = mob.x - cur_x;
                        let dz = mob.z - cur_z;
                        let (half_width, height) = kind.dimensions();
                        let (min, max) =
                            entity_box_bounds(mob.x, mob.y, mob.z, half_width, height);
                        let hit = if mob_los_clear
                            && interaction_in_reach(eye, look, min, max, attacker_mode)
                        {
                            entities.damage_mob(target_id, attack_dmg, dx, dz)
                        } else {
                            None
                        };
                        (Some(kind), hit)
                    } else {
                        (None, None)
                    }
                };
                if boss_handled {
                    // Boss damage/death handled above.
                } else if let Some(outcome) = mob_hit {
                    let attacker_gm = state
                        .players
                        .read()
                        .get(&entity_id)
                        .map_or(0, |p| p.game_mode);
                    if attacker_gm != 1
                        && let Some((sid, sidx, uslot)) =
                            lock_or_recover(&inventory).damage_held_tool(1)
                        && let Ok(bytes) =
                            encode_to_bytes(&rad_core::packet::play::ContainerSetSlot {
                                window_id: VarInt(0),
                                state_id: VarInt(sid),
                                slot: sidx as i16,
                                item: uslot,
                            })
                    {
                        let _ = tx.try_send(bytes);
                    }
                    if outcome.killed {
                        state
                            .player_stats
                            .write()
                            .entry(player_uuid)
                            .or_default()
                            .mobs_killed += 1;
                        // Death loot as dropped items at the corpse (the old
                        // pig-only direct cooked_porkchop gift is superseded
                        // by the general MobKind::death_loot table, shared
                        // with the projectile/sunburn kill paths in tick.rs).
                        if let Some((mx, my, mz, mkind)) = mob_snapshot {
                            spawn_mob_death_loot(&state, cur_dim, mkind, mx, my, mz).await;
                        }
                        let _ = mob_kind;
                        if let Some(p) = state.players.write().get_mut(&entity_id) {
                            p.xp.add_points(5);
                            if let Ok(bytes) = encode_to_bytes(&p.xp.as_packet()) {
                                let _ = tx.try_send(bytes);
                            }
                        }
                        if let Some(kind) = mob_kind {
                            state.apply_advancement_event(
                                player_uuid,
                                &crate::gameplay::advancements::AdvancementEvent::KillEntity(
                                    kind.resource_name().to_owned(),
                                ),
                            );
                        }
                        state.scoreboard.write().increment_criteria(
                            "totalKillCount",
                            &username,
                            1,
                        );
                        state
                            .broadcast_in_dimension_except(
                                cur_dim,
                                &RemoveEntities {
                                    entity_ids: vec![VarInt(target_id)],
                                },
                                None,
                            )
                            .await;
                    } else {
                        state
                            .broadcast_in_dimension_except(
                                cur_dim,
                                &HurtAnimation {
                                    entity_id: VarInt(target_id),
                                    yaw: cur_yaw,
                                },
                                None,
                            )
                            .await;
                        state
                            .broadcast_in_dimension_except(
                                cur_dim,
                                &SetEntityMotion {
                                    entity_id: VarInt(target_id),
                                    velocity: LpVec3::new(
                                        f64::from(outcome.knockback_vx) / 8000.0,
                                        f64::from(outcome.knockback_vy) / 8000.0,
                                        f64::from(outcome.knockback_vz) / 8000.0,
                                    ),
                                },
                                None,
                            )
                            .await;
                    }
                } else if target_id != entity_id && state.config.pvp {
                    // PvP attack (must be in same dimension). Plan 6.2:
                    // mode reach (eye -> player AABB) + not-behind look +
                    // LOS on a snapshot, then re-check reach/look on the
                    // fresh position under the players read lock.
                    let target_snapshot = {
                        let players = state.players.read();
                        players
                            .get(&target_id)
                            .filter(|t| t.dimension == cur_dim)
                            .map(|t| (t.x, t.y, t.z))
                    };
                    let pvp_los_clear = target_snapshot.is_some_and(|(x, y, z)| {
                        let (min, max) = entity_box_bounds(x, y, z, 0.3, 1.8);
                        interaction_in_reach(eye, look, min, max, attacker_mode)
                            && !interaction_los_blocked(&state, cur_dim, eye, min, max, None)
                    });
                    let kb = if pvp_los_clear {
                        let players = state.players.read();
                        players.get(&target_id).and_then(|t| {
                            if t.dimension != cur_dim {
                                return None;
                            }
                            let (min, max) = entity_box_bounds(t.x, t.y, t.z, 0.3, 1.8);
                            if interaction_in_reach(eye, look, min, max, attacker_mode) {
                                let dx = t.x - cur_x;
                                let dz = t.z - cur_z;
                                let len = (dx * dx + dz * dz).sqrt().max(0.001);
                                Some(((dx / len) * 0.35, 0.28, (dz / len) * 0.35))
                            } else {
                                None
                            }
                        })
                    } else {
                        None
                    };
                    if let Some(kb) = kb {
                        apply_player_damage(&state, target_id, 4.0, cur_yaw, Some(kb)).await;
                    }
                }
            }
        } else if frame.id == ClientCommand::ID {
            if let Ok(cmd) = frame.decode_as::<ClientCommand>()
                && cmd.action_id.0 == 0
            {
                let (respawn_x, respawn_y, respawn_z) = state
                    .bed_spawns
                    .read()
                    .get(&player_uuid)
                    .copied()
                    .unwrap_or((cfg.spawn_x, cfg.spawn_y, cfg.spawn_z));
                let mut should_respawn = false;
                if let Some(p) = state.players.write().get_mut(&entity_id)
                    && p.dead
                {
                    p.hp = 20.0;
                    p.food = 20;
                    p.saturation = 5.0;
                    p.xp = crate::gameplay::xp::PlayerXpState::default();
                    p.dead = false;
                    p.fall_start_y = None;
                    p.on_ground = true;
                    p.x = respawn_x;
                    p.y = respawn_y;
                    p.z = respawn_z;
                    p.dimension = crate::world::worldgen::DimensionId::Overworld;
                    if cfg.hardcore {
                        p.game_mode = 3;
                    }
                    should_respawn = true;
                }
                if should_respawn {
                    let respawn_mode = if cfg.hardcore { 3 } else { cfg.game_mode };
                    state
                        .player_dimensions
                        .write()
                        .insert(player_uuid, crate::world::worldgen::DimensionId::Overworld);
                    cur_x = respawn_x;
                    cur_y = respawn_y;
                    cur_z = respawn_z;
                    chunk_streamer.request(ChunkSyncRequest {
                        dim: crate::world::worldgen::DimensionId::Overworld,
                        cx: (respawn_x / 16.0).floor() as i32,
                        cz: (respawn_z / 16.0).floor() as i32,
                        view_distance: effective_view_distance,
                        force: true,
                    });
                    let mut batch = BytesMut::with_capacity(256);
                    let _ = encode_packet(
                        &Respawn {
                            dimension_type: VarInt(0),
                            dimension_name: "minecraft:overworld".into(),
                            hashed_seed: 0,
                            game_mode: respawn_mode,
                            previous_game_mode: -1,
                            is_debug: false,
                            is_flat: true,
                            death_location: None,
                            portal_cooldown: VarInt(0),
                            sea_level: VarInt(63),
                            data_kept: 0,
                        },
                        &mut batch,
                    );
                    let _ = encode_packet(
                        &SynchronizePlayerPosition {
                            teleport_id: VarInt(2),
                            x: respawn_x,
                            y: respawn_y,
                            z: respawn_z,
                            vx: 0.0,
                            vy: 0.0,
                            vz: 0.0,
                            yaw: 0.0,
                            pitch: 0.0,
                            flags: 0,
                        },
                        &mut batch,
                    );
                    let _ = encode_packet(
                        &SetHealth {
                            health: 20.0,
                            food: VarInt(20),
                            food_saturation: 5.0,
                        },
                        &mut batch,
                    );
                    let _ = encode_packet(
                        &crate::gameplay::xp::PlayerXpState::default().as_packet(),
                        &mut batch,
                    );
                    let _ = tx.try_send(batch.freeze());
                }
            }
        } else if frame.id == rad_core::packet::play::ChunkBatchReceived::ID {
            if let Ok(batch) = frame.decode_as::<rad_core::packet::play::ChunkBatchReceived>() {
                // TODO: Implement dynamic ChunkBatchReceived flow control.
                // Currently just acknowledging the receipt.
                tracing::debug!(%username, received = batch.chunks_received.0, "client acknowledged chunk batch");
            }
        } else if frame.id == SetCarriedItem::ID {
            if let Ok(carried) = frame.decode_as::<SetCarriedItem>() {
                let selected = {
                    let mut inv_guard = lock_or_recover(&inventory);
                    inv_guard.set_selected_hotbar(carried.slot);
                    inv_guard.selected_hotbar
                };
                if let Some(p) = state.players.write().get_mut(&entity_id) {
                    p.selected_hotbar = selected;
                }
            }
        } else if frame.id == SetCreativeModeSlot::ID {
            if let Ok(update) = frame.decode_as::<SetCreativeModeSlot>() {
                let creative_dim = state
                    .players
                    .read()
                    .get(&entity_id)
                    .filter(|p| !p.dead && p.game_mode == 1)
                    .map(|p| p.dimension);
                if let Some(dim) = creative_dim
                    && update.slot == -1
                    && (1..=64).contains(&update.item.count)
                    && state
                        .registries
                        .item_name_by_id(update.item.item_id)
                        .is_some()
                {
                    let yaw = f64::from(cur_yaw).to_radians();
                    let pitch = f64::from(cur_pitch).to_radians();
                    let _ = spawn_and_broadcast_dropped_item(
                        &state,
                        dim,
                        [cur_x, cur_y + 1.32, cur_z],
                        [
                            -yaw.sin() * pitch.cos() * 0.3,
                            -pitch.sin() * 0.3 + 0.1,
                            yaw.cos() * pitch.cos() * 0.3,
                        ],
                        update.item,
                        40,
                    )
                    .await;
                } else if creative_dim.is_some() && update.slot >= 1 {
                    let changed = inventory
                        .lock()
                        .unwrap()
                        .set_creative_stack(update.slot as usize, update.item);
                    if changed {
                        sync_player_inventory(&state, entity_id, &inventory, &tx).await;
                    }
                } else if creative_dim.is_none() {
                    sync_player_inventory(&state, entity_id, &inventory, &tx).await;
                }
            }
        } else if frame.id == PlayerAction::ID {
            if let Ok(action) = frame.decode_as::<PlayerAction>() {
                // Dead/spectator actors cannot drop items or swap offhand
                // (plan 6.6). Mining statuses (0..=2) keep their existing
                // handling below, which already checks `dead`/mode.
                let actor_now_inactive = state
                    .players
                    .read()
                    .get(&entity_id)
                    .is_none_or(|p| actor_inactive(p.dead, p.game_mode));
                if action.status.0 == 6 && !actor_now_inactive {
                    lock_or_recover(&inventory).swap_offhand();
                    sync_player_inventory(&state, entity_id, &inventory, &tx).await;
                } else if (action.status.0 == 3 || action.status.0 == 4) && !actor_now_inactive {
                    let full_stack = action.status.0 == 3;
                    let maybe_drop = inventory
                        .lock()
                        .unwrap()
                        .peek_drop_selected_hotbar(full_stack);
                    if let Some(drop_stack) = maybe_drop {
                        let (pdim, px, py, pz, pyaw, ppitch) = {
                            let players = state.players.read();
                            players.get(&entity_id).map_or(
                                (
                                    crate::world::worldgen::DimensionId::Overworld,
                                    cur_x,
                                    cur_y,
                                    cur_z,
                                    0.0f32,
                                    0.0f32,
                                ),
                                |p| (p.dimension, p.x, p.y, p.z, p.yaw, p.pitch),
                            )
                        };
                        let yaw_rad = f64::from(pyaw).to_radians();
                        let pitch_rad = f64::from(ppitch).to_radians();
                        let vx = -yaw_rad.sin() * pitch_rad.cos() * 0.3;
                        let vy = -pitch_rad.sin() * 0.3 + 0.1;
                        let vz = yaw_rad.cos() * pitch_rad.cos() * 0.3;
                        if spawn_and_broadcast_dropped_item(
                            &state,
                            pdim,
                            [px, py + 1.32, pz],
                            [vx, vy, vz],
                            drop_stack,
                            40,
                        )
                        .await
                        .is_some()
                        {
                            lock_or_recover(&inventory).drop_selected_hotbar(full_stack);
                        } else {
                            tracing::warn!(
                                player = %username,
                                "refused inventory drop because world item entity spawn failed"
                            );
                        }
                        sync_player_inventory(&state, entity_id, &inventory, &tx).await;
                    }
                } else if action.status.0 == 0 || action.status.0 == 1 || action.status.0 == 2 {
                    let pos = action.location;
                    let (dead, mode, hp, mine_dim) = {
                        let players = state.players.read();
                        players.get(&entity_id).map_or(
                            (
                                true,
                                cfg.game_mode,
                                0.0,
                                crate::world::worldgen::DimensionId::Overworld,
                            ),
                            |p| (p.dead, p.game_mode, p.hp, p.dimension),
                        )
                    };
                    // Plan 6.2: mode reach (eye -> block AABB) + not-behind
                    // look + LOS. No locks are held here; the LOS check
                    // takes a brief world read lock on cached chunks.
                    let eye = [cur_x, cur_y + EYE_HEIGHT, cur_z];
                    let look = look_direction(cur_yaw, cur_pitch);
                    let (block_min, block_max) = block_box_bounds(pos.x, pos.y, pos.z);
                    let within_reach = interaction_in_reach(eye, look, block_min, block_max, mode)
                        && !interaction_los_blocked(
                            &state,
                            mine_dim,
                            eye,
                            block_min,
                            block_max,
                            Some((pos.x, pos.y, pos.z)),
                        )
                        && pos.x.abs() <= cfg.max_world_size
                        && pos.z.abs() <= cfg.max_world_size;
                    let can_break = !dead && mode != 2 && mode != 3 && within_reach;

                    if action.status.0 == 1 {
                        mining_target.cancel();
                    } else if can_break {
                        let dim = state
                            .players
                            .read()
                            .get(&entity_id)
                            .map_or(crate::world::worldgen::DimensionId::Overworld, |p| {
                                p.dimension
                            });
                        let current = state
                            .world
                            .write()
                            .get_block_in(dim, pos.x, pos.y, pos.z);
                        let packaged_block = state
                            .version_package
                            .block_name_by_state(current)
                            .and_then(|name| state.version_package.block_by_name(name));
                        let unbreakable =
                            mode == 0
                                && (packaged_block
                                    .and_then(|block| block.mining.as_ref())
                                    .is_some_and(|data| data.hardness < 0.0)
                                    || state.registries.block_by_state(current).is_some_and(
                                        |block| mining::survival_unbreakable(&block.name),
                                    ));
                        let held_item = {
                            let inv = lock_or_recover(&inventory);
                            let index = crate::gameplay::inventory::HOTBAR_START_SLOT
                                + usize::from(inv.selected_hotbar.min(8));
                            inv.slots
                                .get(index)
                                .filter(|slot| slot.count > 0)
                                .map(|slot| slot.item_id)
                        };
                        let block = state.registries.block_by_state(current);
                        let block_id = block.as_ref().map_or(0, |entry| entry.block_id);
                        let block_name = block.as_ref().map_or("", |entry| entry.name.as_str());
                        let item_name =
                            held_item.and_then(|id| state.registries.item_name_by_id(id));
                        let minimum = packaged_block
                            .and_then(|block| block.mining.as_ref())
                            .and_then(|data| mining::packaged_duration(data, item_name))
                            .unwrap_or_else(|| mining::minimum_duration(block_name, item_name));
                        let should_break = if unbreakable {
                            mining_target.cancel();
                            false
                        } else if mode == 1 {
                            action.status.0 == 0
                        } else if action.status.0 == 0 {
                            if minimum.is_zero() && current != 0 {
                                mining_target.cancel();
                                true
                            } else {
                                mining_target.start_block(pos, block_id, current, Instant::now());
                                false
                            }
                        } else {
                            mining_target.finish_block(
                                pos,
                                block_id,
                                current,
                                Instant::now(),
                                minimum,
                            )
                        };

                        // The client predicts a completed break. If the server rejects it,
                        // restore the authoritative block before acknowledging the action.
                        if !should_break && (action.status.0 == 2 || unbreakable) {
                            let dim = state
                                .players
                                .read()
                                .get(&entity_id)
                                .map_or(crate::world::worldgen::DimensionId::Overworld, |p| {
                                    p.dimension
                                });
                            let current = state
                                .world
                                .write()
                                .get_block_in(dim, pos.x, pos.y, pos.z);
                            if let Ok(bytes) = encode_to_bytes(&BlockUpdate {
                                pos,
                                block_state: VarInt(i32::from(current)),
                            }) {
                                let _ = tx.try_send(bytes);
                            }
                        }

                        if should_break {
                            let cur_dim = state
                                .players
                                .read()
                                .get(&entity_id)
                                .map_or(crate::world::worldgen::DimensionId::Overworld, |p| {
                                    p.dimension
                                });
                            if is_spawn_protected(cfg, cur_dim, pos)
                                && state.permission_level(&username, Some(player_uuid)).await < 1
                            {
                                let prev = state
                                    .world
                                    .write()
                                    .get_block_in(cur_dim, pos.x, pos.y, pos.z);
                                if let Ok(bytes) = encode_to_bytes(&BlockUpdate {
                                    pos,
                                    block_state: VarInt(i32::from(prev)),
                                }) {
                                    let _ = tx.try_send(bytes);
                                }
                                let _ = tx.try_send(
                                    encode_to_bytes(&AcknowledgeBlockChange {
                                        sequence: action.sequence,
                                    })
                                    .unwrap_or_default(),
                                );
                                return Some(());
                            }
                            let prev_state = state
                                .world
                                .write()
                                .get_block_in(cur_dim, pos.x, pos.y, pos.z);
                            if prev_state != 0 {
                                let p_ctx = ServerPlayerContext {
                                    entity_id,
                                    username: username.clone(),
                                    x: cur_x,
                                    y: cur_y,
                                    z: cur_z,
                                    hp,
                                };
                                let (res, actions) =
                                    state.radons.read().dispatch_block_break(
                                        &p_ctx, pos.x, pos.y, pos.z, prev_state,
                                    );
                                state.execute_radon_actions(actions).await;

                                if res == ServerEventResult::Allow {
                                    let changed = {
                                        let mut world = state.world.write();
                                        let ok =
                                            world.set_block_in(cur_dim, pos.x, pos.y, pos.z, 0);
                                        if ok {
                                            let cur_tick = state.tick_count.load(Ordering::Relaxed);
                                            state.world_sim.write().on_block_changed_in(
                                                &mut world, cur_dim, pos.x, pos.y, pos.z, cur_tick,
                                            );
                                        }
                                        ok
                                    };
                                    if changed {
                                        state
                                            .player_stats
                                            .write()
                                            .entry(player_uuid)
                                            .or_default()
                                            .blocks_broken += 1;
                                        if let Some(name) = state
                                            .registries
                                            .block_by_state(prev_state)
                                            .map(|b| b.name.clone())
                                        {
                                            state.apply_advancement_event(
                                                player_uuid,
                                                &crate::gameplay::advancements::AdvancementEvent::BlockBroken(name),
                                            );
                                        }
                                        let miner_gm = state
                                            .players
                                            .read()
                                            .get(&entity_id)
                                            .map_or(0, |p| p.game_mode);
                                        if miner_gm != 1
                                            && let Some((sid, sidx, uslot)) =
                                                lock_or_recover(&inventory).damage_held_tool(1)
                                            && let Ok(bytes) = encode_to_bytes(
                                                &rad_core::packet::play::ContainerSetSlot {
                                                    window_id: VarInt(0),
                                                    state_id: VarInt(sid),
                                                    slot: sidx as i16,
                                                    item: uslot,
                                                },
                                            )
                                        {
                                            let _ = tx.try_send(bytes);
                                        }
                                        let broken_name = state
                                            .registries
                                            .block_by_state(prev_state)
                                            .map(|b| b.name.clone());
                                        if matches!(
                                            broken_name.as_deref(),
                                            Some("minecraft:obsidian" | "minecraft:nether_portal")
                                        ) {
                                            let portal_clears = {
                                                let mut world = state.world.write();
                                                crate::world::portals::invalidate_broken_nether_portal(
                                                    &mut world, cur_dim, pos.x, pos.y, pos.z,
                                                )
                                            };
                                            for (px, py, pz, st) in portal_clears {
                                                state
                                                    .broadcast_in_dimension_except(
                                                        cur_dim,
                                                        &BlockUpdate {
                                                            pos: BlockPos::new(px, py, pz),
                                                            block_state: VarInt(i32::from(st)),
                                                        },
                                                        None,
                                                    )
                                                    .await;
                                            }
                                        }
                                        if broken_name.as_deref().is_some_and(|n| {
                                            crate::world::sim::FurnaceKind::from_block_name(n)
                                                .is_some()
                                        }) {
                                            let removed = state
                                                .furnaces
                                                .write()
                                                .remove_in(cur_dim, pos.x, pos.y, pos.z);
                                            if open_furnace_pos
                                                == Some((cur_dim, pos.x, pos.y, pos.z))
                                            {
                                                open_furnace_pos = None;
                                            }
                                            if let Some(f) = removed {
                                                let cur_tick =
                                                    state.tick_count.load(Ordering::Relaxed);
                                                for (item_id, count) in [
                                                    (f.input_item, f.input_count),
                                                    (f.fuel_item, f.fuel_count),
                                                    (f.output_item, f.output_count),
                                                ] {
                                                    if item_id > 0 && count > 0 {
                                                        let (drop_pos, drop_vel) =
                                                            random_block_drop_spawn(
                                                                pos, cur_tick, entity_id,
                                                            );
                                                        let _ = spawn_and_broadcast_dropped_item(
                                                            &state,
                                                            cur_dim,
                                                            drop_pos,
                                                            drop_vel,
                                                            rad_core::packet::play::ItemStack {
                                                                count,
                                                                item_id,
                                                                components: Default::default(),
                                                            },
                                                            10,
                                                        )
                                                        .await;
                                                    }
                                                }
                                            }
                                        }
                                        if broken_name.as_deref() == Some("minecraft:brewing_stand")
                                        {
                                            state
                                                .brewing_stands
                                                .write()
                                                .remove_stand(cur_dim, pos.x, pos.y, pos.z);
                                        }
                                        if broken_name.as_deref() == Some("minecraft:chest") {
                                            let removed = state
                                                .containers
                                                .write()
                                                .remove_chest_in(cur_dim, pos.x, pos.y, pos.z);
                                            if open_chest_pos
                                                == Some((cur_dim, pos.x, pos.y, pos.z))
                                            {
                                                open_chest_pos = None;
                                                open_furnace_pos = None;
                                            }
                                            if let Some(slots) = removed {
                                                let cur_tick =
                                                    state.tick_count.load(Ordering::Relaxed);
                                                for slot in slots {
                                                    if slot.item_id > 0 && slot.count > 0 {
                                                        let (drop_pos, drop_vel) =
                                                            random_block_drop_spawn(
                                                                pos, cur_tick, entity_id,
                                                            );
                                                        let _ = spawn_and_broadcast_dropped_item(
                                                            &state,
                                                            cur_dim,
                                                            drop_pos,
                                                            drop_vel,
                                                            rad_core::packet::play::ItemStack {
                                                                count: slot.count,
                                                                item_id: slot.item_id,
                                                                components: Default::default(),
                                                            },
                                                            10,
                                                        )
                                                        .await;
                                                    }
                                                }
                                            }
                                        }
                                        if mode == 0
                                            && packaged_block
                                                .and_then(|block| block.mining.as_ref())
                                                .and_then(|data| {
                                                    mining::can_harvest(data, item_name)
                                                })
                                                .unwrap_or_else(|| {
                                                    mining::fallback_can_harvest(
                                                        block_name, item_name,
                                                    )
                                                })
                                            && let Some(item_id) =
                                                crate::gameplay::inventory::block_state_to_item_id_with(
                                                    prev_state,
                                                    &state.registries,
                                                )
                                        {
                                            let cur_tick = state.tick_count.load(Ordering::Relaxed);
                                            let (drop_pos, drop_vel) =
                                                random_block_drop_spawn(pos, cur_tick, entity_id);
                                            let _ = spawn_and_broadcast_dropped_item(
                                                &state,
                                                cur_dim,
                                                drop_pos,
                                                drop_vel,
                                                rad_core::packet::play::ItemStack {
                                                    count: 1,
                                                    item_id,
                                                    components: Default::default(),
                                                },
                                                10,
                                            )
                                            .await;
                                        }
                                        state
                                            .broadcast_in_dimension_except(
                                                cur_dim,
                                                &BlockUpdate {
                                                    pos,
                                                    block_state: VarInt(0),
                                                },
                                                None,
                                            )
                                            .await;
                                        if let Some(door_name) = state
                                            .registries
                                            .block_by_state(prev_state)
                                            .map(|b| b.name.clone())
                                            .filter(|n| {
                                                n.ends_with("_door")
                                                    || matches!(
                                                        n.as_str(),
                                                        "minecraft:tall_grass"
                                                            | "minecraft:large_fern"
                                                            | "minecraft:sunflower"
                                                            | "minecraft:lilac"
                                                            | "minecraft:rose_bush"
                                                            | "minecraft:peony"
                                                            | "minecraft:pitcher_plant"
                                                            | "minecraft:tall_seagrass"
                                                    )
                                            })
                                        {
                                            for other_y in [pos.y + 1, pos.y - 1] {
                                                let other_state =
                                                    state.world.write().get_block_in(
                                                        cur_dim, pos.x, other_y, pos.z,
                                                    );
                                                if state
                                                    .registries
                                                    .block_by_state(other_state)
                                                    .is_some_and(|b| b.name == door_name)
                                                {
                                                    let cur_tick = state
                                                        .tick_count
                                                        .load(std::sync::atomic::Ordering::Relaxed);
                                                    let cleared = {
                                                        let mut world = state.world.write();
                                                        let ok = world.set_block_in(
                                                            cur_dim, pos.x, other_y, pos.z, 0,
                                                        );
                                                        if ok {
                                                            state
                                                                .world_sim
                                                                .write()
                                                                .on_block_changed_in(
                                                                    &mut world, cur_dim, pos.x,
                                                                    other_y, pos.z, cur_tick,
                                                                );
                                                        }
                                                        ok
                                                    };
                                                    if cleared {
                                                        state
                                                            .broadcast_in_dimension_except(
                                                                cur_dim,
                                                                &BlockUpdate {
                                                                    pos: BlockPos::new(
                                                                        pos.x, other_y, pos.z,
                                                                    ),
                                                                    block_state: VarInt(0),
                                                                },
                                                                None,
                                                            )
                                                            .await;
                                                    }
                                                }
                                            }
                                        }
                                        if let Some((px, py, pz)) =
                                            crate::world::sim::piston_partner_pos(
                                                prev_state,
                                                pos.x,
                                                pos.y,
                                                pos.z,
                                                &state.registries,
                                            )
                                        {
                                            let cleared = {
                                                let mut world = state.world.write();
                                                let partner_state =
                                                    world.get_block_in(cur_dim, px, py, pz);
                                                let is_piston_part = state
                                                    .registries
                                                    .block_by_state(partner_state)
                                                    .is_some_and(|b| {
                                                        matches!(
                                                            b.name.as_str(),
                                                            "minecraft:piston_head"
                                                                | "minecraft:piston"
                                                                | "minecraft:sticky_piston"
                                                        )
                                                    });
                                                is_piston_part
                                                    && world.set_block_in(cur_dim, px, py, pz, 0)
                                            };
                                            if cleared {
                                                state
                                                    .broadcast_in_dimension_except(
                                                        cur_dim,
                                                        &BlockUpdate {
                                                            pos: BlockPos::new(px, py, pz),
                                                            block_state: VarInt(0),
                                                        },
                                                        None,
                                                    )
                                                    .await;
                                            }
                                        }
                                        let rs_updates = {
                                            let mut world = state.world.write();
                                            state.world_sim.write().update_redstone_around_in(
                                                &mut world, cur_dim, pos.x, pos.y, pos.z,
                                            )
                                        };
                                        for (ux, uy, uz, ustate) in rs_updates {
                                            state
                                                .broadcast_in_dimension_except(
                                                    cur_dim,
                                                    &BlockUpdate {
                                                        pos: BlockPos {
                                                            x: ux,
                                                            y: uy,
                                                            z: uz,
                                                        },
                                                        block_state: VarInt(i32::from(ustate)),
                                                    },
                                                    None,
                                                )
                                                .await;
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        mining_target.cancel();
                        let dim = state
                            .players
                            .read()
                            .get(&entity_id)
                            .map_or(crate::world::worldgen::DimensionId::Overworld, |p| {
                                p.dimension
                            });
                        let current = state
                            .world
                            .write()
                            .get_block_in(dim, pos.x, pos.y, pos.z);
                        if let Ok(bytes) = encode_to_bytes(&BlockUpdate {
                            pos,
                            block_state: VarInt(i32::from(current)),
                        }) {
                            let _ = tx.try_send(bytes);
                        }
                    }

                    if let Ok(ack_bytes) = encode_to_bytes(&AcknowledgeBlockChange {
                        sequence: action.sequence,
                    }) {
                        let _ = tx.try_send(ack_bytes);
                    }
                }
            }
        } else if frame.id == rad_core::packet::play::PickItemFromBlock::ID {
            if let Ok(pick) = frame.decode_as::<rad_core::packet::play::PickItemFromBlock>() {
                let player = state
                    .players
                    .read()
                    .get(&entity_id)
                    .map(|p| (p.dimension, p.game_mode, p.dead));
                if let Some((dim, mode, false)) = player {
                    // Same mode-based eye->AABB reach + look check as
                    // other block interactions (plan 6.2); was a fixed
                    // 6-block center sphere.
                    let (bmin, bmax) =
                        block_box_bounds(pick.location.x, pick.location.y, pick.location.z);
                    let in_reach = interaction_in_reach(
                        [cur_x, cur_y + EYE_HEIGHT, cur_z],
                        look_direction(cur_yaw, cur_pitch),
                        bmin,
                        bmax,
                        mode,
                    );
                    if in_reach {
                        let block = state.world.write().get_block_in(
                            dim,
                            pick.location.x,
                            pick.location.y,
                            pick.location.z,
                        );
                        if let Some(item_id) = block_state_to_pick_item_id(block, &state.registries)
                        {
                            let selected = inventory
                                .lock()
                                .unwrap()
                                .pick_block_item(item_id, mode == 1);
                            if let Some(slot) = selected {
                                sync_player_inventory(&state, entity_id, &inventory, &tx).await;
                                if let Ok(packet) = encode_to_bytes(&SetHeldSlot {
                                    slot: VarInt(i32::from(slot)),
                                }) {
                                    let _ = tx.try_send(packet);
                                }
                            }
                        }
                    }
                }
            }
        } else if frame.id == UseItemOn::ID {
            if let Ok(use_on) = frame.decode_as::<UseItemOn>() {
                use_item_on::handle_use_item_on(
                    &state,
                    entity_id,
                    player_uuid,
                    &username,
                    cur_x,
                    cur_y,
                    cur_z,
                    cur_yaw,
                    cur_pitch,
                    &inventory,
                    &tx,
                    &mut open_chest_pos,
                    &mut open_furnace_pos,
                    use_on,
                )
                .await;
            }
        } else if frame.id == UseItem::ID {
            if let Ok(use_item) = frame.decode_as::<UseItem>() {
                let held = lock_or_recover(&inventory).held_item();
                if let Some((add_food, add_sat)) = crate::gameplay::inventory::food_nutrition_with(
                    held.item_id,
                    &state.registries.items,
                ) {
                    let updated_health = {
                        let mut players = state.players.write();
                        if let Some(p) = players.get_mut(&entity_id)
                            && !p.dead
                            && p.food < 20
                        {
                            p.food = (p.food + add_food).min(20);
                            p.saturation = (p.saturation + add_sat).min(p.food as f32);
                            Some((p.hp, p.food, p.saturation))
                        } else {
                            None
                        }
                    };
                    if let Some((hp, food, saturation)) = updated_health {
                        if lock_or_recover(&inventory).consume_held_item() {
                            sync_player_inventory(&state, entity_id, &inventory, &tx).await;
                        }
                        if let Ok(bytes) = encode_to_bytes(&SetHealth {
                            health: hp,
                            food: VarInt(food),
                            food_saturation: saturation,
                        }) {
                            let _ = tx.try_send(bytes);
                        }
                    }
                } else if held.count > 0
                    && (held.item_id == state.registries.items.snowball
                        || held.item_id == state.registries.items.bow)
                {
                    let cur_tick = state.tick_count.load(Ordering::Relaxed);
                    let (dead, cur_dim, pmode) = state.players.read().get(&entity_id).map_or(
                        (
                            true,
                            crate::world::worldgen::DimensionId::Overworld,
                            state.config.game_mode,
                        ),
                        |p| (p.dead, p.dimension, p.game_mode),
                    );
                    if !dead
                        && last_projectile_tick
                            .is_none_or(|prev| cur_tick.saturating_sub(prev) >= 4)
                    {
                        let is_arrow = held.item_id == state.registries.items.bow;
                        let can_fire = if is_arrow {
                            if pmode == 1 {
                                true
                            } else if inventory
                                .lock()
                                .unwrap()
                                .consume_item_by_id(state.registries.items.arrow, 1)
                            {
                                sync_player_inventory(&state, entity_id, &inventory, &tx).await;
                                true
                            } else {
                                false
                            }
                        } else if pmode == 1 {
                            true
                        } else if lock_or_recover(&inventory).consume_held_item() {
                            sync_player_inventory(&state, entity_id, &inventory, &tx).await;
                            true
                        } else {
                            false
                        };
                        if can_fire {
                            last_projectile_tick = Some(cur_tick);
                            let yaw_rad = f64::from(use_item.yaw).to_radians();
                            let pitch_rad = f64::from(use_item.pitch).to_radians();
                            let speed = if is_arrow { 2.0 } else { 1.5 };
                            let vx = -yaw_rad.sin() * pitch_rad.cos() * speed;
                            let vy = -pitch_rad.sin() * speed;
                            let vz = yaw_rad.cos() * pitch_rad.cos() * speed;
                            let proj_eid = state.next_entity_id.fetch_add(1, Ordering::Relaxed);
                            let proj_kind = if is_arrow {
                                crate::gameplay::entity::ProjectileKind::Arrow
                            } else {
                                crate::gameplay::entity::ProjectileKind::Snowball
                            };
                            let spawn_pkt = {
                                let mut entities = state.entities.write();
                                entities
                                    .spawn_projectile_in(
                                        cur_dim,
                                        proj_eid,
                                        proj_kind,
                                        entity_id,
                                        [cur_x, cur_y + 1.5, cur_z],
                                        [vx, vy, vz],
                                    )
                                    .to_spawn_packet_with(&state.registries.entities)
                            };
                            state
                                .broadcast_in_dimension_except(cur_dim, &spawn_pkt, None)
                                .await;
                        }
                    }
                }
                if let Ok(ack_bytes) = encode_to_bytes(&AcknowledgeBlockChange {
                    sequence: use_item.sequence,
                }) {
                    let _ = tx.try_send(ack_bytes);
                }
            }
        } else if frame.id == ContainerClick::ID {
            if let Ok(click) = frame.decode_as::<ContainerClick>() {
                containers::handle_container_click(
                    &state,
                    entity_id,
                    player_uuid,
                    cur_x,
                    cur_y,
                    cur_z,
                    &inventory,
                    &tx,
                    &mut open_chest_pos,
                    &mut open_furnace_pos,
                    &mut open_merchant,
                    click,
                )
                .await;
            }
        } else if frame.id == ContainerClose::ID {
            if let Ok(close) = frame.decode_as::<ContainerClose>() {
                _anvil_rename = None;
                containers::handle_container_close(
                    &state,
                    entity_id,
                    &inventory,
                    &tx,
                    &mut open_chest_pos,
                    &mut open_furnace_pos,
                    &mut open_merchant,
                    close,
                )
                .await;
            }
        } else if frame.id == rad_core::packet::play::SelectTrade::ID {
            // Client picked an offer row: prefer it for the output preview.
            if let Ok(select) = frame.decode_as::<rad_core::packet::play::SelectTrade>()
                && let Some(session) = open_merchant.as_ref()
            {
                session.select_trade(select.item.0);
            }
        } else if frame.id == rad_core::packet::play::RenameItem::ID {
            if let Ok(rename) = frame.decode_as::<rad_core::packet::play::RenameItem>() {
                _anvil_rename = Some(rename.name);
            }
        } else if frame.id == rad_core::packet::play::ContainerButtonClick::ID {
            if let Ok(btn) = frame.decode_as::<rad_core::packet::play::ContainerButtonClick>()
                && btn.window_id.0 == 5
                && (0..=2).contains(&btn.button_id.0)
            {
                let seed = state.tick_count.load(Ordering::Relaxed);
                let offers =
                    crate::gameplay::inventory::enchanting::compute_enchant_offers(15, seed);
                let offer = offers[btn.button_id.0 as usize];
                let mut players = state.players.write();
                if let Some(p) = players.get_mut(&entity_id) {
                    let is_creative = p.game_mode == 1;
                    let mut lapis = 64;
                    if crate::gameplay::inventory::enchanting::apply_enchant_offer(
                        offer,
                        &mut p.xp,
                        &mut lapis,
                        is_creative,
                    )
                    .is_ok()
                        && let Ok(bytes) = encode_to_bytes(&p.xp.as_packet())
                    {
                        let _ = tx.try_send(bytes);
                    }
                }
            }
        } else if frame.id == ServerboundChat::ID {
            if let Ok(chat) = frame.decode_as::<ServerboundChat>() {
                // The wire allows far longer strings than vanilla's 256-char
                // chat limit; clamp (on a char boundary) before dispatch and
                // broadcast so overlong input cannot amplify into every
                // connected client's chat packet.
                const MAX_SERVERBOUND_CHAT_CHARS: usize = 256;
                let trimmed = chat.message.trim();
                let text = match trimmed.char_indices().nth(MAX_SERVERBOUND_CHAT_CHARS) {
                    Some((byte_idx, _)) => &trimmed[..byte_idx],
                    None => trimmed,
                };
                if !text.is_empty() {
                    if chat_bucket.try_take() {
                        let p_ctx = ServerPlayerContext {
                            entity_id,
                            username: username.clone(),
                            x: cur_x,
                            y: cur_y,
                            z: cur_z,
                            hp: 20.0,
                        };
                        let (res, actions) = state.radons.read().dispatch_chat(&p_ctx, text);
                        state.execute_radon_actions(actions).await;
                        if res == ServerEventResult::Allow {
                            state.broadcast_chat(format!("<{username}> {text}")).await;
                        }
                    } else {
                        let denied = chat_bucket.denied();
                        if denied == 1 || denied.is_multiple_of(100) {
                            tracing::warn!(
                                %username,
                                denied,
                                "chat rate limit exceeded; dropping message"
                            );
                        }
                    }
                }
            }
        } else if frame.id == ChangeGameMode::ID {
            if let Ok(request) = frame.decode_as::<ChangeGameMode>()
                && (0..=3).contains(&request.0.0)
                && state.permission_level(&username, Some(player_uuid)).await >= 2
            {
                commands::handle_server_command(
                    &state,
                    &tx,
                    &username,
                    &format!("gamemode {}", request.0.0),
                    Some(&inventory),
                )
                .await;
            }
        } else if frame.id == ChatCommand::ID
            && let Ok(cmd) = frame.decode_as::<ChatCommand>()
            && command_bucket.try_take()
        {
            // Rate-limited commands are dropped silently (no reply).
            let trimmed = cmd.command.trim();
            if trimmed == "lang" || trimmed.starts_with("lang ") {
                let arg = trimmed.strip_prefix("lang").unwrap_or("").trim();
                let cur = rad_core::i18n::ClientLang::En;
                let reply = if arg.is_empty() {
                    rad_core::i18n::translate(cur, rad_core::i18n::ClientMsg::LangCurrent(cur))
                } else if arg.eq_ignore_ascii_case("auto") {
                    rad_core::i18n::translate(cur, rad_core::i18n::ClientMsg::LangAuto(cur))
                } else if let Some(new_lang) = rad_core::i18n::ClientLang::from_code(arg) {
                    rad_core::i18n::translate(
                        new_lang,
                        rad_core::i18n::ClientMsg::LangSet(new_lang),
                    )
                } else {
                    rad_core::i18n::translate(cur, rad_core::i18n::ClientMsg::LangUsage)
                };
                if let Ok(bytes) = encode_to_bytes(&rad_core::packet::play::SystemChatMessage {
                    content: rad_core::nbt::NbtTag::String(reply),
                    overlay: false,
                }) {
                    let _ = tx.try_send(bytes);
                }
            } else {
                handle_server_command(&state, &tx, &username, &cmd.command, Some(&inventory)).await;
            }
        } else if frame.id == 0x08
            && let Ok(command) = {
                use rad_core::types::Decode as _;
                let mut slice = frame.payload.as_ref();
                String::decode(&mut slice)
            }
            && command_bucket.try_take()
        {
            handle_server_command(&state, &tx, &username, &command, Some(&inventory)).await;
        } else if frame.id == CommandSuggestionsRequest::ID
            && let Ok(req) = frame.decode_as::<CommandSuggestionsRequest>()
        {
            if suggestions_bucket.try_take() {
                commands::handle_command_suggestions(&state, &tx, &username, &req).await;
            } else if let Ok(bytes) = encode_to_bytes(&CommandSuggestions {
                id: req.id,
                start: VarInt(0),
                length: VarInt(0),
                matches: Vec::new(),
            }) {
                // Over the suggestions rate limit: answer with empty
                // matches instead of doing the suggestion work.
                let _ = tx.try_send(bytes);
            }
        }
                Some(())
            }.await;
            outcome.map(|()| {
                (
                    effective_view_distance,
                    open_chest_pos,
                    open_furnace_pos,
                    _anvil_rename,
                    last_projectile_tick,
                    cur_x,
                    cur_y,
                    cur_z,
                    cur_yaw,
                    cur_pitch,
                    last_move_at,
                    move_budget,
                    mining_target,
                )
            })
        };
        match outcome {
            Some(next) => {
                (
                    effective_view_distance,
                    open_chest_pos,
                    open_furnace_pos,
                    _anvil_rename,
                    last_projectile_tick,
                    cur_x,
                    cur_y,
                    cur_z,
                    cur_yaw,
                    cur_pitch,
                    last_move_at,
                    move_budget,
                    mining_target,
                ) = next
            }
            None => {
                disconnect_reason = "play_dispatch_ended";
                break;
            }
        }
    }

    // Return any payment left in an open merchant window before saving.
    if open_merchant.is_some() {
        merchant::close_merchant(&state, entity_id, &inventory, &tx, &mut open_merchant).await;
    }
    tx.disconnect();
    chunk_streamer.close();
    // Cleanup on disconnect
    state.live_inventories.write().remove(&entity_id);
    let removed = state.players.write().remove(&entity_id);
    if let Some(p) = removed {
        let dim = state
            .player_dimensions
            .write()
            .remove(&player_uuid)
            .unwrap_or_default();
        let stats = state
            .player_stats
            .write()
            .remove(&player_uuid)
            .unwrap_or_default();
        state.sleeping.write().remove(player_uuid);
        let bed_spawn = state
            .bed_spawns
            .read()
            .get(&player_uuid)
            .map(|&(x, y, z)| BedSpawn {
                x,
                y,
                z,
                dimension: crate::world::worldgen::DimensionId::Overworld,
            });
        let (advancements, advancement_progress) =
            state.advancements.read().get(&player_uuid).map_or_else(
                || (Vec::new(), Vec::new()),
                |t| (t.granted_ids(), t.progress_pairs()),
            );
        if let Err(e) = state
            .save_player_data(
                player_uuid,
                &SavedPlayerData {
                    x: p.x,
                    y: p.y,
                    z: p.z,
                    yaw: p.yaw,
                    pitch: p.pitch,
                    hp: p.hp,
                    food: p.food,
                    saturation: p.saturation,
                    xp_level: p.xp.level,
                    xp_progress: p.xp.progress,
                    total_xp: p.xp.total_xp,
                    game_mode: p.game_mode,
                    inventory: p.inventory,
                    selected_hotbar: p.selected_hotbar,
                    dimension: dim,
                    stats,
                    bed_spawn,
                    advancements,
                    advancement_progress,
                },
            )
            .await
        {
            tracing::warn!(uuid = %player_uuid, error = %e, "failed to save playerdata on disconnect");
        }
        let quit_ctx = ServerPlayerContext {
            entity_id,
            username: p.username,
            x: p.x,
            y: p.y,
            z: p.z,
            hp: p.hp,
        };
        let quit_actions = state.radons.read().dispatch_quit(&quit_ctx);
        state.execute_radon_actions(quit_actions).await;
    }
    state
        .broadcast_except(
            &RemoveEntities {
                entity_ids: vec![VarInt(entity_id)],
            },
            Some(entity_id),
        )
        .await;
    state
        .broadcast_except(
            &PlayerInfoRemove {
                uuids: vec![player_uuid],
            },
            Some(entity_id),
        )
        .await;
    state
        .broadcast_except(
            &SystemChatMessage {
                content: super::vanilla_text::player_left(&username),
                overlay: false,
            },
            None,
        )
        .await;
    writer_task.abort();
    info!(%peer_addr, %username, reason = disconnect_reason, "player left RadServer");
}

/// Computes a Vanilla-like randomized spawn position and scatter velocity for a broken block drop.
fn random_block_drop_spawn(pos: BlockPos, tick_count: u64, entity_id: i32) -> ([f64; 3], [f64; 3]) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0_u64, |d| d.subsec_nanos() as u64);
    let mut seed = tick_count
        ^ nanos.wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ (i64::from(pos.x) as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9)
        ^ (i64::from(pos.y) as u64).wrapping_mul(0x94D0_49BB_1331_11EB)
        ^ (i64::from(pos.z) as u64).wrapping_mul(0x517C_C1B7_2722_0A95)
        ^ (i64::from(entity_id) as u64).wrapping_mul(0xD6E8_FEB8_6659_FD93);

    let mut next_unit = || -> f64 {
        seed = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = seed;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        ((z >> 11) as f64) / ((1_u64 << 53) as f64)
    };

    let ox = (next_unit() - 0.5) * 0.5;
    let oy = (next_unit() - 0.5) * 0.5;
    let oz = (next_unit() - 0.5) * 0.5;
    let vx = (next_unit() - 0.5) * 0.2;
    let vy = 0.2;
    let vz = (next_unit() - 0.5) * 0.2;

    (
        [
            f64::from(pos.x) + 0.5 + ox,
            f64::from(pos.y) + 0.5 + oy,
            f64::from(pos.z) + 0.5 + oz,
        ],
        [vx, vy, vz],
    )
}

#[cfg(test)]
mod block_drop_tests {
    use super::*;

    #[test]
    fn dead_or_spectator_actor_cannot_interact() {
        // Plan 6.6 predicate shared by attack/feed/drop/offhand guards.
        assert!(actor_inactive(true, 0));
        assert!(actor_inactive(true, 1));
        assert!(actor_inactive(false, 3));
        assert!(actor_inactive(true, 3));
        assert!(!actor_inactive(false, 0));
        assert!(!actor_inactive(false, 1));
    }

    #[test]
    fn registration_recheck_blocks_ban_and_whitelist_changes() {
        // Plan 2.13: a ban/whitelist change applied after the login-time
        // check (e.g. during Configuration) must block registration.
        let uuid = Uuid::from_u128(7);

        let mut banned = AccessControl::default();
        banned.banned.insert("eve".to_owned());
        let (is_op, reason) = registration_access_recheck(&banned, "Eve", uuid, true, false);
        assert!(!is_op);
        assert_eq!(reason, Some("You are banned from this server."));
        // Untrusted identity collapses to the generic reason (plan 2.9).
        let (_, reason) = registration_access_recheck(&banned, "Eve", uuid, false, false);
        assert_eq!(reason, Some("Login failed."));

        let mut whitelist_only = AccessControl {
            whitelist_enabled: true,
            ..Default::default()
        };
        let (_, reason) = registration_access_recheck(&whitelist_only, "Eve", uuid, true, false);
        assert_eq!(reason, Some("You are not white-listed on this server!"));

        whitelist_only.add_whitelist(None, "Eve".to_owned());
        let (_, reason) = registration_access_recheck(&whitelist_only, "Eve", uuid, true, false);
        assert_eq!(reason, None);

        // Operators bypass the whitelist recheck.
        let mut op_access = AccessControl {
            whitelist_enabled: true,
            ..Default::default()
        };
        op_access.add_op(None, "Eve".to_owned(), 2);
        let (is_op, reason) = registration_access_recheck(&op_access, "Eve", uuid, true, false);
        assert!(is_op);
        assert_eq!(reason, None);

        // Config admins count as ops even without an op entry.
        let open = AccessControl::default();
        let (is_op, reason) = registration_access_recheck(&open, "Eve", uuid, false, true);
        assert!(is_op);
        assert_eq!(reason, None);
    }

    #[test]
    fn interaction_reach_is_mode_based_eye_to_aabb() {
        // Plan 6.2: survival/adventure 3.0, creative 5.0, eye -> AABB.
        assert_eq!(interaction_reach(0), 3.0);
        assert_eq!(interaction_reach(1), 5.0);
        assert_eq!(interaction_reach(2), 3.0);
        assert_eq!(interaction_reach(3), 3.0);

        let eye = [0.5, 64.0 + EYE_HEIGHT, 0.5];
        let look = look_direction(0.0, 0.0); // +Z
        // Block (2,64,2): closest point (2,65,2) is ~2.2 from the eye.
        let (min, max) = block_box_bounds(2, 64, 2);
        assert!(interaction_in_reach(eye, look, min, max, 0));
        // Block (4,64,2): closest point (4,65,2) is ~3.9 from the eye:
        // out of survival reach, inside creative reach.
        let (min, max) = block_box_bounds(4, 64, 2);
        assert!(!interaction_in_reach(eye, look, min, max, 0));
        assert!(interaction_in_reach(eye, look, min, max, 1));
    }

    #[test]
    fn interaction_behind_player_is_rejected() {
        let eye = [0.5, 64.0 + EYE_HEIGHT, 0.5];
        let look = look_direction(0.0, 0.0); // +Z, so -Z is behind
        let (min, max) = block_box_bounds(0, 64, -3);
        assert!(!interaction_in_reach(eye, look, min, max, 0));
        assert!(!interaction_in_reach(eye, look, min, max, 1));
        // Same cell in front (+Z) is accepted.
        let (min, max) = block_box_bounds(0, 64, 2);
        assert!(interaction_in_reach(eye, look, min, max, 0));
    }

    #[test]
    fn entity_aabb_reach_uses_entity_bounds_not_center() {
        let eye = [0.5, 64.0 + EYE_HEIGHT, 0.5];
        let look = look_direction(0.0, 0.0); // +Z
        // Zombie-sized box (half-width 0.3) three blocks east of the eye
        // along +Z: AABB face is within survival reach even though the
        // center-to-eye distance would also be measured from the eye.
        let (min, max) = entity_box_bounds(0.5, 64.0, 3.5, 0.3, 1.95);
        assert!(interaction_in_reach(eye, look, min, max, 0));
        // Center 4.5 away: AABB face at 4.2 > 3.0 survival, < 5.0 creative.
        let (min, max) = entity_box_bounds(0.5, 64.0, 5.0, 0.3, 1.95);
        assert!(!interaction_in_reach(eye, look, min, max, 0));
        assert!(interaction_in_reach(eye, look, min, max, 1));
    }

    #[test]
    fn segment_los_is_blocked_by_intervening_wall_cell() {
        let eye = [0.5, 65.0, 0.5];
        let wall = |x: i32, y: i32, z: i32| x == 2 && y == 65 && z == 0;
        // Segment to a target face at x=3 crosses the wall cell (2,65,0).
        assert!(segment_crosses_blocking(eye, [3.0, 65.0, 0.5], None, wall));
        // Excluding the wall cell (it is the target) clears the segment.
        assert!(!segment_crosses_blocking(
            eye,
            [3.0, 65.0, 0.5],
            Some((2, 65, 0)),
            wall
        ));
        // A clear segment is never blocked.
        assert!(!segment_crosses_blocking(eye, [0.5, 65.0, 3.0], None, wall));
    }

    #[test]
    fn block_drop_spawn_stays_within_vanilla_scatter_bounds() {
        let pos = BlockPos::new(10, 64, -5);
        for tick in 0..32_u64 {
            let (p, v) = random_block_drop_spawn(pos, tick, 1);
            assert!((10.25..=10.75).contains(&p[0]));
            assert!((64.25..=64.75).contains(&p[1]));
            assert!((-4.75..=-4.25).contains(&p[2]));
            assert!((-0.1..=0.1).contains(&v[0]));
            assert!((v[1] - 0.2).abs() < f64::EPSILON);
            assert!((-0.1..=0.1).contains(&v[2]));
        }
    }
}
