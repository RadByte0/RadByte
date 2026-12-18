//! Play-state movement validation, chunk streaming sync, inventory sync, and pick-item helpers.

use std::collections::{HashMap, VecDeque};
use std::hash::BuildHasher;

use rustc_hash::{FxHashMap, FxHashSet};

use super::*;

use crate::world::anvil::{ChunkColumn, ChunkPacketCache, LightTables};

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

/// World guard held by [`WorldMoveLookup`]: a read lock while every queried
/// chunk is cached, replaced by the write lock on the first cached miss
/// (loading/generation mutates the chunk store).
enum WorldMoveGuard<'a> {
    Read(parking_lot::RwLockReadGuard<'a, crate::world::WorldState>),
    Write(parking_lot::RwLockWriteGuard<'a, crate::world::WorldState>),
}

/// [`rad_version::physics::BlockCollisionLookup`] over the live world in one
/// dimension, for the budget-aware common movement validator. (The
/// `crate::world::physics` adapter only exposes the stateless validator,
/// which cannot accumulate credit across packets.)
///
/// Queries start under a world *read* lock and are answered from cached
/// chunks only. The first cached-chunk miss drops the read guard (the lock is
/// not reentrant) and continues under `world.write()`, which may load or
/// generate the chunk. The guard never outlives the validator call, so
/// callers can take player locks immediately afterwards.
struct WorldMoveLookup<'a> {
    lock: &'a RwLock<crate::world::WorldState>,
    dim: crate::world::worldgen::DimensionId,
    guard: Option<WorldMoveGuard<'a>>,
}

impl<'a> WorldMoveLookup<'a> {
    fn new(
        lock: &'a RwLock<crate::world::WorldState>,
        dim: crate::world::worldgen::DimensionId,
    ) -> Self {
        Self {
            lock,
            dim,
            guard: Some(WorldMoveGuard::Read(lock.read())),
        }
    }
}

