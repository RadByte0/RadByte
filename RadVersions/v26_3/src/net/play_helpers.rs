//! Play-state movement validation, chunk streaming sync, inventory sync, and pick-item helpers.

use super::*;

use crate::world::anvil::ChunkColumn;

pub(super) async fn sync_player_inventory(
    state: &ServerState,
    entity_id: i32,
    inventory: &std::sync::Mutex<PlayerInventory>,
    tx: &OutboundSender,
) {
    let (saved_slots, selected_hotbar, pkt) = {
        let inv_guard = inventory.lock().unwrap();
        let saved_slots = inv_guard
            .slots
            .iter()
            .zip(inv_guard.slot_components.iter())
            .map(|(s, c)| SavedSlot {
                count: s.count,
                item_id: s.item_id,
                components: c.clone(),
            })
            .collect();
        let pkt = inv_guard.to_container_set_content_stacks();
        (saved_slots, inv_guard.selected_hotbar, pkt)
    };
    if let Some(p) = state.players.write().get_mut(&entity_id) {
        p.inventory = saved_slots;
        p.selected_hotbar = selected_hotbar;
    }
    if let Ok(bytes) = encode_to_bytes(&pkt) {
        let _ = tx.try_send(bytes);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_player_move(
    state: &ServerState,
    entity_id: i32,
    tx: &OutboundSender,
    loaded_chunks: &mut HashSet<(i32, i32)>,
    cur_x: &mut f64,
    cur_y: &mut f64,
    cur_z: &mut f64,
    cur_yaw: &mut f32,
    cur_pitch: &mut f32,
    cur_cx: &mut i32,
    cur_cz: &mut i32,
    new_pos: Option<(f64, f64, f64)>,
    new_rot: Option<(f32, f32)>,
    elapsed_secs: f64,
    effective_view_distance: i32,
) {
    // Ignore stale client movement packets while a server-initiated teleport is unconfirmed.
    if let Some(p) = state.players.read().get(&entity_id)
        && p.pending_teleport_id.is_some()
    {
        return;
    }

    let (nx, ny, nz) = new_pos.unwrap_or((*cur_x, *cur_y, *cur_z));
    let (nyaw, npitch) = new_rot.unwrap_or((*cur_yaw, *cur_pitch));

    let (player_mode, cur_dim) = state.players.read().get(&entity_id).map_or(
        (
            state.config.game_mode,
            crate::world::worldgen::DimensionId::Overworld,
        ),
        |p| (p.game_mode, p.dimension),
    );

    let on_ground = {
        let mut world = state.world.write();
        if new_pos.is_some() {
            let max_world = f64::from(state.config.max_world_size);
            let within_world = nx.abs() <= max_world && nz.abs() <= max_world;
            let allow_flight = player_mode == 1 || player_mode == 3;
            let noclip = player_mode == 3;
            let validation = crate::world::physics::validate_player_move_with_pose_in_with(
                &mut world,
                cur_dim,
                (*cur_x, *cur_y, *cur_z),
                (nx, ny, nz),
                elapsed_secs,
                allow_flight,
                noclip,
                1.8,
                state.registries.provider().as_ref(),
            );
            if !within_world || validation != MoveValidation::Accepted {
                if let Some(p) = state.players.write().get_mut(&entity_id) {
                    p.pending_teleport_id = Some(99);
                }
                if let Ok(bytes) = encode_to_bytes(&SynchronizePlayerPosition {
                    teleport_id: VarInt(99),
                    x: *cur_x,
                    y: *cur_y,
                    z: *cur_z,
                    vx: 0.0,
                    vy: 0.0,
                    vz: 0.0,
                    yaw: *cur_yaw,
                    pitch: *cur_pitch,
                    flags: 0,
                }) {
                    let _ = tx.try_send(bytes);
                }
                return;
            }
        }
        crate::world::physics::is_player_on_ground_in_with(
            &mut world,
            cur_dim,
            nx,
            ny,
            nz,
            state.registries.provider().as_ref(),
        )
    };
    let resets_fall = player_mode == 1 || player_mode == 3 || {
        let mut world = state.world.write();
        let bx = nx.floor() as i32;
        let by = ny.floor() as i32;
        let bz = nz.floor() as i32;
        let feet = world.get_block_in(cur_dim, bx, by, bz);
        let below = world.get_block_in(cur_dim, bx, by - 1, bz);
        let is_fall_negating = |st: u16| -> bool {
            state.registries.is_fluid_state(st)
                || state.registries.block_by_state(st).is_some_and(|b| {
                    matches!(
                        b.name.as_str(),
                        "minecraft:ladder"
                            | "minecraft:vine"
                            | "minecraft:weeping_vines"
                            | "minecraft:weeping_vines_plant"
                            | "minecraft:twisting_vines"
                            | "minecraft:twisting_vines_plant"
                            | "minecraft:scaffolding"
                            | "minecraft:cobweb"
                            | "minecraft:powder_snow"
                            | "minecraft:sweet_berry_bush"
                            | "minecraft:slime_block"
                            | "minecraft:honey_block"
                            | "minecraft:water"
                    )
                })
        };
        is_fall_negating(feet) || is_fall_negating(below)
    };

    let dx_raw = ((nx * 4096.0) - (*cur_x * 4096.0)).round() as i64;
    let dy_raw = ((ny * 4096.0) - (*cur_y * 4096.0)).round() as i64;
    let dz_raw = ((nz * 4096.0) - (*cur_z * 4096.0)).round() as i64;
    let delta_i16 = (
        i16::try_from(dx_raw).ok(),
        i16::try_from(dy_raw).ok(),
        i16::try_from(dz_raw).ok(),
    );

    *cur_x = nx;
    *cur_y = ny;
    *cur_z = nz;
    *cur_yaw = nyaw;
    *cur_pitch = npitch;

    let mut fall_damage = 0.0f32;
    if let Some(session) = state.players.write().get_mut(&entity_id) {
        let was_on_ground = session.on_ground;
        session.x = nx;
        session.y = ny;
        session.z = nz;
        session.yaw = nyaw;
        session.pitch = npitch;
        session.on_ground = on_ground;

        if resets_fall {
            session.fall_start_y = None;
        } else if !on_ground {
            let peak = session.fall_start_y.map_or(ny, |prev| prev.max(ny));
            session.fall_start_y = Some(peak);
        } else {
            if !was_on_ground && let Some(start_y) = session.fall_start_y.take() {
                fall_damage = crate::gameplay::survival::compute_fall_damage((start_y - ny) as f32);
            }
            session.fall_start_y = None;
        }
    }

    if fall_damage > 0.0 {
        apply_player_damage(state, entity_id, fall_damage, nyaw, None).await;
    } else if player_mode != 1
        && player_mode != 3
        && ny < f64::from(crate::world::anvil::MIN_WORLD_Y - 64)
    {
        apply_player_damage(state, entity_id, 4.0, nyaw, None).await;
    }

    let cur_dim = state
        .players
        .read()
        .get(&entity_id)
        .map_or(crate::world::worldgen::DimensionId::Overworld, |p| {
            p.dimension
        });
    let yaw_byte = deg_to_angle(nyaw);
    let pitch_byte = deg_to_angle(npitch);
    if let (Some(dx), Some(dy), Some(dz)) = delta_i16 {
        state
            .broadcast_in_dimension_except(
                cur_dim,
                &MoveEntityPosRot {
                    entity_id: VarInt(entity_id),
                    steps: Vec::new(),
                    dx,
                    dy,
                    dz,
                    yaw: yaw_byte,
                    pitch: pitch_byte,
                    on_ground,
                },
                Some(entity_id),
            )
            .await;
    } else {
        state
            .broadcast_in_dimension_except(
                cur_dim,
                &rad_core::packet::play::TeleportEntity {
                    entity_id: VarInt(entity_id),
                    x: nx,
                    y: ny,
                    z: nz,
                    vx: 0.0,
                    vy: 0.0,
                    vz: 0.0,
                    yaw: nyaw,
                    pitch: npitch,
                    flags: 0,
                    on_ground,
                },
                Some(entity_id),
            )
            .await;
    }
    if new_rot.is_some() {
        state
            .broadcast_in_dimension_except(
                cur_dim,
                &RotateHead {
                    entity_id: VarInt(entity_id),
                    head_yaw: yaw_byte,
                },
                Some(entity_id),
            )
            .await;
    }

    let new_cx = (nx / 16.0).floor() as i32;
    let new_cz = (nz / 16.0).floor() as i32;
    sync_player_chunks(
        state,
        tx,
        cur_dim,
        loaded_chunks,
        cur_cx,
        cur_cz,
        new_cx,
        new_cz,
        effective_view_distance,
        false,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn sync_player_chunks(
    state: &ServerState,
    tx: &OutboundSender,
    dim: crate::world::worldgen::DimensionId,
    loaded_chunks: &mut HashSet<(i32, i32)>,
    cur_cx: &mut i32,
    cur_cz: &mut i32,
    new_cx: i32,
    new_cz: i32,
    view_distance: i32,
    force_resync: bool,
) {
    if force_resync || new_cx != *cur_cx || new_cz != *cur_cz {
        *cur_cx = new_cx;
        *cur_cz = new_cz;
        let ordered =
            crate::world::async_chunks::prioritized_chunk_queue((new_cx, new_cz), view_distance);
        let loaded_vec: Vec<(i32, i32)> = loaded_chunks.iter().copied().collect();
        let to_unload = crate::world::async_chunks::chunks_to_unload(
            (new_cx, new_cz),
            view_distance,
            &loaded_vec,
        );
        let desired: HashSet<(i32, i32)> = ordered.iter().copied().collect();
        let mut batch = BytesMut::with_capacity(4096);
        let _ = encode_packet(
            &SetChunkCacheCenter {
                chunk_x: VarInt(new_cx),
                chunk_z: VarInt(new_cz),
            },
            &mut batch,
        );
        for (cx, cz) in to_unload {
            let _ = encode_packet(
                &UnloadChunk {
                    chunk_x: cx,
                    chunk_z: cz,
                },
                &mut batch,
            );
        }
        if !tx.send_wait(batch.freeze()).await {
            return;
        }
        let to_load: Vec<_> = ordered
            .into_iter()
            .filter(|pos| !loaded_chunks.contains(pos))
            .collect();
        state.ensure_chunks_extras_loaded(dim, &to_load).await;

        // Generate in nearest-first waves so the client receives the closest
        // chunks while the rest still build. Generation never holds the world
        // lock; each wave is inserted under a short write lock, and its
        // packets are sent before the next wave starts.
        let generation = state.world.read().prepare_generation(dim);
        let planned: HashSet<(i32, i32)> = to_load.iter().copied().collect();
        let mut columns: std::collections::HashMap<(i32, i32), ChunkColumn> =
            std::collections::HashMap::with_capacity(to_load.len());
        let mut sent: HashSet<(i32, i32)> = HashSet::with_capacity(to_load.len());

        for wave in crate::world::async_chunks::chunk_waves(
            &to_load,
            crate::world::async_chunks::CHUNK_STREAM_WAVE_SIZE,
        ) {
            let generated = generation.generate(wave.to_vec());
            let inserted = state.world.write().insert_generated_chunks(dim, generated);
            for (cx, cz, col) in inserted {
                columns.insert((cx, cz), col);
            }

            // Chunk packets seed border light from neighbour columns, so only
            // send a chunk once all of its planned orthogonal neighbours have
            // been generated. This keeps packet bytes identical to the old
            // all-at-once lookup while letting nearest chunks go out early.
            let mut packet_batch = BytesMut::with_capacity(16 * 4096);
            let mut packets_in_batch = 0usize;
            for &(cx, cz) in &to_load {
                if sent.contains(&(cx, cz)) || !columns.contains_key(&(cx, cz)) {
                    continue;
                }
                let neighbors = [(cx - 1, cz), (cx + 1, cz), (cx, cz - 1), (cx, cz + 1)];
                if neighbors
                    .iter()
                    .any(|n| planned.contains(n) && !columns.contains_key(n))
                {
                    continue;
                }
                let col = &columns[&(cx, cz)];
                let neighbor_cols: [Option<&ChunkColumn>; 4] = neighbors.map(|n| columns.get(&n));
                let pkt = {
                    let world = state.world.read();
                    world.chunk_packet_from_column(col, dim, cx, cz, &neighbor_cols)
                };
                let _ = encode_packet(&pkt, &mut packet_batch);
                sent.insert((cx, cz));
                packets_in_batch += 1;
                if packets_in_batch == 16 {
                    if !tx
                        .send_wait(std::mem::take(&mut packet_batch).freeze())
                        .await
                    {
                        return;
                    }
                    packet_batch = BytesMut::with_capacity(16 * 4096);
                    packets_in_batch = 0;
                }
            }
            if packets_in_batch > 0
                && !tx
                    .send_wait(std::mem::take(&mut packet_batch).freeze())
                    .await
            {
                return;
            }
            // Yield so the tick loop and other sessions run between waves.
            tokio::task::yield_now().await;
        }
        *loaded_chunks = desired;
    }
}

pub(super) fn is_spawn_protected(
    cfg: &ServerConfig,
    dim: crate::world::worldgen::DimensionId,
    pos: BlockPos,
) -> bool {
    if cfg.spawn_protection <= 0 || dim != crate::world::worldgen::DimensionId::Overworld {
        return false;
    }
    let sx = cfg.spawn_x.floor() as i32;
    let sz = cfg.spawn_z.floor() as i32;
    (pos.x - sx).abs().max((pos.z - sz).abs()) <= cfg.spawn_protection
}

pub(super) fn block_state_to_pick_item_id(
    block_state: u16,
    regs: &crate::registries::Version26_3Registries,
) -> Option<i32> {
    if block_state == 0 {
        return None;
    }
    let block = regs.block_by_state(block_state)?;
    let item_name = match block.name.as_str() {
        "minecraft:redstone_wire" => "minecraft:redstone",
        "minecraft:wall_torch" => "minecraft:torch",
        "minecraft:soul_wall_torch" => "minecraft:soul_torch",
        "minecraft:redstone_wall_torch" => "minecraft:redstone_torch",
        "minecraft:water" | "minecraft:flowing_water" => "minecraft:water_bucket",
        "minecraft:lava" | "minecraft:flowing_lava" => "minecraft:lava_bucket",
        other => other,
    };
    regs.item_by_name(item_name)
}