impl rad_version::physics::BlockCollisionLookup for WorldMoveLookup<'_> {
    fn get_block_state(&mut self, x: i32, y: i32, z: i32) -> u16 {
        if let Some(WorldMoveGuard::Write(world)) = self.guard.as_mut() {
            return world.get_block_in(self.dim, x, y, z);
        }
        if let Some(WorldMoveGuard::Read(world)) = self.guard.as_ref()
            && let Some(block) = world.cached_block_in(self.dim, x, y, z)
        {
            return block;
        }
        // Cached-chunk miss: drop the read guard before taking the write
        // lock, then stay on the write path for the rest of the validation.
        if matches!(self.guard, Some(WorldMoveGuard::Read(_))) {
            self.guard = None;
            self.guard = Some(WorldMoveGuard::Write(self.lock.write()));
        }
        match self.guard.as_mut() {
            Some(WorldMoveGuard::Write(world)) => world.get_block_in(self.dim, x, y, z),
            _ => 0,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_player_move(
    state: &ServerState,
    entity_id: i32,
    tx: &OutboundSender,
    streamer: &ChunkStreamerHandle,
    cur_x: &mut f64,
    cur_y: &mut f64,
    cur_z: &mut f64,
    cur_yaw: &mut f32,
    cur_pitch: &mut f32,
    new_pos: Option<(f64, f64, f64)>,
    new_rot: Option<(f32, f32)>,
    elapsed_secs: f64,
    budget: &mut rad_version::physics::MovementBudget,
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

    // Plan 8.4: collision validation first runs read-only against cached
    // chunks (falling back to the world write lock only on a cached miss),
    // then the on-ground probe and fall-negating check run under one short
    // `world.write()` acquisition. No world guard is held while a players
    // lock is taken.
    if new_pos.is_some() {
        let max_world = f64::from(state.config.max_world_size);
        let within_world = nx.abs() <= max_world && nz.abs() <= max_world;
        let allow_flight = player_mode == 1 || player_mode == 3;
        let noclip = player_mode == 3;
        let validation = {
            let mut lookup = WorldMoveLookup::new(&state.world, cur_dim);
            rad_version::physics::validate_player_move_with_pose_lookup_with_budget(
                &mut lookup,
                crate::world::anvil::MIN_WORLD_Y,
                (*cur_x, *cur_y, *cur_z),
                (nx, ny, nz),
                elapsed_secs,
                allow_flight,
                noclip,
                1.8,
                state.registries.provider().as_ref(),
                budget,
            )
        };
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
    let (on_ground, resets_fall) = {
        let mut world = state.world.write();
        let on_ground = crate::world::physics::is_player_on_ground_in_with(
            &mut world,
            cur_dim,
            nx,
            ny,
            nz,
            state.registries.provider().as_ref(),
        );
        let resets_fall = player_mode == 1 || player_mode == 3 || {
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
        (on_ground, resets_fall)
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
    // View-distance-filtered broadcast (plan 8.16), matching mob movement in
    // `tick.rs`: only players in the same dimension within view distance of
    // the mover receive the update. Move (or teleport fallback) and
    // RotateHead are framed into one buffer — move first, rotate second,
    // exactly as the two former broadcasts ordered them — so each recipient
    // gets a single outbound frame. A failed move encode falls through to
    // the rotate-only broadcast, preserving the former independent sends.
    let mut move_batch = BytesMut::with_capacity(64);
    let move_encoded = if let (Some(dx), Some(dy), Some(dz)) = delta_i16 {
        encode_packet(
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
            &mut move_batch,
        )
        .is_ok()
    } else {
        encode_packet(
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
            &mut move_batch,
        )
        .is_ok()
    };
    if !move_encoded {
        move_batch.clear();
    }
    if new_rot.is_some() {
        let mut head_batch = BytesMut::with_capacity(16);
        if encode_packet(
            &RotateHead {
                entity_id: VarInt(entity_id),
                head_yaw: yaw_byte,
            },
            &mut head_batch,
        )
        .is_ok()
        {
            move_batch.extend_from_slice(&head_batch);
        }
    }
    if !move_batch.is_empty() {
        state
            .broadcast_bytes_in_view_distance_except(
                cur_dim,
                (nx, nz),
                move_batch.freeze(),
                Some(entity_id),
            )
            .await;
    }

    let new_cx = (nx / 16.0).floor() as i32;
    let new_cz = (nz / 16.0).floor() as i32;
    // Record the desired chunk center and return immediately. Chunk
    // generation runs on the per-session background streamer task, so the
    // play loop keeps reading movement packets instead of stalling for a
    // whole generation wave (which previously caused periodic freezes and
    // rubber-banding while exploring).
    streamer.request(ChunkSyncRequest {
        dim: cur_dim,
        cx: new_cx,
        cz: new_cz,
        view_distance: effective_view_distance,
        force: false,
    });
}

/// Size of the first chunk wave sent right after login.
///
/// Nine chunks form the 3x3 around the spawn chunk: the player's chunk plus
/// the four orthogonal neighbours its packet seeds border light from. A small
/// first wave lets the client render the player's surroundings before the rest
/// of the view distance has been generated.
pub(super) const FIRST_CHUNK_WAVE_SIZE: usize = 9;

/// Splits a nearest-first chunk queue into initial streaming waves.
///
/// The first wave is small ([`FIRST_CHUNK_WAVE_SIZE`]) so a joining player can
/// appear quickly; the remaining coordinates are split into bounded
/// [`crate::world::async_chunks::CHUNK_STREAM_WAVE_SIZE`] waves. Input order is
/// preserved and every coordinate appears in exactly one wave.
pub(super) fn initial_chunk_waves(coords: &[(i32, i32)]) -> impl Iterator<Item = &[(i32, i32)]> {
    let first = FIRST_CHUNK_WAVE_SIZE.min(coords.len());
    let (head, tail) = coords.split_at(first);
    std::iter::once(head)
        .chain(crate::world::async_chunks::chunk_waves(
            tail,
            crate::world::async_chunks::CHUNK_STREAM_WAVE_SIZE,
        ))
        .filter(|wave| !wave.is_empty())
}

/// Returns the coordinates in `order` that can be encoded now.
///
/// A coordinate is ready when it was not sent yet, its column is available,
/// and every planned orthogonal neighbour is available too: chunk packets seed
/// border light from neighbour columns.
fn ready_chunk_coords<S1: BuildHasher, S2: BuildHasher, S3: BuildHasher>(
    order: &[(i32, i32)],
    planned: &HashSet<(i32, i32), S1>,
    columns: &HashMap<(i32, i32), std::sync::Arc<ChunkColumn>, S2>,
    sent: &HashSet<(i32, i32), S3>,
) -> Vec<(i32, i32)> {
    order
        .iter()
        .copied()
        .filter(|&(cx, cz)| {
            !sent.contains(&(cx, cz))
                && columns.contains_key(&(cx, cz))
                && [(cx - 1, cz), (cx + 1, cz), (cx, cz - 1), (cx, cz + 1)]
                    .iter()
                    .all(|n| !planned.contains(n) || columns.contains_key(n))
        })
        .collect()
}

/// Incremental nearest-first chunk-packet streamer that never generates under
/// the world lock.
///
/// Columns are generated through [`crate::world::GenerationHandles`] on
/// rayon's pool without holding the world lock, inserted under a short write
/// lock, and encoded from the stream's own `Arc` snapshots (plan 8.5): the
/// world detaches its copy via `Arc::make_mut` on later mutation, so the
/// streamer's allocation — and therefore the packet it encodes — can never
/// observe post-insert world edits. A chunk is encoded at most once, and
/// only when its planned orthogonal neighbours are available.
pub(super) struct ChunkStream {
    dim: crate::world::worldgen::DimensionId,
    generation: crate::world::GenerationHandles,
    light_tables: std::sync::Arc<LightTables>,
    /// World-shared framed-packet cache (plan 8.10): repeated encodes of
    /// the same chunk version by any player replay cached bytes instead
    /// of recomputing lighting.
    packet_cache: std::sync::Arc<ChunkPacketCache>,
    order: Vec<(i32, i32)>,
    planned: FxHashSet<(i32, i32)>,
    /// Snapshot `Arc`s returned by `insert_generated_chunks` (plan 8.5):
    /// shared with the world until a world-side `Arc::make_mut` mutation
    /// detaches the world's copy, never the other way around.
    columns: FxHashMap<(i32, i32), std::sync::Arc<ChunkColumn>>,
    sent: FxHashSet<(i32, i32)>,
    /// Ready coords from the last scan, reused across encode groups:
    /// rescanning the whole order per 4-packet group was O(order) with
    /// SipHash lookups each; readiness only grows as waves land, so the
    /// list is recomputed only when a wave inserted new columns.
    ready_cache: VecDeque<(i32, i32)>,
    ready_dirty: bool,
}

impl ChunkStream {
    /// Creates a stream for `order` (nearest-first priority).
    ///
    /// Takes the world read lock only long enough to clone generation handles.
    pub(super) fn new(
        state: &ServerState,
        dim: crate::world::worldgen::DimensionId,
        order: &[(i32, i32)],
    ) -> Self {
        let world = state.world.read();
        let generation = world.prepare_generation(dim);
        let light_tables = world.light_tables_arc();
        let packet_cache = world.packet_cache_arc();
        drop(world);
        Self {
            dim,
            generation,
            light_tables,
            packet_cache,
            order: order.to_vec(),
            planned: order.iter().copied().collect(),
            columns: FxHashMap::default(),
            sent: FxHashSet::default(),
            ready_cache: VecDeque::new(),
            ready_dirty: true,
        }
    }

    /// Generates one `wave` (rayon, no world lock held) and inserts the
    /// resulting columns under a short write lock.
    ///
    /// The rayon/`spawn_blocking` batch runs off the tokio runtime (see
    /// [`crate::world::GenerationHandles::generate_wave_async`]) so
    /// generation never parks a tokio worker (plan 8.15).
    pub(super) async fn generate_wave_async(&mut self, state: &ServerState, wave: &[(i32, i32)]) {
        let generated = self.generation.generate_wave_async(wave.to_vec()).await;
        let coords: Vec<(i32, i32)> = generated.iter().map(|(cx, cz, ..)| (*cx, *cz)).collect();
        self.insert_generated(state, generated);
        self.materialize_end_ship_elytra(state, &coords).await;
    }

    /// End Ship elytra (Wave 21 coordination): when an End chunk that hosts
    /// the ship cabin is generated/loaded, ensure its elytra item entity
    /// exists and broadcast it. `ensure_end_ship_elytra_entity` is the
    /// once-per-session guard (documented persisted-taken-set gap in
    /// `end.rs`); non-ship End chunks are a cheap hash miss.
    async fn materialize_end_ship_elytra(&self, state: &ServerState, coords: &[(i32, i32)]) {
        if self.dim != crate::world::worldgen::DimensionId::End || coords.is_empty() {
            return;
        }
        let seed = state.level_meta.read().random_seed;
        let mut spawned = Vec::new();
        {
            let mut entities = state.entities.write();
            for &(cx, cz) in coords {
                let Some(id) =
                    crate::world_core::worldgen::vanilla::end::ensure_end_ship_elytra_entity(
                        &mut entities,
                        &state.registries,
                        seed,
                        cx,
                        cz,
                        &mut || {
                            state
                                .next_entity_id
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                        },
                    )
                else {
                    continue;
                };
                if let Some(item) = entities
                    .all_dropped_items()
                    .find(|item| item.entity_id == id)
                {
                    spawned.push((
                        item.to_spawn_packet_with(&state.registries.entities),
                        item.to_metadata_packet(),
                    ));
                }
            }
        }
        for (spawn, meta) in spawned {
            state
                .broadcast_in_dimension_except(
                    crate::world::worldgen::DimensionId::End,
                    &spawn,
                    None,
                )
                .await;
            state
                .broadcast_in_dimension_except(
                    crate::world::worldgen::DimensionId::End,
                    &meta,
                    None,
                )
                .await;
        }
    }

    fn insert_generated(
        &mut self,
        state: &ServerState,
        generated: Vec<(i32, i32, ChunkColumn, bool)>,
    ) {
        let inserted = state
            .world
            .write()
            .insert_generated_chunks(self.dim, generated);
        if !inserted.is_empty() {
            self.ready_dirty = true;
        }
        self.columns
            .extend(inserted.into_iter().map(|(cx, cz, col)| ((cx, cz), col)));
    }

    /// Encodes up to `limit` ready chunk packets into `packets` and returns
    /// the coordinates encoded by this call.
    ///
    /// Ready means unsent, generated, and with every planned orthogonal
    /// neighbour available (see [`ready_chunk_coords`]). Packets are built
    /// from the stream's own columns and captured light tables (no world
    /// lock); the caller decides how packets are grouped into outbound
    /// frames.
    pub(super) fn encode_ready_limited(
        &mut self,
        state: &ServerState,
        packets: &mut BytesMut,
        limit: usize,
    ) -> Vec<(i32, i32)> {
        if self.ready_dirty {
            self.ready_cache =
                ready_chunk_coords(&self.order, &self.planned, &self.columns, &self.sent)
                    .into_iter()
                    .collect();
            self.ready_dirty = false;
        }
        let mut encoded = Vec::new();
        while encoded.len() < limit {
            let Some((cx, cz)) = self.ready_cache.pop_front() else {
                break;
            };
            if self.sent.contains(&(cx, cz)) {
                continue;
            }
            let Some(col) = self.columns.get(&(cx, cz)) else {
                continue;
            };
            let neighbors = [(cx - 1, cz), (cx + 1, cz), (cx, cz - 1), (cx, cz + 1)];
            let neighbor_cols: [Option<&ChunkColumn>; 4] =
                neighbors.map(|n| self.columns.get(&n).map(|arc| &**arc));
            let section_range = ChunkColumn::section_range_for(self.dim.min_y(), self.dim.height());
            // Reuse the world-shared framed packet when this exact column
            // version (dimension, revision, dirty/vanilla-light state,
            // neighbour light borders, dimension window, light tables) was
            // already encoded for another player or an earlier sync
            // (plan 8.10). The dimension is part of the key (plan item
            // A2): Nether and End share a section window, so without it
            // their packets at the same coordinates would alias. The key
            // is derived from this stream's own column snapshots, so
            // snapshot semantics are unchanged.
            let cache_key = col.packet_cache_key(
                self.dim,
                cx,
                cz,
                std::sync::Arc::as_ptr(&self.light_tables) as usize,
                neighbor_cols,
                &section_range,
            );
            // Stored light (Wave 19): when the world holds valid stored
            // light computed against this snapshot's column revision,
            // overlay it instead of packet-time light — the same rule
            // `WorldState::chunk_packet_in` applies via
            // `apply_stored_light`. The framed cache is *bypassed*
            // (neither read nor written) in that case, deliberately:
            // `packet_cache_key` fingerprints revision/dirty/vanilla
            // light but not the stored-light storage, and a neighbour
            // border spill can change stored sections without changing
            // this column's key inputs, so a cached packet-time frame
            // could go stale. Bypassing is the safe option until the
            // cache key grows a stored-light revision fingerprint
            // (RadWorld anvil, read-only for this wave).
            //
            // Revision equality is the snapshot-safety condition: an
            // edit after this snapshot was taken bumps the live column
            // revision and relights storage against it, so the stored
            // `column_revision` then differs from the snapshot's and the
            // overlay is skipped (packet-time compute on the snapshot,
            // as before).
            let stored_sections = {
                let world = state.world.read();
                world
                    .stored_light(self.dim, cx, cz)
                    .filter(|storage| storage.column_revision() == col.revision)
                    .map(|storage| storage.packet_sections(section_range.start, section_range.end))
            };
            if stored_sections.is_none()
                && let Some(cached) = self.packet_cache.get(&cache_key)
            {
                packets.extend_from_slice(&cached);
                self.sent.insert((cx, cz));
                encoded.push((cx, cz));
                continue;
            }
            // Light tables are captured at stream creation: encoding no
            // longer holds the world read lock for the whole lighting
            // computation.
            let mut pkt = col.to_packet_with_tables_and_neighbors_dim(
                cx,
                cz,
                &self.light_tables,
                neighbor_cols,
                section_range,
            );
            if let Some(sections) = &stored_sections {
                pkt.sky_light_mask.clone_from(&sections.sky_light_mask);
                pkt.block_light_mask.clone_from(&sections.block_light_mask);
                pkt.empty_sky_light_mask
                    .clone_from(&sections.empty_sky_light_mask);
                pkt.empty_block_light_mask
                    .clone_from(&sections.empty_block_light_mask);
                pkt.sky_lights.clone_from(&sections.sky_lights);
                pkt.block_lights.clone_from(&sections.block_lights);
            }
            // Encode to a scratch buffer first so a failed encode leaves
            // `packets` untouched (and uncached), matching the retry
            // semantics below.
            let mut framed = BytesMut::with_capacity(4096);
            if encode_packet(&pkt, &mut framed).is_ok() {
                let framed = framed.freeze();
                // Stored-light frames stay out of the shared cache (see
                // the bypass rationale above): the cache key cannot
                // distinguish stored-light vintages.
                if stored_sections.is_none() {
                    self.packet_cache.insert(cache_key, framed.clone());
                }
                packets.extend_from_slice(&framed);
                self.sent.insert((cx, cz));
                encoded.push((cx, cz));
            } else {
                self.ready_cache.push_front((cx, cz));
                break;
            }
        }
        encoded
    }

    pub(super) fn encode_ready(&mut self, state: &ServerState, packets: &mut BytesMut) -> usize {
        self.encode_ready_limited(state, packets, usize::MAX).len()
    }

    /// Coordinates whose packets were encoded successfully.
    pub(super) fn sent_chunks(&self) -> impl Iterator<Item = (i32, i32)> + '_ {
        self.sent.iter().copied()
    }
}

/// Chunk packets encoded per outbound frame by the background streamer.
///
/// Sending a generated wave as one giant frame made clients hitch on the
/// burst; small groups with yields between them smooth delivery without
/// changing framing (individual Play packets always remain valid, with or
/// without `ChunkBatch` grouping).
const STREAMER_SEND_GROUP: usize = 4;

/// A desired chunk-sync state recorded by the play task for the background
/// streamer to fulfil (latest request wins).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ChunkSyncRequest {
    /// Dimension the desired set applies to.
    pub dim: crate::world::worldgen::DimensionId,
    /// Desired center chunk X.
    pub cx: i32,
    /// Desired center chunk Z.
    pub cz: i32,
    /// View distance (chunk radius) around the center.
    pub view_distance: i32,
    /// Run even when the center/view are unchanged (e.g. view-distance change).
    pub force: bool,
}

fn sync_key_matches(a: ChunkSyncRequest, b: ChunkSyncRequest) -> bool {
    a.dim == b.dim && a.cx == b.cx && a.cz == b.cz && a.view_distance == b.view_distance
}

struct StreamerInner {
    /// Latest desired state not yet picked up by the streamer task.
    pending: Option<ChunkSyncRequest>,
    /// Set when the owning session ends; the streamer task exits.
    closed: bool,
    /// Chunks the client is known to have (sent and not unloaded since).
    loaded: HashSet<(i32, i32)>,
    /// Last fully completed sync; identical non-force requests are skipped.
    synced: Option<ChunkSyncRequest>,
}

/// Shared state between a play task (producer) and its streamer task
/// (sole consumer). At most one sync runs at a time for a session because
/// only the streamer task mutates `loaded`/`synced`.
struct StreamerShared {
    inner: std::sync::Mutex<StreamerInner>,
    notify: tokio::sync::Notify,
}

impl StreamerShared {
    fn new(loaded: HashSet<(i32, i32)>) -> Self {
        Self {
            inner: std::sync::Mutex::new(StreamerInner {
                pending: None,
                closed: false,
                loaded,
                synced: None,
            }),
            notify: tokio::sync::Notify::new(),
        }
    }

    fn lock_inner(&self) -> std::sync::MutexGuard<'_, StreamerInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Records `request` as the latest desired state, replacing any request
    /// that has not been picked up yet (coalescing: latest wins).
    fn request(&self, request: ChunkSyncRequest) {
        self.lock_inner().pending = Some(request);
        self.notify.notify_waiters();
    }

    fn take_pending(&self) -> Option<ChunkSyncRequest> {
        self.lock_inner().pending.take()
    }

    fn has_pending(&self) -> bool {
        self.lock_inner().pending.is_some()
    }

    fn is_closed(&self) -> bool {
        self.lock_inner().closed
    }

    fn close(&self) {
        self.lock_inner().closed = true;
        self.notify.notify_waiters();
    }
}

/// Handle owned by the play task; dropping it closes the streamer task.
///
/// The play task only calls [`ChunkStreamerHandle::request`] (a short lock
/// plus notify) when movement crosses into a new chunk, a teleport is
/// confirmed, the view distance changes, or the player respawns. All
/// generation, extras disk reads, and packet sending happen on the spawned
/// streamer task, so movement handling never blocks on chunk generation.
pub(super) struct ChunkStreamerHandle {
    shared: Arc<StreamerShared>,
}

impl ChunkStreamerHandle {
    /// Spawns the background streamer task and queues `initial` as the first
    /// desired state. `loaded_chunks` is the set already sent during the
    /// synchronous initial join streaming.
    pub(super) fn spawn(
        state: Arc<ServerState>,
        tx: OutboundSender,
        initial: ChunkSyncRequest,
        loaded_chunks: HashSet<(i32, i32)>,
    ) -> Self {
        let shared = Arc::new(StreamerShared::new(loaded_chunks));
        let task_shared = Arc::clone(&shared);
        tokio::spawn(async move {
            run_chunk_streamer(state, tx, task_shared).await;
        });
        let handle = Self { shared };
        handle.request(initial);
        handle
    }

    /// Records the latest desired chunk state without blocking.
    pub(super) fn request(&self, request: ChunkSyncRequest) {
        self.shared.request(request);
    }

    /// Signals the streamer task to exit at its next checkpoint.
    pub(super) fn close(&self) {
        self.shared.close();
    }
}

impl Drop for ChunkStreamerHandle {
    fn drop(&mut self) {
        self.shared.close();
    }
}

async fn wait_for_streamer_request(shared: &StreamerShared) -> Option<ChunkSyncRequest> {
    loop {
        let notified = shared.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if shared.lock_inner().closed {
            return None;
        }
        if let Some(request) = shared.take_pending() {
            return Some(request);
        }
        notified.await;
    }
}

async fn run_chunk_streamer(
    state: Arc<ServerState>,
    tx: OutboundSender,
    shared: Arc<StreamerShared>,
) {
    loop {
        let Some(request) = wait_for_streamer_request(&shared).await else {
            return;
        };
        if !run_chunk_sync_once(&state, &tx, &shared, request).await {
            return;
        }
    }
}

/// Runs one desired-state sync. Returns `false` when the session is gone
/// (closed or outbound failed) and the streamer task should exit.
///
/// Mirrors the former inline `sync_player_chunks` semantics: same desired
/// set, same centre/unload packets first, neighbour-gated encoding, and on
/// completion `loaded` is exactly the desired set. Two additions keep a
/// fast-moving player responsive without corrupting that bookkeeping:
/// sent chunks are recorded incrementally (so an aborted sync never causes
/// duplicates on the next run), and a newer pending request aborts the
/// remaining waves so the latest desired state runs next.
async fn run_chunk_sync_once(
    state: &ServerState,
    tx: &OutboundSender,
    shared: &StreamerShared,
    request: ChunkSyncRequest,
) -> bool {
    let (to_unload, to_load, desired) = {
        let inner = shared.lock_inner();
        if !request.force
            && inner
                .synced
                .is_some_and(|synced| sync_key_matches(synced, request))
        {
            return true;
        }
        let ordered = crate::world::async_chunks::prioritized_chunk_queue(
            (request.cx, request.cz),
            request.view_distance,
        );
        let loaded_vec: Vec<(i32, i32)> = inner.loaded.iter().copied().collect();
        let to_unload = crate::world::async_chunks::chunks_to_unload(
            (request.cx, request.cz),
            request.view_distance,
            &loaded_vec,
        );
        let desired: HashSet<(i32, i32)> = ordered.iter().copied().collect();
        let to_load: Vec<(i32, i32)> = ordered
            .into_iter()
            .filter(|pos| !inner.loaded.contains(pos))
            .collect();
        (to_unload, to_load, desired)
    };

    let mut batch = BytesMut::with_capacity(4096);
    let _ = encode_packet(
        &SetChunkCacheCenter {
            chunk_x: VarInt(request.cx),
            chunk_z: VarInt(request.cz),
        },
        &mut batch,
    );
    for &(cx, cz) in &to_unload {
        let _ = encode_packet(
            &UnloadChunk {
                chunk_x: cx,
                chunk_z: cz,
            },
            &mut batch,
        );
    }
    if !tx.send_wait(batch.freeze()).await {
        shared.close();
        return false;
    }
    {
        let mut inner = shared.lock_inner();
        for coord in &to_unload {
            inner.loaded.remove(coord);
        }
    }
    if shared.is_closed() {
        return false;
    }
    state
        .ensure_chunks_extras_loaded(request.dim, &to_load)
        .await;
    if shared.is_closed() {
        return false;
    }

    // Generate in nearest-first waves so the client receives the closest
    // chunks while the rest still build. Generation never holds the world
    // lock; each wave is inserted under a short write lock, and its packets
    // are sent in small groups (with yields) before the next wave starts.
    let mut stream = ChunkStream::new(state, request.dim, &to_load);
    for wave in crate::world::async_chunks::chunk_waves(
        &to_load,
        crate::world::async_chunks::CHUNK_STREAM_WAVE_SIZE,
    ) {
        if shared.has_pending() {
            return true;
        }
        stream.generate_wave_async(state, wave).await;
        loop {
            if shared.has_pending() {
                return true;
            }
            if shared.is_closed() {
                return false;
            }
            let mut packet_batch = BytesMut::with_capacity(STREAMER_SEND_GROUP * 4096);
            let encoded =
                stream.encode_ready_limited(state, &mut packet_batch, STREAMER_SEND_GROUP);
            if encoded.is_empty() {
                break;
            }
            if !packet_batch.is_empty() {
                // Group chunks as one ChunkBatch so the client applies them
                // together and acknowledges the group as a unit.
                let mut framed_batch = BytesMut::with_capacity(packet_batch.len() + 16);
                let _ = encode_packet(&rad_core::packet::play::ChunkBatchStart, &mut framed_batch);
                framed_batch.extend_from_slice(&packet_batch);
                let _ = encode_packet(
                    &rad_core::packet::play::ChunkBatchFinished {
                        batch_size: VarInt(encoded.len() as i32),
                    },
                    &mut framed_batch,
                );
                if !tx.send_wait(framed_batch.freeze()).await {
                    shared.close();
                    return false;
                }
            }
            {
                let mut inner = shared.lock_inner();
                inner.loaded.extend(encoded);
            }
            // Yield so the play task, tick loop, and other sessions run
            // between chunk groups instead of on one giant wave batch.
            tokio::task::yield_now().await;
        }
        tokio::task::yield_now().await;
    }

    {
        let mut inner = shared.lock_inner();
        inner.loaded = desired;
        inner.synced = Some(request);
    }
    true
}

/// Packet sea level (64) used by spawn resolution: a column is dry only
/// when its top solid block is at or above this Y (feet strictly above sea
/// level). A column whose top solid is below this is underwater. Note the
/// flat generator's surface top is 63, so flat worlds resolve through the
/// configured-spawn fallback (the default `spawn_y=64` is already the flat
/// surface feet position).
pub(super) const SPAWN_SEA_LEVEL_Y: i32 = 64;

/// Maximum block radius searched around the configured spawn for dry ground
/// when the configured column itself is underwater.
pub(super) const SPAWN_SEARCH_RADIUS_BLOCKS: i32 = 64;

/// Classification of a block state for spawn-surface scanning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SpawnBlockKind {
    /// Air-like (including the zero state): never ground, never occupying.
    Air,
    /// Water/lava/bubble column: never ground, but swimmable space.
    Fluid,
    /// Leaves: solid to stand on, but never chosen as the spawn surface and
    /// treated as occupying when intersecting the player's body.
    Leaves,
    /// Any other non-air block.
    Solid,
}

fn spawn_block_kind(regs: &crate::registries::Version26_3Registries, state: u16) -> SpawnBlockKind {
    if state == 0 || regs.is_air_state(state) {
        SpawnBlockKind::Air
    } else if regs.is_fluid_state(state) {
        SpawnBlockKind::Fluid
    } else if regs
        .block_by_state(state)
        .is_some_and(|block| block.name.ends_with("_leaves"))
    {
        SpawnBlockKind::Leaves
    } else {
        SpawnBlockKind::Solid
    }
}

/// Topmost ground Y in a column: the highest `Solid` block, skipping air,
/// fluids, and leaves. `None` when the column has no ground (or no column).
fn top_ground_y<F, G>(get: &mut F, classify: &G, x: i32, z: i32) -> Option<i32>
where
    F: FnMut(i32, i32, i32) -> Option<u16>,
    G: Fn(u16) -> SpawnBlockKind,
{
    for y in (crate::world::anvil::MIN_WORLD_Y..crate::world::anvil::MAX_WORLD_Y).rev() {
        if let Some(state) = get(x, y, z)
            && classify(state) == SpawnBlockKind::Solid
        {
            return Some(y);
        }
    }
    None
}

/// Whether a player standing with feet at `feet_y` intersects a solid or
/// leaves block at feet or head level. Fluids and air do not occupy.
fn column_occupied<F, G>(get: &mut F, classify: &G, x: i32, feet_y: i32, z: i32) -> bool
where
    F: FnMut(i32, i32, i32) -> Option<u16>,
    G: Fn(u16) -> SpawnBlockKind,
{
    [feet_y, feet_y + 1].iter().any(|&y| {
        get(x, y, z).is_some_and(|state| {
            matches!(
                classify(state),
                SpawnBlockKind::Solid | SpawnBlockKind::Leaves
            )
        })
    })
}

/// First feet Y at or above `from_y` whose feet and head blocks are free.
fn clear_feet_y_above<F, G>(get: &mut F, classify: &G, x: i32, z: i32, from_y: i32) -> Option<i32>
where
    F: FnMut(i32, i32, i32) -> Option<u16>,
    G: Fn(u16) -> SpawnBlockKind,
{
    (from_y..crate::world::anvil::MAX_WORLD_Y - 1)
        .find(|&y| !column_occupied(get, classify, x, y, z))
}

/// Dry-ground spawn Y for one column, if any: ground at or above sea level
/// with a clear two-block space above it (above any canopy over the ground).
fn dry_spawn_y<F, G>(get: &mut F, classify: &G, x: i32, z: i32) -> Option<i32>
where
    F: FnMut(i32, i32, i32) -> Option<u16>,
    G: Fn(u16) -> SpawnBlockKind,
{
    let top = top_ground_y(get, classify, x, z)?;
    if top < SPAWN_SEA_LEVEL_Y {
        return None;
    }
    clear_feet_y_above(get, classify, x, z, top + 1)
}

/// Resolves a safe spawn for a player with no saved data.
///
/// Tries the configured column first; when it is underwater (top solid below
/// sea level), has no ground, or has no clear space above the ground, it
/// searches columns nearest-first within [`SPAWN_SEARCH_RADIUS_BLOCKS`]
/// blocks for dry ground. The fractional offset within the origin block is
/// preserved when the search moves to another column. Falls back to the
/// configured position verbatim when no dry column exists in range.
fn resolve_new_spawn_with<F, G>(
    get: &mut F,
    classify: &G,
    cfg_x: f64,
    cfg_y: f64,
    cfg_z: f64,
) -> (f64, f64, f64)
where
    F: FnMut(i32, i32, i32) -> Option<u16>,
    G: Fn(u16) -> SpawnBlockKind,
{
    let origin_x = cfg_x.floor() as i32;
    let origin_z = cfg_z.floor() as i32;
    let frac_x = cfg_x - f64::from(origin_x);
    let frac_z = cfg_z - f64::from(origin_z);

    if let Some(y) = dry_spawn_y(get, classify, origin_x, origin_z) {
        return (
            f64::from(origin_x) + frac_x,
            f64::from(y),
            f64::from(origin_z) + frac_z,
        );
    }

    let radius = SPAWN_SEARCH_RADIUS_BLOCKS;
    let mut offsets: Vec<(i32, i32)> = Vec::new();
    for dx in -radius..=radius {
        for dz in -radius..=radius {
            if dx != 0 || dz != 0 {
                offsets.push((dx, dz));
            }
        }
    }
    offsets.sort_by_key(|&(dx, dz)| {
        let (dx, dz) = (i64::from(dx), i64::from(dz));
        (dx * dx + dz * dz, dx, dz)
    });
    for &(dx, dz) in &offsets {
        let (x, z) = (origin_x + dx, origin_z + dz);
        if let Some(y) = dry_spawn_y(get, classify, x, z) {
            return (f64::from(x) + frac_x, f64::from(y), f64::from(z) + frac_z);
        }
    }

    (cfg_x, cfg_y, cfg_z)
}

/// Resolves the spawn Y for a returning player: unchanged unless the saved
/// feet or head blocks are inside a solid (or leaves), in which case the
/// player is lifted to the first clear feet position above the saved spot.
/// When the saved spot is buried under continuous terrain that scan ends at
/// the surface, exactly the surface+1 lift; in caves/houses it instead stops
/// at the first free space overhead. X/Z and the exact Y of a clear saved
/// position are preserved.
fn resolve_saved_y_with<F, G>(get: &mut F, classify: &G, x: f64, y: f64, z: f64) -> f64
where
    F: FnMut(i32, i32, i32) -> Option<u16>,
    G: Fn(u16) -> SpawnBlockKind,
{
    let bx = x.floor() as i32;
    let bz = z.floor() as i32;
    let feet_y = y.floor() as i32;
    if !column_occupied(get, classify, bx, feet_y, bz) {
        return y;
    }
    if let Some(clear_y) = clear_feet_y_above(get, classify, bx, bz, feet_y + 1) {
        return f64::from(clear_y);
    }
    if let Some(top) = top_ground_y(get, classify, bx, bz) {
        return f64::from(top + 1);
    }
    y
}

/// Lazily generated chunk columns for spawn scanning at join time.
///
/// Columns already cached in the world (including player edits not yet
/// flushed to disk) win; missing columns are loaded/generated through
/// [`crate::world::GenerationHandles`] without holding the world lock and
/// kept in a local cache for the duration of the scan. Scanned columns are
/// deliberately not inserted into the world here: the initial join streamer
/// regenerates the spawn area through the normal path, so this scan never
/// changes world-persistence semantics.
struct LazySpawnColumns<'a> {
    state: &'a ServerState,
    dim: crate::world::worldgen::DimensionId,
    generation: crate::world::GenerationHandles,
    columns: HashMap<(i32, i32), ChunkColumn>,
}

impl<'a> LazySpawnColumns<'a> {
    fn new(state: &'a ServerState, dim: crate::world::worldgen::DimensionId) -> Self {
        let generation = state.world.read().prepare_generation(dim);
        Self {
            state,
            dim,
            generation,
            columns: HashMap::new(),
        }
    }

    fn block(&mut self, x: i32, y: i32, z: i32) -> Option<u16> {
        let cx = x.div_euclid(16);
        let cz = z.div_euclid(16);
        let lx = x.rem_euclid(16) as usize;
        let lz = z.rem_euclid(16) as usize;
        if let Some(col) = self.columns.get(&(cx, cz)) {
            return Some(col.get_block(lx, y, lz));
        }
        if let Some(state) = self.state.world.read().cached_block_in(self.dim, x, y, z) {
            return Some(state);
        }
        let (col, _protected) = self.generation.load_or_generate(cx, cz);
        let state = col.get_block(lx, y, lz);
        self.columns.insert((cx, cz), col);
        Some(state)
    }
}

/// Safe spawn for a new player at the configured position in `dim`.
/// See [`resolve_new_spawn_with`] for the algorithm.
pub(super) fn resolve_new_spawn_position(
    state: &ServerState,
    dim: crate::world::worldgen::DimensionId,
    cfg_x: f64,
    cfg_y: f64,
    cfg_z: f64,
) -> (f64, f64, f64) {
    let mut columns = LazySpawnColumns::new(state, dim);
    let classify = |state_id: u16| spawn_block_kind(&state.registries, state_id);
    let mut get = |x: i32, y: i32, z: i32| columns.block(x, y, z);
    resolve_new_spawn_with(&mut get, &classify, cfg_x, cfg_y, cfg_z)
}

/// Spawn Y for a returning player at the saved position in `dim`, lifted out
/// of solid blocks when necessary. See [`resolve_saved_y_with`].
pub(super) fn resolve_saved_y(
    state: &ServerState,
    dim: crate::world::worldgen::DimensionId,
    x: f64,
    y: f64,
    z: f64,
) -> f64 {
    let mut columns = LazySpawnColumns::new(state, dim);
    let classify = |state_id: u16| spawn_block_kind(&state.registries, state_id);
    let mut get = |x: i32, y: i32, z: i32| columns.block(x, y, z);
    resolve_saved_y_with(&mut get, &classify, x, y, z)
}

/// Topmost ground Y at `(x, z)` in `dim`, for default-spawn reporting.
pub(super) fn surface_ground_y(
    state: &ServerState,
    dim: crate::world::worldgen::DimensionId,
    x: i32,
    z: i32,
) -> Option<i32> {
    let mut columns = LazySpawnColumns::new(state, dim);
    let classify = |state_id: u16| spawn_block_kind(&state.registries, state_id);
    let mut get = |x: i32, y: i32, z: i32| columns.block(x, y, z);
    top_ground_y(&mut get, &classify, x, z)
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

#[cfg(test)]
mod chunk_stream_tests {
    use super::*;

    fn flat_columns(coords: &[(i32, i32)]) -> HashMap<(i32, i32), std::sync::Arc<ChunkColumn>> {
        coords
            .iter()
            .copied()
            .map(|coord| (coord, std::sync::Arc::new(ChunkColumn::flat())))
            .collect()
    }

    #[test]
    fn initial_chunk_waves_start_small_then_use_stream_wave_size() {
        let coords: Vec<(i32, i32)> = (0..100).map(|i| (i, -i)).collect();
        let sizes: Vec<usize> = initial_chunk_waves(&coords).map(<[_]>::len).collect();
        assert_eq!(sizes[0], FIRST_CHUNK_WAVE_SIZE);
        let stream_wave = crate::world::async_chunks::CHUNK_STREAM_WAVE_SIZE;
        assert!(
            sizes[1..sizes.len() - 1]
                .iter()
                .all(|&size| size == stream_wave),
            "all waves after the first are full stream waves: {sizes:?}"
        );
        assert_eq!(sizes.iter().sum::<usize>(), coords.len());
        let flattened: Vec<(i32, i32)> = initial_chunk_waves(&coords).flatten().copied().collect();
        assert_eq!(flattened, coords);
    }

    #[test]
    fn initial_chunk_waves_handle_short_and_empty_queues() {
        assert_eq!(initial_chunk_waves(&[]).count(), 0);

        let short = [(0, 0), (1, 0), (0, 1)];
        let waves: Vec<&[(i32, i32)]> = initial_chunk_waves(&short).collect();
        assert_eq!(waves, vec![&short[..]]);
    }

    #[test]
    fn ready_chunks_require_planned_neighbours() {
        let planned: HashSet<(i32, i32)> = [(0, 0), (1, 0), (-1, 0), (0, 1), (0, -1)]
            .into_iter()
            .collect();
        let order = [(0, 0), (1, 0)];
        let sent = HashSet::new();

        let partial = flat_columns(&[(0, 0), (1, 0)]);
        assert_eq!(
            ready_chunk_coords(&order, &planned, &partial, &sent),
            vec![(1, 0)],
            "a chunk with missing planned neighbours is blocked while one with all of them present is ready"
        );

        let full = flat_columns(&[(0, 0), (1, 0), (-1, 0), (0, 1), (0, -1)]);
        assert_eq!(
            ready_chunk_coords(&order, &planned, &full, &sent),
            vec![(0, 0), (1, 0)]
        );

        let sent: HashSet<(i32, i32)> = [(0, 0)].into_iter().collect();
        assert_eq!(
            ready_chunk_coords(&order, &planned, &full, &sent),
            vec![(1, 0)],
            "already sent chunks are never encoded twice"
        );
    }

    #[test]
    fn ready_chunks_only_block_on_planned_neighbours() {
        let planned: HashSet<(i32, i32)> = [(0, 0)].into_iter().collect();
        let columns = flat_columns(&[(0, 0)]);
        assert_eq!(
            ready_chunk_coords(&[(0, 0)], &planned, &columns, &HashSet::new()),
            vec![(0, 0)],
            "a neighbour outside the planned set never blocks a packet"
        );
    }
}

#[cfg(test)]
mod spawn_resolution_tests {
    use super::*;

    const AIR: u16 = 0;
    const SOLID: u16 = 1;
    const FLUID: u16 = 2;
    const LEAVES: u16 = 3;

    fn classify(state: u16) -> SpawnBlockKind {
        match state {
            AIR => SpawnBlockKind::Air,
            FLUID => SpawnBlockKind::Fluid,
            LEAVES => SpawnBlockKind::Leaves,
            _ => SpawnBlockKind::Solid,
        }
    }

    fn fill(
        column: &mut HashMap<(i32, i32, i32), u16>,
        x: i32,
        z: i32,
        from: i32,
        to: i32,
        state: u16,
    ) {
        for y in from..=to {
            column.insert((x, y, z), state);
        }
    }

    fn lookup(
        column: &HashMap<(i32, i32, i32), u16>,
    ) -> impl Fn(i32, i32, i32) -> Option<u16> + '_ {
        move |x, y, z| Some(column.get(&(x, y, z)).copied().unwrap_or(AIR))
    }

    #[test]
    fn new_spawn_uses_topmost_solid_plus_one() {
        let mut column = HashMap::new();
        fill(&mut column, 0, 0, -64, 70, SOLID);
        let mut get = lookup(&column);
        let (x, y, z) = resolve_new_spawn_with(&mut get, &classify, 0.5, 64.0, 0.5);
        assert_eq!((x, y, z), (0.5, 71.0, 0.5));
    }

    #[test]
    fn ground_at_sea_level_counts_as_dry() {
        // Top solid at packet sea level 64: feet at 65, above the waterline.
        let mut column = HashMap::new();
        fill(&mut column, 0, 0, -64, 64, SOLID);
        let mut get = lookup(&column);
        let (_, y, _) = resolve_new_spawn_with(&mut get, &classify, 0.5, 48.1, 0.5);
        assert_eq!(y, 65.0);
    }

    #[test]
    fn leaves_on_top_are_skipped_as_ground() {
        let mut column = HashMap::new();
        fill(&mut column, 0, 0, -64, 70, SOLID);
        fill(&mut column, 0, 0, 71, 72, LEAVES);
        let mut get = lookup(&column);
        assert_eq!(top_ground_y(&mut get, &classify, 0, 0), Some(70));
        // Feet clear of the canopy: spawn above the leaves, on the tree top.
        let (_, y, _) = resolve_new_spawn_with(&mut get, &classify, 0.5, 64.0, 0.5);
        assert_eq!(y, 73.0);
    }

    #[test]
    fn wet_spawn_column_searches_for_dry_ground() {
        let mut world = HashMap::new();
        for x in -5..=5 {
            for z in -5..=5 {
                fill(&mut world, x, z, -64, 60, SOLID);
                fill(&mut world, x, z, 61, 63, FLUID);
            }
        }
        // Only (3, -2) is dry land nearby.
        fill(&mut world, 3, -2, -64, 70, SOLID);
        let mut get = lookup(&world);
        let (x, y, z) = resolve_new_spawn_with(&mut get, &classify, 0.5, 64.0, 0.5);
        assert_eq!((x, y, z), (3.5, 71.0, -1.5));
    }

    #[test]
    fn all_wet_search_falls_back_to_configured_position() {
        let mut get = |_x: i32, y: i32, _z: i32| {
            Some(if y <= 60 {
                SOLID
            } else if y <= 63 {
                FLUID
            } else {
                AIR
            })
        };
        let (x, y, z) = resolve_new_spawn_with(&mut get, &classify, 0.5, 64.0, 0.5);
        assert_eq!((x, y, z), (0.5, 64.0, 0.5));
    }

    #[test]
    fn dry_ground_beyond_search_radius_is_not_used() {
        let mut get = |x: i32, y: i32, z: i32| {
            Some(if x == 65 && z == 0 {
                if y <= 70 { SOLID } else { AIR }
            } else if y <= 60 {
                SOLID
            } else if y <= 63 {
                FLUID
            } else {
                AIR
            })
        };
        let (x, y, z) = resolve_new_spawn_with(&mut get, &classify, 0.5, 64.0, 0.5);
        assert_eq!(
            (x, y, z),
            (0.5, 64.0, 0.5),
            "dry ground 65 blocks away is outside the search radius"
        );
    }

    #[test]
    fn saved_inside_solid_is_lifted_to_surface() {
        let mut column = HashMap::new();
        fill(&mut column, 0, 0, -64, 70, SOLID);
        let mut get = lookup(&column);
        // Buried at cfg-style Y=64 under a surface at 70.
        assert_eq!(
            resolve_saved_y_with(&mut get, &classify, 0.5, 64.0, 0.5),
            71.0
        );
    }

    #[test]
    fn saved_clear_position_is_preserved_exactly() {
        let mut column = HashMap::new();
        fill(&mut column, 0, 0, -64, 63, SOLID);
        let mut get = lookup(&column);
        assert_eq!(
            resolve_saved_y_with(&mut get, &classify, 0.5, 64.25, 0.5),
            64.25
        );
    }

    #[test]
    fn saved_in_fluid_is_not_lifted() {
        let mut column = HashMap::new();
        fill(&mut column, 0, 0, -64, 60, SOLID);
        fill(&mut column, 0, 0, 61, 63, FLUID);
        let mut get = lookup(&column);
        assert_eq!(
            resolve_saved_y_with(&mut get, &classify, 0.5, 62.0, 0.5),
            62.0
        );
    }

    #[test]
    fn saved_with_solid_head_only_is_lifted_one_block_clear() {
        let mut column = HashMap::new();
        fill(&mut column, 0, 0, -64, 63, SOLID);
        fill(&mut column, 0, 0, 65, 65, SOLID);
        let mut get = lookup(&column);
        assert_eq!(
            resolve_saved_y_with(&mut get, &classify, 0.5, 64.0, 0.5),
            66.0
        );
    }

    #[test]
    fn saved_inside_leaves_is_lifted_above_canopy() {
        let mut column = HashMap::new();
        fill(&mut column, 0, 0, -64, 70, SOLID);
        fill(&mut column, 0, 0, 71, 72, LEAVES);
        let mut get = lookup(&column);
        assert_eq!(
            resolve_saved_y_with(&mut get, &classify, 0.5, 71.0, 0.5),
            73.0
        );
    }
}

#[cfg(test)]
mod streamer_tests {
    use super::*;
    use rad_core::codec::DEFAULT_MAX_PACKET_SIZE;

    fn request(cx: i32, cz: i32) -> ChunkSyncRequest {
        ChunkSyncRequest {
            dim: crate::world::worldgen::DimensionId::Overworld,
            cx,
            cz,
            view_distance: 2,
            force: false,
        }
    }

    #[test]
    fn rapid_requests_coalesce_to_latest_only() {
        let shared = StreamerShared::new(HashSet::new());
        shared.request(request(1, 0));
        shared.request(request(2, 0));
        assert_eq!(
            shared.take_pending(),
            Some(request(2, 0)),
            "only the latest desired center runs; intermediate centers are skipped"
        );
        assert_eq!(shared.take_pending(), None);
    }

    #[test]
    fn requests_queued_during_a_sync_skip_intermediate_centers() {
        let shared = StreamerShared::new(HashSet::new());
        // Simulate the streamer taking the first request as in-flight.
        shared.request(request(1, 0));
        let _in_flight = shared.take_pending().expect("first request taken");
        // Two more centers arrive while that sync runs.
        shared.request(request(2, 0));
        shared.request(request(3, 0));
        assert_eq!(
            shared.take_pending(),
            Some(request(3, 0)),
            "the middle center must never run once superseded"
        );
        assert!(!shared.has_pending());
    }

    #[test]
    fn completed_sync_key_ignores_force_flag() {
        let mut completed = request(4, -2);
        completed.force = true;
        assert!(sync_key_matches(completed, request(4, -2)));
        assert!(!sync_key_matches(request(4, -2), request(4, -3)));
        let mut wider = request(4, -2);
        wider.view_distance = 3;
        assert!(!sync_key_matches(request(4, -2), wider));
    }

    #[test]
    fn close_is_terminal_for_the_wait_loop() {
        let shared = StreamerShared::new(HashSet::new());
        shared.request(request(1, 1));
        shared.close();
        assert!(shared.is_closed());
    }

    fn packet_cache_test_state() -> ServerState {
        use crate::config::{ServerConfig, ServerForwardingMode};
        use crate::registries::{Version26_3Registries, synthetic_26_3_test_provider};
        use rad_core::version_package::LoadedVersionPackage;
        use std::sync::Arc;

        let cfg = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            allow_direct_lan: true,
            forwarding_mode: ServerForwardingMode::None,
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
            lobby_server: None,
            max_packet_size: DEFAULT_MAX_PACKET_SIZE,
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

    fn flat_stream(state: &ServerState) -> ChunkStream {
        let coords: Vec<(i32, i32)> = (-1..=1)
            .flat_map(|cz| (-1..=1).map(move |cx| (cx, cz)))
            .collect();
        let mut stream = ChunkStream::new(
            state,
            crate::world::worldgen::DimensionId::Overworld,
            &coords,
        );
        for &(cx, cz) in &coords {
            stream
                .columns
                .insert((cx, cz), std::sync::Arc::new(ChunkColumn::flat()));
        }
        stream
    }

    #[test]
    fn streamer_reuses_shared_packet_cache_across_streams() {
        let state = packet_cache_test_state();

        let mut first = flat_stream(&state);
        let mut out_first = BytesMut::new();
        let encoded = first.encode_ready_limited(&state, &mut out_first, usize::MAX);
        assert_eq!(encoded.len(), 9, "the whole 3x3 is neighbour-ready");
        assert!(!out_first.is_empty());
        assert_eq!(
            first.packet_cache.len(),
            9,
            "first encode populates one entry per chunk"
        );

        // A fresh stream (another player, or a later sync for the same
        // player) re-encodes the same column versions from the shared
        // world cache: byte-identical output, no new entries.
        let mut second = flat_stream(&state);
        let mut out_second = BytesMut::new();
        let encoded = second.encode_ready_limited(&state, &mut out_second, usize::MAX);
        assert_eq!(encoded.len(), 9);
        let first_bytes = out_first.clone().freeze();
        assert_eq!(
            first_bytes,
            out_second.freeze(),
            "cache-hit bytes must be identical across streams"
        );
        assert_eq!(second.packet_cache.len(), 9, "all hits, no new entries");

        // Mutating the centre snapshot (revision bump via set_block on the
        // Arc::make_mut copy) misses the shared packet cache.
        let mut third = flat_stream(&state);
        Arc::make_mut(third.columns.get_mut(&(0, 0)).expect("centre column"))
            .set_block(3, 64, 3, 1);
        let mut out_third = BytesMut::new();
        let encoded = third.encode_ready_limited(&state, &mut out_third, usize::MAX);
        assert_eq!(encoded.len(), 9);
        assert_ne!(
            out_third.freeze(),
            first_bytes,
            "mutated chunk must not replay the stale packet"
        );
        assert_eq!(
            third.packet_cache.len(),
            10,
            "only the mutated centre chunk adds an entry"
        );
    }

    #[test]
    fn streamer_uses_stored_light_and_bypasses_framed_cache() {
        use crate::world::anvil::VanillaChunkLight;
        use rad_core::codec::{DEFAULT_MAX_PACKET_SIZE, decode_frame};
        use rad_core::packet::play::LevelChunkWithLight;

        let state = packet_cache_test_state();
        let dim = crate::world::worldgen::DimensionId::Overworld;
        // Far from the spawn chunk so the world insert below cannot hit a
        // pre-cached column.
        let (cx, cz) = (100, 100);

        // World column: clean flat column carrying custom preserved light
        // (sky all zero, one block section at 0xEE). Stored light seeded
        // from it therefore differs from packet-time compute on a dirty,
        // vanilla-less clone of the same blocks (flat sky would be 15).
        let mut custom = ChunkColumn::flat();
        let mut block_sections = vec![[0u8; 2048]; 26];
        block_sections[10] = [0xEE; 2048];
        custom.vanilla_light = Some(Box::new(VanillaChunkLight {
            sky_sections: vec![[0u8; 2048]; 26],
            block_sections,
        }));
        let revision = custom.revision;
        {
            let mut world = state.world.write();
            let inserted = world.insert_generated_chunks(dim, vec![(cx, cz, custom, false)]);
            assert_eq!(inserted.len(), 1);
            // Populate stored light (seeds from the preserved vanilla
            // light because the column is clean).
            world.ensure_chunk_light(dim, cx, cz);
        }
        let expected = {
            let world = state.world.read();
            let storage = world
                .stored_light(dim, cx, cz)
                .expect("stored light seeded from preserved vanilla light")
                .clone();
            assert_eq!(storage.column_revision(), revision);
            let range = ChunkColumn::section_range_for(dim.min_y(), dim.height());
            storage.packet_sections(range.start, range.end)
        };
        assert!(
            expected.sky_lights.is_empty(),
            "custom stored sky light is all-zero (differs from packet-time)"
        );
        assert_eq!(expected.block_lights, vec![vec![0xEE; 2048]]);

        // 3x3 stream around the centre; the centre snapshot is a dirty,
        // vanilla-less clone at the same revision, so packet-time encode
        // would recompute flat sky light instead of the stored sections.
        let coords: Vec<(i32, i32)> = (cz - 1..=cz + 1)
            .flat_map(|z| (cx - 1..=cx + 1).map(move |x| (x, z)))
            .collect();
        let mut stream = ChunkStream::new(&state, dim, &coords);
        for &(x, z) in &coords {
            stream
                .columns
                .insert((x, z), std::sync::Arc::new(ChunkColumn::flat()));
        }
        {
            let centre = stream.columns.get_mut(&(cx, cz)).expect("centre");
            let col = std::sync::Arc::make_mut(centre);
            col.dirty = true;
            col.vanilla_light = None;
            assert_eq!(col.revision, revision);
            // Packet-time compute on this clone must differ from stored.
            let pkt_time = col.to_packet_with_tables_and_neighbors_dim(
                cx,
                cz,
                &stream.light_tables,
                [None; 4],
                ChunkColumn::section_range_for(dim.min_y(), dim.height()),
            );
            assert_ne!(
                pkt_time.sky_lights, expected.sky_lights,
                "test setup: packet-time sky must differ from stored sky"
            );
        }

        // Seed the shared framed cache with garbage under the exact key
        // the streamer will compute for the centre chunk: stored-light
        // encodes must bypass the cache, never replay or replace it.
        let cache_len_before = {
            let centre = stream.columns.get(&(cx, cz)).expect("centre");
            let neighbours = [(cx - 1, cz), (cx + 1, cz), (cx, cz - 1), (cx, cz + 1)];
            let neighbour_cols: [Option<&ChunkColumn>; 4] =
                neighbours.map(|n| stream.columns.get(&n).map(|arc| &**arc));
            let range = ChunkColumn::section_range_for(dim.min_y(), dim.height());
            let key = centre.packet_cache_key(
                dim,
                cx,
                cz,
                std::sync::Arc::as_ptr(&stream.light_tables) as usize,
                neighbour_cols,
                &range,
            );
            stream
                .packet_cache
                .insert(key, Bytes::from_static(b"STALE-CACHE-ENTRY"));
            stream.packet_cache.len()
        };

        let mut out = BytesMut::new();
        let encoded = stream.encode_ready_limited(&state, &mut out, usize::MAX);
        assert_eq!(encoded.len(), 9);
        assert_eq!(
            stream.packet_cache.len(),
            cache_len_before + 8,
            "stored-light centre encode must not insert into the framed \
             cache (the other eight chunks still cache normally)"
        );
        let out_bytes = out.clone().freeze();
        assert!(
            !out_bytes
                .windows(b"STALE-CACHE-ENTRY".len())
                .any(|w| w == b"STALE-CACHE-ENTRY"),
            "stored-light encode must not replay the framed cache entry"
        );

        // Decode the framed output and compare the centre chunk's light
        // sections against the stored sections.
        let mut buf = BytesMut::from(&out_bytes[..]);
        let mut centre_pkt = None;
        while let Some(frame) = decode_frame(&mut buf, DEFAULT_MAX_PACKET_SIZE).unwrap() {
            if frame.id != LevelChunkWithLight::ID {
                continue;
            }
            let pkt: LevelChunkWithLight = frame.decode_as().unwrap();
            if pkt.chunk_x == cx && pkt.chunk_z == cz {
                centre_pkt = Some(pkt);
            }
        }
        let centre_pkt = centre_pkt.expect("centre chunk framed in streamer output");
        assert_eq!(centre_pkt.sky_light_mask, expected.sky_light_mask);
        assert_eq!(centre_pkt.block_light_mask, expected.block_light_mask);
        assert_eq!(
            centre_pkt.empty_sky_light_mask,
            expected.empty_sky_light_mask
        );
        assert_eq!(
            centre_pkt.empty_block_light_mask,
            expected.empty_block_light_mask
        );
        assert_eq!(centre_pkt.sky_lights, expected.sky_lights);
        assert_eq!(centre_pkt.block_lights, expected.block_lights);
    }

    #[tokio::test]
    async fn streamer_frames_chunk_groups_as_chunk_batches_with_matching_size() {
        use rad_core::codec::{DEFAULT_MAX_PACKET_SIZE, decode_frame};
        use rad_core::packet::play::{ChunkBatchFinished, ChunkBatchStart, LevelChunkWithLight};

        let state = packet_cache_test_state();
        let (tx, mut rx, _cancel) = outbound_channel(64, MAX_PLAYER_OUTBOUND_BYTES);
        let shared = StreamerShared::new(HashSet::new());
        let req = ChunkSyncRequest {
            dim: crate::world::worldgen::DimensionId::Overworld,
            cx: 0,
            cz: 0,
            view_distance: 1,
            force: false,
        };
        assert!(run_chunk_sync_once(&state, &tx, &shared, req).await);
        drop(tx);

        let mut saw_center = false;
        let mut batches = 0usize;
        let mut total_chunks = 0usize;
        while let Some(bytes) = rx.recv().await {
            let mut buf = BytesMut::from(&bytes[..]);
            let mut ids = Vec::new();
            let mut finished = None;
            while let Some(frame) =
                decode_frame(&mut buf, DEFAULT_MAX_PACKET_SIZE).expect("framed packets")
            {
                ids.push(frame.id);
                if frame.id == ChunkBatchFinished::ID {
                    finished = Some(
                        frame
                            .decode_as::<ChunkBatchFinished>()
                            .expect("batch finished body")
                            .batch_size
                            .0,
                    );
                }
            }
            if ids.as_slice() == [SetChunkCacheCenter::ID] {
                saw_center = true;
                continue;
            }
            assert_eq!(
                ids.first(),
                Some(&ChunkBatchStart::ID),
                "every chunk group starts with ChunkBatchStart: {ids:?}"
            );
            assert_eq!(
                ids.last(),
                Some(&ChunkBatchFinished::ID),
                "every chunk group ends with ChunkBatchFinished: {ids:?}"
            );
            let chunks = ids
                .iter()
                .filter(|&&id| id == LevelChunkWithLight::ID)
                .count();
            assert!(chunks > 0);
            assert_eq!(
                ids.len(),
                chunks + 2,
                "only chunk packets sit between the batch markers: {ids:?}"
            );
            assert_eq!(
                finished,
                Some(chunks as i32),
                "batch_size must equal the number of chunks in the batch"
            );
            batches += 1;
            total_chunks += chunks;
        }
        assert!(saw_center, "the sync starts with a cache-centre update");
        assert!(batches > 0, "chunks must be framed as ChunkBatch groups");
        assert_eq!(total_chunks, 9, "all chunks of the 3x3 sync are sent");
    }

    #[tokio::test]
    async fn player_move_broadcast_is_view_distance_filtered_and_batched() {
        use rad_core::codec::DEFAULT_MAX_PACKET_SIZE;
        use rad_core::packet::Packet as _;

        fn observer(entity_id: i32, x: f64, tx: OutboundSender) -> PlayerSession {
            PlayerSession {
                entity_id,
                uuid: Uuid::from_u128(900 + u128::try_from(entity_id).unwrap_or(0)),
                username: format!("Observer{entity_id}"),
                properties: Vec::new(),
                x,
                y: 65.0,
                z: 0.5,
                yaw: 0.0,
                pitch: 0.0,
                hp: 20.0,
                food: 20,
                saturation: 5.0,
                xp: crate::gameplay::xp::PlayerXpState::default(),
                on_ground: true,
                fall_start_y: None,
                dead: false,
                game_mode: 0,
                dimension: crate::world::worldgen::DimensionId::Overworld,
                inventory: Vec::new(),
                selected_hotbar: 0,
                open_chest: None,
                chest_sync_tx: None,
                pending_teleport_id: None,
                pending_keep_alive: None,
                last_activity: AtomicU64::new(epoch_secs_now()),
                tx,
                chunk_batch_state: ChunkBatchState::default(),
                pending_chunks: std::collections::VecDeque::new(),
            }
        }

        let state = Arc::new(packet_cache_test_state());
        let (mover_tx, _mover_rx, _mover_cancel) = outbound_channel(16, MAX_PLAYER_OUTBOUND_BYTES);
        let (near_tx, mut near_rx, _near_cancel) = outbound_channel(16, MAX_PLAYER_OUTBOUND_BYTES);
        let (far_tx, mut far_rx, _far_cancel) = outbound_channel(16, MAX_PLAYER_OUTBOUND_BYTES);
        state
            .players
            .write()
            .insert(1, observer(1, 0.5, mover_tx.clone()));
        state.players.write().insert(2, observer(2, 8.0, near_tx));
        state.players.write().insert(3, observer(3, 128.5, far_tx));

        let streamer = ChunkStreamerHandle::spawn(
            Arc::clone(&state),
            mover_tx.clone(),
            ChunkSyncRequest {
                dim: crate::world::worldgen::DimensionId::Overworld,
                cx: 0,
                cz: 0,
                view_distance: 2,
                force: false,
            },
            HashSet::new(),
        );
        let (mut cx, mut cy, mut cz) = (0.5, 65.0, 0.5);
        let (mut cyaw, mut cpitch) = (0.0, 0.0);
        handle_player_move(
            &state,
            1,
            &mover_tx,
            &streamer,
            &mut cx,
            &mut cy,
            &mut cz,
            &mut cyaw,
            &mut cpitch,
            Some((1.5, 65.0, 0.5)),
            Some((45.0, 0.0)),
            0.05,
            &mut rad_version::physics::MovementBudget::new(),
            2,
        )
        .await;
        assert_eq!((cx, cy, cz), (1.5, 65.0, 0.5), "small move is accepted");

        // The nearby observer receives ONE batched frame: MoveEntityPosRot
        // first, RotateHead second (the former separate-broadcast order).
        let frame = tokio::time::timeout(Duration::from_secs(2), near_rx.recv())
            .await
            .expect("nearby observer receives the movement broadcast")
            .expect("movement frame");
        let mut buf = BytesMut::new();
        buf.extend_from_slice(&frame);
        let first = rad_core::codec::decode_frame(&mut buf, DEFAULT_MAX_PACKET_SIZE)
            .expect("first framed packet")
            .expect("a packet is present");
        assert_eq!(first.id, MoveEntityPosRot::ID);
        let mv = first.decode_as::<MoveEntityPosRot>().expect("move body");
        assert_eq!(mv.entity_id, VarInt(1));
        assert_eq!(mv.dx, 4096);
        assert_eq!((mv.dy, mv.dz), (0, 0));
        assert_eq!(mv.yaw, 32);
        let second = rad_core::codec::decode_frame(&mut buf, DEFAULT_MAX_PACKET_SIZE)
            .expect("second framed packet")
            .expect("rotate head is batched in the same frame");
        assert_eq!(second.id, RotateHead::ID);
        let head = second.decode_as::<RotateHead>().expect("rotate body");
        assert_eq!(
            head,
            RotateHead {
                entity_id: VarInt(1),
                head_yaw: 32,
            }
        );
        assert!(buf.is_empty(), "exactly two packets in the batched frame");

        // The far observer (chunk 8 vs view distance 2) receives nothing.
        assert!(
            tokio::time::timeout(Duration::from_millis(100), far_rx.recv())
                .await
                .is_err(),
            "observer beyond view distance must not receive the move broadcast"
        );
    }
}
