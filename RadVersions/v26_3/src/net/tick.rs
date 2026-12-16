//! Fixed-rate 20 TPS server tick loop, player survival tick, and world simulation step.

use super::*;
use crate::gameplay::entity::MobPlayerTarget;
use rad_core::logic_abi::{ByteView, HostContext};
use rad_core::types::Decode;
use rustc_hash::FxHashMap;
use std::ffi::c_void;

/// Synchronous Play-state input events produced by pure byte-stream I/O tasks.
#[allow(dead_code)]
pub enum PlayTickInput {
    /// A session finished Configuration and entered Play.
    SessionJoined {
        session_id: u64,
        uuid: [u8; 16],
        username: String,
    },
    /// A decrypted, decompressed Play frame from a client.
    InboundFrame {
        session_id: u64,
        seq: u64,
        payload: bytes::Bytes,
    },
    /// A client session disconnected.
    SessionLeft { session_id: u64 },
}

/// Builds the tick input for an inbound Play frame that the tick loop
/// usefully processes, or `None` when the frame must not be enqueued.
///
/// Only `ChunkBatchReceived` is consumed by the tick loop (chunk-batch flow
/// control); every other inbound frame (keep-alive, movement, animation,
/// chest-sync wakeups, ...) is already handled synchronously by the play
/// loop, so enqueueing an empty [`PlayTickInput::InboundFrame`] for it only
/// wastes capacity in the bounded tick-input queue and can stall the play
/// loop when that queue is full. The forwarded payload is the wire payload
/// (packet-id `VarInt` + body), matching what the tick handler decodes.
pub(crate) fn inbound_frame_tick_input(
    session_id: u64,
    frame: &rad_core::codec::RawPacket,
) -> Option<PlayTickInput> {
    if frame.id != rad_core::packet::play::ChunkBatchReceived::ID {
        return None;
    }
    use rad_core::types::Encode as _;
    let mut payload = BytesMut::with_capacity(frame.payload.len() + 5);
    rad_core::types::VarInt(frame.id)
        .encode(&mut payload)
        .ok()?;
    payload.extend_from_slice(&frame.payload);
    Some(PlayTickInput::InboundFrame {
        session_id,
        seq: 0,
        payload: payload.freeze(),
    })
}

/// Outcome of attempting to stream the front chunk in a player's pending queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingChunkAttempt {
    /// The pending queue was empty; `send_front` was not called.
    NoPendingChunk,
    /// Chunk-batch credit or the unacknowledged-batch window is exhausted;
    /// `send_front` was not called and the chunk stays at the front.
    AwaitingCredit,
    /// The chunk was enqueued outbound; it was popped and credit consumed.
    Sent,
    /// Enqueue failed; the chunk stays at the front and no credit was consumed.
    SendFailedRetained,
}

/// Attempts to stream the front pending chunk via `send_front`.
///
/// The chunk is peeked, not popped, and chunk-batch credit is only consumed
/// after `send_front` reports a successful enqueue, so a failed send retains
/// the chunk at the head of the queue (FIFO order preserved) for a later
/// retry instead of dropping it. The caller invokes this at most once per
/// player per tick, so a full outbound queue cannot busy-spin the tick loop.
/// A `false` result from `send_front` includes the disconnecting failures in
/// `OutboundSender::try_send`; retaining the chunk does not suppress that
/// disconnect, and the retained queue is dropped with the session once the
/// play loop unregisters it.
fn attempt_front_pending_chunk(
    pending_chunks: &mut std::collections::VecDeque<(i32, i32)>,
    chunk_batch_state: &mut ChunkBatchState,
    send_front: impl FnOnce((i32, i32)) -> bool,
) -> PendingChunkAttempt {
    let Some(&(cx, cz)) = pending_chunks.front() else {
        return PendingChunkAttempt::NoPendingChunk;
    };
    // Reuse `try_consume_credit`'s exact eligibility rule on a copy so a
    // failed send neither consumes credit nor opens an unacknowledged slot.
    let mut eligibility = *chunk_batch_state;
    if !eligibility.try_consume_credit(1) {
        return PendingChunkAttempt::AwaitingCredit;
    }
    if send_front((cx, cz)) {
        pending_chunks.pop_front();
        let consumed = chunk_batch_state.try_consume_credit(1);
        debug_assert!(consumed, "credit eligibility was checked above");
        let _ = consumed;
        PendingChunkAttempt::Sent
    } else {
        PendingChunkAttempt::SendFailedRetained
    }
}

/// Synchronous callback phases in the host tick loop.
pub enum TickPhase {
    /// Run the active module's tick callback.
    Step,
    /// Activate a staged module after the built-in tick has finished.
    Boundary,
}

/// Synchronous callback for the active tick and its trailing boundary.
pub type TickHook = Box<dyn FnMut(TickPhase, u64, Option<&HostContext>) + Send>;

/// Total byte budget for the host state-blob store across all keys
/// (`256 MiB`, matching the per-value cap in `set_state_blob` and the
/// documented blob-store size in `logic_abi`). Puts that would push the
/// cumulative total over this budget are rejected.
const MAX_BLOB_STORE_BYTES: usize = 256 * 1024 * 1024;

/// Returns the blob-store total after replacing `old_len` bytes under a key
/// with `new_len` bytes, or `None` when that would exceed `cap`.
fn blob_total_after_put(total: usize, old_len: usize, new_len: usize, cap: usize) -> Option<usize> {
    total
        .checked_sub(old_len)?
        .checked_add(new_len)
        .filter(|new_total| *new_total <= cap)
}

struct HostServices<'a> {
    players: &'a FxHashMap<i32, PlayerSession>,
    blobs: &'a mut rustc_hash::FxHashMap<Vec<u8>, Vec<u8>>,
    /// Cumulative bytes currently held in `blobs` (kept in sync by
    /// `set_state_blob` so the total quota is O(1) per put).
    blobs_total_bytes: &'a mut usize,
}

unsafe extern "C" fn get_state_blob(
    context: *mut c_void,
    key: ByteView,
    output: *mut u8,
    capacity: usize,
) -> usize {
    if context.is_null() || key.ptr.is_null() || !(1..=128).contains(&key.len) {
        return usize::MAX;
    }
    // SAFETY: The tick lends the service context, and the DLL lends readable key bytes.
    let services = unsafe { &*context.cast::<HostServices<'_>>() };
    let key = unsafe { std::slice::from_raw_parts(key.ptr, key.len) };
    let Some(value) = services.blobs.get(key) else {
        return usize::MAX;
    };
    if !output.is_null() && capacity >= value.len() && !value.is_empty() {
        // SAFETY: The DLL supplies writable output disjoint from host storage.
        unsafe { std::ptr::copy_nonoverlapping(value.as_ptr(), output, value.len()) };
    }
    value.len()
}

unsafe extern "C" fn set_state_blob(context: *mut c_void, key: ByteView, value: ByteView) -> bool {
    if context.is_null()
        || key.ptr.is_null()
        || !(1..=128).contains(&key.len)
        || value.len > 256 * 1024 * 1024
        || (value.ptr.is_null() && value.len != 0)
    {
        return false;
    }
    // SAFETY: The context is exclusive during this synchronous call. The
    // trusted DLL lends readable, non-retained key and value slices.
    let services = unsafe { &mut *context.cast::<HostServices<'_>>() };
    let key = unsafe { std::slice::from_raw_parts(key.ptr, key.len) };
    // Enforce the cumulative store quota before copying the value in.
    let old_len = services.blobs.get(key).map_or(0, Vec::len);
    let Some(new_total) = blob_total_after_put(
        *services.blobs_total_bytes,
        old_len,
        value.len,
        MAX_BLOB_STORE_BYTES,
    ) else {
        return false;
    };
    let value = if value.len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(value.ptr, value.len) }
    };
    services.blobs.insert(key.to_vec(), value.to_vec());
    *services.blobs_total_bytes = new_total;
    true
}

unsafe extern "C" fn emit_play_packet(
    context: *mut c_void,
    session_id: u64,
    data: *const u8,
    len: usize,
) -> bool {
    let Ok(entity_id) = i32::try_from(session_id) else {
        return false;
    };
    if context.is_null() || data.is_null() || len == 0 || len > MAX_PLAYER_OUTBOUND_BYTES {
        return false;
    }
    // SAFETY: The tick keeps its read guard alive during the callback.
    let players = unsafe { &*context.cast::<HostServices<'_>>() }.players;
    let Some(player) = players.get(&entity_id) else {
        return false;
    };
    // SAFETY: The trusted DLL supplies a readable buffer for this call.
    player.tx.try_send(Bytes::copy_from_slice(unsafe {
        std::slice::from_raw_parts(data, len)
    }))
}

unsafe extern "C" fn disconnect_play_session(context: *mut c_void, session_id: u64) -> bool {
    let Ok(entity_id) = i32::try_from(session_id) else {
        return false;
    };
    if context.is_null() {
        return false;
    }
    // SAFETY: The tick keeps its registry guard alive during the callback.
    let players = unsafe { &*context.cast::<HostServices<'_>>() }.players;
    let Some(player) = players.get(&entity_id) else {
        return false;
    };
    player.tx.disconnect();
    true
}

/// Collects queued stored-light changes as `(dimension, packet)` pairs and
/// clears the world's pending queue (Wave 19 fan-out).
///
/// `WorldState::drain_pending_light_updates` returns packets without their
/// dimension, which the per-dimension broadcast below needs, so the pairs
/// are rebuilt here from `pending_light_update_coords` +
/// `stored_light` (valid and revision-matched, the same rule
/// `apply_stored_light` uses), and the queue is then cleared through the
/// drain API. The drained packets are discarded, so pending chunks pay
/// one extra sections copy per tick on ticks with edits — accepted until
/// the world owner makes drain return `(dim, packet)` pairs (TODO,
/// coordinator). Deterministic order: the pending-coords order
/// (dimension, chunk_x, chunk_z).
fn collect_pending_light_updates(
    world: &mut crate::world::WorldState,
) -> Vec<(
    crate::world::worldgen::DimensionId,
    rad_core::packet::play::UpdateLight,
)> {
    let coords = world.pending_light_update_coords();
    if coords.is_empty() {
        return Vec::new();
    }
    let mut pending = Vec::with_capacity(coords.len());
    for &(dim, cx, cz) in &coords {
        let Some(storage) = world.stored_light(dim, cx, cz) else {
            continue;
        };
        let range = crate::world::anvil::ChunkColumn::section_range_for(dim.min_y(), dim.height());
        let sections = storage.packet_sections(range.start, range.end);
        pending.push((
            dim,
            rad_core::packet::play::UpdateLight {
                chunk_x: cx,
                chunk_z: cz,
                sky_light_mask: sections.sky_light_mask,
                block_light_mask: sections.block_light_mask,
                empty_sky_light_mask: sections.empty_sky_light_mask,
                empty_block_light_mask: sections.empty_block_light_mask,
                sky_lights: sections.sky_lights,
                block_lights: sections.block_lights,
            },
        ));
    }
    // Clear the queue (also covers coords whose storage was absent or
    // stale, which produce no packet).
    let _ = world.drain_pending_light_updates();
    pending
}

/// Fans queued light updates out to likely viewers after the sim step.
///
/// Per-viewer loaded-chunk sets live only inside each session's streamer
/// task (`StreamerShared`), not in `ServerState`, so recipients are
/// approximated with the existing dimension + view-distance broadcast
/// (the `BlockUpdate` pattern in this loop): players in the packet's
/// dimension whose position is within view distance of the chunk centre.
/// Packets are shared as one uncompressed `Bytes` via `encode_to_bytes`;
/// per-connection compression is applied by the writer task
/// (`reframe_bytes_with_compression`), per the outbound queue invariant
/// in `net/mod.rs`. Returns the number of packets fanned out.
async fn fan_out_pending_light_updates(state: &ServerState) -> usize {
    let pending = {
        let mut world = state.world.write();
        collect_pending_light_updates(&mut world)
    };
    let count = pending.len();
    for (dim, pkt) in pending {
        let Ok(bytes) = encode_to_bytes(&pkt) else {
            continue;
        };
        let centre = (
            f64::from(pkt.chunk_x) * 16.0 + 8.0,
            f64::from(pkt.chunk_z) * 16.0 + 8.0,
        );
        state
            .broadcast_bytes_in_view_distance_except(dim, centre, bytes, None)
            .await;
    }
    count
}

/// Spawns the fixed-rate server tick loop (default `20 TPS` = `50 ms` per tick) with shutdown cancellation.
pub fn spawn_tick_loop_with_shutdown(
    state: Arc<ServerState>,
    shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    spawn_tick_loop_with_hook(state, shutdown_rx, None)
}

pub(crate) fn spawn_tick_loop_with_hook(
    state: Arc<ServerState>,
    mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
    mut hook: Option<TickHook>,
) -> tokio::task::JoinHandle<()> {
    let tps = u64::from(state.config.tps.max(1));
    let tick_ns = 1_000_000_000 / tps;
    let keepalive_every_ticks = tps * 15;
    let autosave_every_ticks = tps.saturating_mul(state.config.autosave_interval_secs);
    let mut play_inputs = state
        .play_inputs
        .lock()
        .unwrap()
        .take()
        .expect("one tick loop per server");

    tokio::spawn(async move {
        let mut ticker = interval(Duration::from_nanos(tick_ns));
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut ka_seq: i64 = 1;
        let mut blobs = FxHashMap::default();
        let mut blobs_total_bytes = 0usize;
        // Reusable scratch buffers (plan 8.8): cleared/refilled each tick
        // instead of allocating fresh collections per tick.
        let mut sim_coords_scratch: Vec<(crate::world::worldgen::DimensionId, f64, f64)> =
            Vec::new();
        let mut pending_ids_scratch: Vec<i32> = Vec::new();
        let mut previous_y_scratch: FxHashMap<i32, f64> = FxHashMap::default();
        let mut player_targets_scratch: Vec<MobPlayerTarget> = Vec::new();
        let mut portal_snapshot_scratch: Vec<(
            i32,
            crate::world::worldgen::DimensionId,
            f64,
            f64,
            f64,
            u8,
            bool,
        )> = Vec::new();

        loop {
            tokio::select! {
                biased;
                _ = async { let _ = shutdown_rx.wait_for(|&s| s).await; } => {
                    let pkt = rad_core::packet::play::PlayClientboundPluginMessage {
                        channel: "rp:r".into(),
                        data: vec![1],
                    };
                    let mut buf = bytes::BytesMut::new();
                    if rad_core::codec::encode_packet(&pkt, &mut buf).is_ok() {
                        let bytes = buf.freeze();
                        let players = state.players.read();
                        for player in players.values() {
                            let _ = player.tx.try_send(bytes.clone());
                        }
                    }
                    break;
                }
                _ = ticker.tick() => {}
            }
            if *shutdown_rx.borrow() {
                break;
            }
            let start = Instant::now();
            // Snapshot the batch size so work arriving during dispatch waits for
            // the next tick. Each reader submits one input at a time in wire order.
            let batch_size = play_inputs.len();
            for _ in 0..batch_size {
                if let Ok(input) = play_inputs.try_recv() {
                    match input {
                        PlayTickInput::SessionJoined {
                            session_id,
                            uuid: _,
                            username: _,
                        } => {
                            let mut players = state.players.write();
                            if let Some(player) = players.get_mut(&(session_id as i32)) {
                                player.chunk_batch_state.chunk_credit += 64.0;
                            }
                        }
                        PlayTickInput::InboundFrame {
                            session_id,
                            seq: _,
                            payload,
                        } => {
                            let mut cursor = std::io::Cursor::new(payload);
                            if let Ok(packet_id) = rad_core::types::VarInt::decode(&mut cursor)
                                && packet_id.0 == rad_core::packet::play::ChunkBatchReceived::ID
                                && let Ok(batch) =
                                    rad_core::packet::play::ChunkBatchReceived::decode_body(
                                        &mut cursor,
                                    )
                            {
                                let mut players = state.players.write();
                                if let Some(player) = players.get_mut(&(session_id as i32)) {
                                    player
                                        .chunk_batch_state
                                        .on_batch_received(batch.chunks_received.0);
                                }
                            }
                        }
                        PlayTickInput::SessionLeft { session_id: _ } => {}
                    }
                }
            }
            let tick_num = state.tick_count.fetch_add(1, Ordering::Relaxed) + 1;
            if let Some(hook) = hook.as_mut() {
                let players = state.players.read();
                let mut services = HostServices {
                    players: &players,
                    blobs: &mut blobs,
                    blobs_total_bytes: &mut blobs_total_bytes,
                };
                let context = HostContext {
                    ctx: std::ptr::from_mut(&mut services).cast(),
                    emit_packet: emit_play_packet,
                    disconnect_session: disconnect_play_session,
                    get_state_blob,
                    set_state_blob,
                };
                hook(TickPhase::Step, tick_num, Some(&context));
            }

            if tick_num.is_multiple_of(keepalive_every_ticks) {
                ka_seq = ka_seq.wrapping_add(1);
                step_keep_alive(&state, ka_seq, Duration::from_secs(30)).await;
            }
            // Stream chunks based on available credit. The write lock is
            // only taken for players who actually have pending chunks
            // (in production the streamer owns chunk delivery, so this
            // legacy path usually has none and must not stall joins).
            {
                pending_ids_scratch.clear();
                {
                    let players = state.players.read();
                    pending_ids_scratch.extend(
                        players
                            .values()
                            .filter(|p| !p.pending_chunks.is_empty())
                            .map(|p| p.entity_id),
                    );
                }
                for eid in pending_ids_scratch.drain(..) {
                    // Phase 1 (plan 9.2): credit accumulation + front-chunk
                    // peek under a short `players.write()`. No world access
                    // and no encoding happen while this lock is held (the
                    // former code nested `world.write()` + chunk encode
                    // inside it). Eligibility is pre-checked on a copy of
                    // the batch state so a creditless tick skips the encode;
                    // `attempt_front_pending_chunk` rechecks authoritatively
                    // in phase 3.
                    let pending_work = {
                        let mut players = state.players.write();
                        let Some(player) = players.get_mut(&eid) else {
                            continue;
                        };
                        // Accumulate credit
                        player.chunk_batch_state.chunk_credit +=
                            player.chunk_batch_state.desired_chunks_per_tick / 20.0;
                        let eligible = {
                            let mut copy = player.chunk_batch_state;
                            copy.try_consume_credit(1)
                        };
                        match (eligible, player.pending_chunks.front().copied()) {
                            (true, Some((cx, cz))) => {
                                Some((player.dimension, player.tx.clone(), (cx, cz)))
                            }
                            _ => None,
                        }
                    };
                    let Some((dimension, tx, (cx, cz))) = pending_work else {
                        continue;
                    };
                    // Phase 2: build the chunk packet under `world.write()`
                    // alone, then encode it with no locks held.
                    let chunk_pkt = {
                        let mut world = state.world.write();
                        world.chunk_packet_in(dimension, cx, cz)
                    };
                    let mut chunk_batch = BytesMut::with_capacity(4096);
                    let _ = encode_packet(&chunk_pkt, &mut chunk_batch);
                    let _ = encode_packet(
                        &rad_core::packet::play::ChunkBatchFinished {
                            batch_size: VarInt(1),
                        },
                        &mut chunk_batch,
                    );
                    let framed = chunk_batch.freeze();
                    // Phase 3: peek-and-retain under `players.write()` — the
                    // front chunk is only removed (and credit only consumed)
                    // after the outbound queue accepts the pre-encoded frame;
                    // a failed send retains it at the head for a later tick.
                    // The `front == (cx, cz)` guard keeps the pre-encoded
                    // bytes matched to the queue head they were built for.
                    let mut players = state.players.write();
                    let Some(player) = players.get_mut(&eid) else {
                        continue;
                    };
                    let framed_for_attempt = framed.clone();
                    attempt_front_pending_chunk(
                        &mut player.pending_chunks,
                        &mut player.chunk_batch_state,
                        |front| {
                            // Droppable (plan 6.3): on budget overflow the
                            // frame is dropped without disconnecting, and
                            // attempt_front_pending_chunk retains the chunk
                            // for a later tick.
                            front == (cx, cz) && tx.try_send_droppable(framed_for_attempt.clone())
                        },
                    );
                }
            }
            if tick_num.is_multiple_of(tps) {
                if state.config.player_idle_timeout > 0 {
                    let idle_mins = u64::try_from(state.config.player_idle_timeout).unwrap_or(0);
                    step_idle_timeouts(&state, Duration::from_secs(idle_mins.saturating_mul(60)))
                        .await;
                }
                let (game_time, day_time) = state.sync_level_time().await;
                {
                    let bytes = encode_to_bytes(&rad_core::packet::play::SetTime::overworld(
                        game_time, day_time, 1.0,
                    ))
                    .unwrap();
                    state
                        .broadcast_bytes_in_dimension_except(
                            crate::world::worldgen::DimensionId::Overworld,
                            bytes,
                            None,
                        )
                        .await;
                }
                if tick_num.is_multiple_of(tps * 5) && state.config.max_mobs > 0 {
                    // Distance despawn (vanilla 128 blocks): mobs beyond the
                    // radius of every same-dimension player are removed and
                    // clients in that dimension are told. Scoped to this 5 s
                    // cadence alongside natural spawning; the scan is over
                    // the (capped) live mob set only.
                    let despawned = {
                        let coords: Vec<(crate::world::worldgen::DimensionId, f64, f64, f64)> = {
                            let players = state.players.read();
                            players
                                .values()
                                .map(|p| (p.dimension, p.x, p.y, p.z))
                                .collect()
                        };
                        let mut entities = state.entities.write();
                        entities
                            .despawn_far_mobs(&coords, crate::gameplay::entity::MOB_DESPAWN_RADIUS)
                    };
                    if !despawned.is_empty() {
                        let mut by_dim: std::collections::HashMap<
                            crate::world::worldgen::DimensionId,
                            Vec<i32>,
                        > = std::collections::HashMap::new();
                        for (dim, eid) in despawned {
                            by_dim.entry(dim).or_default().push(eid);
                        }
                        for (dim, ids) in by_dim {
                            let bytes = encode_to_bytes(&RemoveEntities {
                                entity_ids: ids.into_iter().map(VarInt).collect(),
                            })
                            .unwrap();
                            state
                                .broadcast_bytes_in_dimension_except(dim, bytes, None)
                                .await;
                        }
                    }
                    let first_overworld = {
                        let players = state.players.read();
                        players
                            .values()
                            .find(|p| p.dimension == crate::world::worldgen::DimensionId::Overworld)
                            .map(|p| (p.dimension, p.x, p.z))
                    };
                    if let Some((dim, px, pz)) = first_overworld {
                        let is_night = (day_time.rem_euclid(24_000)) >= 13_000;
                        // Canonical spawn evaluation (distance/light/caps,
                        // stored-light based) lives in
                        // `EntityManager::try_natural_spawn` below.
                        let spawned = {
                            let mut world = state.world.write();
                            let mut entities = state.entities.write();
                            entities.try_natural_spawn(
                                &mut world,
                                state.registries.provider().as_ref(),
                                dim,
                                px,
                                pz,
                                tick_num,
                                is_night,
                                state.difficulty.load(Ordering::Relaxed),
                                state.config.max_mobs,
                                || state.next_entity_id.fetch_add(1, Ordering::Relaxed),
                            )
                        };
                        if let Some((sdim, eid, uuid, kind, x, y, z)) = spawned {
                            {
                                let bytes = encode_to_bytes(&rad_core::packet::play::SpawnEntity {
                                    entity_id: VarInt(eid),
                                    uuid,
                                    entity_type: VarInt(
                                        kind.entity_type_id_with(&state.registries.entities),
                                    ),
                                    x,
                                    y,
                                    z,
                                    pitch: 0,
                                    yaw: 0,
                                    head_yaw: 0,
                                    data: VarInt(0),
                                    velocity: rad_core::types::LpVec3::ZERO,
                                })
                                .unwrap();
                                state
                                    .broadcast_bytes_in_dimension_except(sdim, bytes, None)
                                    .await;
                            }
                        }
                    }
                }
            }

            let sim_area = state
                .simulation_area_with_scratch(&mut sim_coords_scratch)
                .await;
            step_world_tick_in_area_with_scratch(&state, &sim_area, &mut player_targets_scratch)
                .await;
            if !sim_area.is_empty() {
                step_player_portals_with_scratch(&state, &mut portal_snapshot_scratch).await;
            }
            let (sim_updates, fb_spawns, fb_moves, fb_removed, support_drops) = {
                let mut world = state.world.write();
                let mut sim = state.world_sim.write();
                let mut updates = sim.step_in_area(&mut world, tick_num, &sim_area);
                // Only materialize previous positions when falling blocks
                // actually exist this tick (plan 8.8).
                previous_y_scratch.clear();
                if !sim.falling_blocks.is_empty() {
                    previous_y_scratch
                        .extend(sim.falling_blocks.iter().map(|fb| (fb.entity_id, fb.y)));
                }
                let previous_y = &previous_y_scratch;
                let (fb_updates, fb_removed) = sim.tick_falling_blocks(&mut world, tick_num);
                updates.extend(fb_updates);
                let fb_spawns: Vec<_> = sim
                    .falling_blocks
                    .iter()
                    .filter(|fb| fb.age_ticks == 1)
                    .map(|fb| {
                        (
                            fb.dim,
                            fb.entity_id,
                            fb.uuid,
                            fb.x,
                            fb.y,
                            fb.z,
                            fb.block_state,
                        )
                    })
                    .collect();
                let fb_moves: Vec<_> = sim
                    .falling_blocks
                    .iter()
                    .filter(|fb| fb.age_ticks > 1)
                    .filter_map(|fb| {
                        previous_y.get(&fb.entity_id).and_then(|old| {
                            i16::try_from(((fb.y * 4096.0).round() - (old * 4096.0).round()) as i64)
                                .ok()
                                .map(|dy| (fb.dim, fb.entity_id, dy))
                        })
                    })
                    .collect();
                let support_drops = sim.take_support_drops();
                (updates, fb_spawns, fb_moves, fb_removed, support_drops)
            };
            // Hopper transfers (Wave 14): only when hoppers are registered;
            // lock order world -> sim -> containers matches the sim block.
            if state.world_sim.read().has_hoppers() {
                let mut world = state.world.write();
                let mut sim = state.world_sim.write();
                let mut containers = state.containers.write();
                let moved = sim.tick_hoppers(&mut world, &mut containers);
                if moved > 0 {
                    // Chest contents changed: comparator container signals
                    // must reflect the new fullness this tick.
                    sim.refresh_container_signal_cache(&containers);
                }
            }
            // Periodic (≈1 s) comparator container-signal refresh for
            // click-driven chest changes between hopper transfers.
            if tick_num.is_multiple_of(20) {
                let mut sim = state.world_sim.write();
                let containers = state.containers.read();
                sim.refresh_container_signal_cache(&containers);
            }
            for (dim, entity_id, uuid, x, y, z, block_state) in fb_spawns {
                {
                    let bytes = encode_to_bytes(&rad_core::packet::play::SpawnEntity {
                        entity_id: VarInt(entity_id),
                        uuid,
                        entity_type: VarInt(52),
                        x,
                        y,
                        z,
                        pitch: 0,
                        yaw: 0,
                        head_yaw: 0,
                        data: VarInt(i32::from(block_state)),
                        velocity: rad_core::types::LpVec3::ZERO,
                    })
                    .unwrap();
                    state
                        .broadcast_bytes_in_dimension_except(dim, bytes, None)
                        .await;
                }
            }
            for (dim, entity_id, dy) in fb_moves {
                {
                    let bytes = encode_to_bytes(&MoveEntityPosRot {
                        entity_id: VarInt(entity_id),
                        steps: Vec::new(),
                        dx: 0,
                        dy,
                        dz: 0,
                        yaw: 0,
                        pitch: 0,
                        on_ground: false,
                    })
                    .unwrap();
                    state
                        .broadcast_bytes_in_dimension_except(dim, bytes, None)
                        .await;
                }
            }
            if !fb_removed.is_empty() {
                {
                    let bytes = encode_to_bytes(&RemoveEntities {
                        entity_ids: fb_removed.into_iter().map(VarInt).collect(),
                    })
                    .unwrap();
                    state.broadcast_bytes_except(bytes, None).await;
                }
            }
            for (dim, bx, by, bz, bstate) in sim_updates {
                {
                    let bytes = encode_to_bytes(&BlockUpdate {
                        pos: BlockPos::new(bx, by, bz),
                        block_state: VarInt(i32::from(bstate)),
                    })
                    .unwrap();
                    state
                        .broadcast_bytes_in_dimension_except(dim, bytes, None)
                        .await;
                }
            }
            // Stored-light fan-out (Wave 19): after sim block updates, so
            // clients apply the block change before its light change.
            // Also drains light edits queued by the play loop since the
            // previous tick. No-op on ticks without light changes.
            fan_out_pending_light_updates(&state).await;
            for (dim, x, y, z, item_id) in support_drops {
                let _ = spawn_and_broadcast_dropped_item(
                    &state,
                    dim,
                    [f64::from(x) + 0.5, f64::from(y) + 0.2, f64::from(z) + 0.5],
                    [0.0, 0.0, 0.0],
                    rad_core::packet::play::ItemStack {
                        count: 1,
                        item_id,
                        components: Default::default(),
                    },
                    10,
                )
                .await;
            }
            if !sim_area.is_empty() {
                state
                    .furnaces
                    .write()
                    .tick_in_area_with(&sim_area, state.registries.provider().as_ref());
                state.brewing_stands.write().tick_all();
                for vehicle in state.vehicles.write().values_mut() {
                    vehicle.step_tick(true);
                }
                step_boss_and_sleep_tick(&state).await;
            }
            let regen_interval = tps.saturating_mul(4).max(1);
            if tick_num.is_multiple_of(regen_interval) {
                step_player_survival_tick(&state, tick_num).await;
            }
            let tick_actions = state.radons.read().dispatch_tick(tick_num);
            if !tick_actions.is_empty() {
                state.execute_radon_actions(tick_actions).await;
            }
            if autosave_every_ticks > 0 && tick_num.is_multiple_of(autosave_every_ticks) {
                let save_t0 = Instant::now();
                match state.save_all().await {
                    Ok(_) => {
                        state.saves_total.fetch_add(1, Ordering::Relaxed);
                        state.last_save_ms.store(
                            u64::try_from(save_t0.elapsed().as_millis()).unwrap_or(u64::MAX),
                            Ordering::Relaxed,
                        );
                    }
                    Err(e) => {
                        state.save_errors_total.fetch_add(1, Ordering::Relaxed);
                        tracing::warn!(error = %e, "periodic world autosave failed");
                    }
                }
            }

            let elapsed_us = u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX);
            state.last_tick_us.store(elapsed_us, Ordering::Relaxed);
            state.max_tick_us.fetch_max(elapsed_us, Ordering::Relaxed);
            if let Some(hook) = hook.as_mut() {
                // Isolate checkpoint writes and prevent failed candidates
                // from emitting packets or disconnecting live sessions.
                let mut scratch_blobs = FxHashMap::default();
                let mut scratch_blobs_total_bytes = 0usize;
                let mut services = HostServices {
                    players: &FxHashMap::default(),
                    blobs: &mut scratch_blobs,
                    blobs_total_bytes: &mut scratch_blobs_total_bytes,
                };
                let context = HostContext {
                    ctx: std::ptr::from_mut(&mut services).cast(),
                    emit_packet: emit_play_packet,
                    disconnect_session: disconnect_play_session,
                    get_state_blob,
                    set_state_blob,
                };
                hook(TickPhase::Boundary, tick_num, Some(&context));
            }
        }
    })
}

/// Spawns the fixed-rate server tick loop without an external shutdown handle.
#[cfg_attr(not(test), allow(dead_code))]
pub fn spawn_tick_loop(state: Arc<ServerState>) -> tokio::task::JoinHandle<()> {
    let (_tx, rx) = tokio::sync::watch::channel(false);
    spawn_tick_loop_with_shutdown(state, rx)
}

/// Periodically updates survival natural regeneration, saturation drain, and starvation.
pub async fn step_player_survival_tick(state: &ServerState, tick_num: u64) {
    let difficulty = state.difficulty.load(Ordering::Relaxed);
    let mut updates: Vec<(OutboundSender, f32, i32, f32)> = Vec::new();
    {
        let mut players = state.players.write();
        for p in players.values_mut() {
            if p.dead || (p.game_mode != 0 && p.game_mode != 2) {
                continue;
            }
            let mut changed = false;
            if difficulty == 0 {
                // Peaceful: restore health and hunger passively.
                if p.hp < 20.0 || p.food < 20 {
                    p.hp = (p.hp + 1.0).min(20.0);
                    p.food = 20;
                    p.saturation = 5.0;
                    changed = true;
                }
            } else if p.food >= 18 && p.hp < 20.0 {
                p.hp = (p.hp + 1.0).min(20.0);
                if p.saturation > 0.0 {
                    p.saturation = (p.saturation - 1.5).max(0.0);
                } else {
                    p.food = (p.food - 1).max(0);
                }
                changed = true;
            } else if tick_num.is_multiple_of(1200) && p.food > 0 {
                if p.saturation > 0.0 {
                    p.saturation = (p.saturation - 1.0).max(0.0);
                } else {
                    p.food = (p.food - 1).max(0);
                }
                changed = true;
            } else if p.food == 0 {
                let min_hp = match difficulty {
                    1 => 10.0,
                    2 => 1.0,
                    _ => 0.0,
                };
                if p.hp > min_hp {
                    p.hp = (p.hp - 1.0).max(min_hp);
                    if p.hp <= 0.0 {
                        p.dead = true;
                    }
                    changed = true;
                }
            }
            if changed {
                updates.push((p.tx.clone(), p.hp, p.food, p.saturation));
            }
        }
    }
    for (tx, health, food, food_saturation) in updates {
        if let Ok(bytes) = encode_to_bytes(&SetHealth {
            health,
            food: VarInt(food),
            food_saturation,
        }) {
            let _ = tx.try_send(bytes);
        }
    }
}

impl ServerState {
    /// Builds the current active [`crate::world::sim::SimulationArea`] from all connected players' positions and dimensions.
    pub async fn simulation_area(&self) -> crate::world::sim::SimulationArea {
        let mut coords = Vec::new();
        self.simulation_area_with_scratch(&mut coords).await
    }

    /// [`Self::simulation_area`] reusing a caller-owned coordinate buffer
    /// (plan 8.8): `coords` is cleared and refilled on every call.
    pub(crate) async fn simulation_area_with_scratch(
        &self,
        coords: &mut Vec<(crate::world::worldgen::DimensionId, f64, f64)>,
    ) -> crate::world::sim::SimulationArea {
        coords.clear();
        {
            let players = self.players.read();
            coords.extend(players.values().map(|p| (p.dimension, p.x, p.z)));
        }
        crate::world::sim::SimulationArea::new(
            self.config.simulation_distance,
            coords.iter().copied(),
        )
    }
}

/// Advances mob AI/physics and broadcasts entity events for a single server tick.
#[cfg_attr(not(test), allow(dead_code))]
pub async fn step_world_tick(state: &ServerState) {
    let sim_area = state.simulation_area().await;
    step_world_tick_in_area(state, &sim_area).await;
}

/// Advances mob AI/physics within `sim_area` and broadcasts entity events for a single server tick.
pub async fn step_world_tick_in_area(
    state: &ServerState,
    sim_area: &crate::world::sim::SimulationArea,
) {
    let mut scratch = Vec::new();
    step_world_tick_in_area_with_scratch(state, sim_area, &mut scratch).await;
}

/// [`step_world_tick_in_area`] reusing a caller-owned player-target buffer
/// (plan 8.8): the buffer is cleared and refilled on every call.
pub(crate) async fn step_world_tick_in_area_with_scratch(
    state: &ServerState,
    sim_area: &crate::world::sim::SimulationArea,
    player_targets_scratch: &mut Vec<MobPlayerTarget>,
) {
    player_targets_scratch.clear();
    {
        let players = state.players.read();
        let inventories = state.live_inventories.read();
        player_targets_scratch.extend(players.values().map(|p| {
            let held_item_is_breeding_food = inventories
                .get(&p.entity_id)
                .and_then(|inv| inv.lock().ok())
                .and_then(|inv| {
                    inv.slots
                        .get(36 + usize::from(inv.selected_hotbar))
                        .map(|slot| slot.item_id)
                })
                .and_then(|item_id| state.registries.item_name_by_id(item_id))
                .is_some_and(crate::gameplay::entity::is_breeding_food);
            MobPlayerTarget {
                entity_id: p.entity_id,
                dimension: p.dimension,
                x: p.x,
                y: p.y,
                z: p.z,
                can_be_targeted: !p.dead && (p.game_mode == 0 || p.game_mode == 2),
                yaw: p.yaw,
                pitch: p.pitch,
                held_item_is_breeding_food,
            }
        }));
    }
    let player_targets = player_targets_scratch;

    let day_time = state.level_meta.read().day_time;
    let mob_griefing = state.game_rules.read().mob_griefing;

    let (events, bred_babies) = {
        let mut world = state.world.write();
        let mut entities = state.entities.write();
        let evs = entities.tick_in_area_with_context(
            &mut world,
            player_targets,
            sim_area,
            day_time,
            mob_griefing,
        );
        let babies = if !sim_area.is_empty() {
            entities.step_breeding(|| state.next_entity_id.fetch_add(1, Ordering::Relaxed))
        } else {
            Vec::new()
        };
        (evs, babies)
    };

    for (dim, child_id, child_uuid, kind, x, y, z) in bred_babies {
        state
            .broadcast_in_dimension_except(
                dim,
                &rad_core::packet::play::SpawnEntity {
                    entity_id: VarInt(child_id),
                    uuid: child_uuid,
                    entity_type: VarInt(kind.entity_type_id_with(&state.registries.entities)),
                    x,
                    y,
                    z,
                    pitch: 0,
                    yaw: 0,
                    head_yaw: 0,
                    data: VarInt(0),
                    velocity: rad_core::types::LpVec3::ZERO,
                },
                None,
            )
            .await;
    }

    for event in events {
        match event {
            MobTickEvent::ShotArrow {
                dimension,
                shooter,
                position,
                velocity,
            } => {
                let entity_id = state.next_entity_id.fetch_add(1, Ordering::Relaxed);
                let spawn = state
                    .entities
                    .write()
                    .spawn_projectile_in(
                        dimension,
                        entity_id,
                        crate::gameplay::entity::ProjectileKind::Arrow,
                        shooter,
                        position,
                        velocity,
                    )
                    .to_spawn_packet_with(&state.registries.entities);
                state
                    .broadcast_in_dimension_except(dimension, &spawn, None)
                    .await;
            }
            MobTickEvent::Moved {
                dimension,
                entity_id,
                dx,
                dy,
                dz,
                yaw,
                pitch,
                on_ground,
            } => {
                let entity_pos = {
                    let entities = state.entities.read();
                    entities.mob_pos(entity_id)
                };
                let move_pkt = MoveEntityPosRot {
                    entity_id: VarInt(entity_id),
                    steps: Vec::new(),
                    dx,
                    dy,
                    dz,
                    yaw,
                    pitch,
                    on_ground,
                };
                let head_pkt = RotateHead {
                    entity_id: VarInt(entity_id),
                    head_yaw: yaw,
                };
                if let Some(pos) = entity_pos {
                    state
                        .broadcast_in_view_distance_except(dimension, pos, &move_pkt, None)
                        .await;
                    state
                        .broadcast_in_view_distance_except(dimension, pos, &head_pkt, None)
                        .await;
                } else {
                    state
                        .broadcast_in_dimension_except(dimension, &move_pkt, None)
                        .await;
                    state
                        .broadcast_in_dimension_except(dimension, &head_pkt, None)
                        .await;
                }
            }
            MobTickEvent::AttackedPlayer {
                dimension: _,
                player_entity_id,
                damage,
                knockback_x,
                knockback_z,
                yaw,
            } => {
                let scaled_damage = match state.difficulty.load(Ordering::Relaxed) {
                    0 => 0.0,
                    1 => (damage * 0.5 + 1.0).max(1.0),
                    2 => damage,
                    _ => damage * 1.5,
                };
                if scaled_damage > 0.0 {
                    apply_player_damage(
                        state,
                        player_entity_id,
                        scaled_damage,
                        yaw,
                        Some((knockback_x, 0.28, knockback_z)),
                    )
                    .await;
                }
            }
            MobTickEvent::ProjectileMoved {
                dimension,
                entity_id,
                dx,
                dy,
                dz,
            } => {
                state
                    .broadcast_in_dimension_except(
                        dimension,
                        &MoveEntityPosRot {
                            entity_id: VarInt(entity_id),
                            steps: Vec::new(),
                            dx,
                            dy,
                            dz,
                            yaw: 0,
                            pitch: 0,
                            on_ground: false,
                        },
                        None,
                    )
                    .await;
            }
            MobTickEvent::ProjectileDespawned {
                dimension,
                entity_id,
            } => {
                state
                    .broadcast_in_dimension_except(
                        dimension,
                        &RemoveEntities {
                            entity_ids: vec![VarInt(entity_id)],
                        },
                        None,
                    )
                    .await;
            }
            MobTickEvent::MobKilled {
                dimension,
                entity_id,
                kind,
                x,
                y,
                z,
            } => {
                state
                    .broadcast_in_dimension_except(
                        dimension,
                        &RemoveEntities {
                            entity_ids: vec![VarInt(entity_id)],
                        },
                        None,
                    )
                    .await;
                spawn_mob_death_loot(state, dimension, kind, x, y, z).await;
            }
            MobTickEvent::MobDamaged {
                dimension,
                entity_id,
                knockback_vx,
                knockback_vy,
                knockback_vz,
            } => {
                state
                    .broadcast_in_dimension_except(
                        dimension,
                        &HurtAnimation {
                            entity_id: VarInt(entity_id),
                            yaw: 0.0,
                        },
                        None,
                    )
                    .await;
                state
                    .broadcast_in_dimension_except(
                        dimension,
                        &SetEntityMotion {
                            entity_id: VarInt(entity_id),
                            velocity: LpVec3::new(
                                f64::from(knockback_vx) / 8000.0,
                                f64::from(knockback_vy) / 8000.0,
                                f64::from(knockback_vz) / 8000.0,
                            ),
                        },
                        None,
                    )
                    .await;
            }
            MobTickEvent::CreeperSwell {
                dimension,
                entity_id,
                swell,
            } => {
                state
                    .broadcast_in_dimension_except(
                        dimension,
                        &rad_core::packet::play::SetEntityData {
                            entity_id: VarInt(entity_id),
                            entries: vec![rad_core::packet::play::MetadataEntry {
                                index: 16,
                                value: rad_core::packet::play::MetadataValue::VarInt(VarInt(
                                    if swell { 1 } else { -1 },
                                )),
                            }],
                        },
                        None,
                    )
                    .await;
            }
            MobTickEvent::CreeperDetonated {
                dimension,
                entity_id,
                x,
                y,
                z,
                mob_griefing,
            } => {
                state
                    .broadcast_in_dimension_except(
                        dimension,
                        &RemoveEntities {
                            entity_ids: vec![VarInt(entity_id)],
                        },
                        None,
                    )
                    .await;
                let targets: Vec<_> = state
                    .players
                    .read()
                    .values()
                    .filter(|p| {
                        p.dimension == dimension
                            && !p.dead
                            && (p.game_mode == 0 || p.game_mode == 2)
                    })
                    .filter_map(|p| {
                        let dist =
                            ((p.x - x).powi(2) + (p.y - y).powi(2) + (p.z - z).powi(2)).sqrt();
                        (dist < 4.0).then_some((p.entity_id, dist, (p.x - x), (p.z - z)))
                    })
                    .collect();
                for (player_id, distance, dx, dz) in targets {
                    let damage = ((4.0 - distance) * 2.0).max(0.0);
                    let len = dx.hypot(dz).max(0.001);
                    apply_player_damage(
                        state,
                        player_id,
                        damage as f32,
                        0.0,
                        Some((dx / len * 0.45, 0.32, dz / len * 0.45)),
                    )
                    .await;
                }
                if mob_griefing {
                    let air = state.registries.blocks.air.min_state;
                    let mut world = state.world.write();
                    for bx in (x.floor() as i32 - 3)..=(x.floor() as i32 + 3) {
                        for by in (y.floor() as i32 - 3)..=(y.floor() as i32 + 3) {
                            for bz in (z.floor() as i32 - 3)..=(z.floor() as i32 + 3) {
                                if (f64::from(bx) - x).powi(2)
                                    + (f64::from(by) - y).powi(2)
                                    + (f64::from(bz) - z).powi(2)
                                    > 9.0
                                {
                                    continue;
                                }
                                let block = world.cached_block_in(dimension, bx, by, bz);
                                if block.is_some_and(|state_id| {
                                    state_id != air
                                        && state_id != state.registries.blocks.bedrock.min_state
                                }) {
                                    let _ = world.set_block_in(dimension, bx, by, bz, air);
                                }
                            }
                        }
                    }
                }
            }
            MobTickEvent::Teleported {
                dimension,
                entity_id,
                x,
                y,
                z,
            } => {
                state
                    .broadcast_in_dimension_except(
                        dimension,
                        &rad_core::packet::play::TeleportEntity {
                            entity_id: VarInt(entity_id),
                            x,
                            y,
                            z,
                            vx: 0.0,
                            vy: 0.0,
                            vz: 0.0,
                            yaw: 0.0,
                            pitch: 0.0,
                            flags: 0,
                            on_ground: false,
                        },
                        None,
                    )
                    .await;
            }
            MobTickEvent::ItemMoved {
                dimension,
                entity_id,
                dx,
                dy,
                dz,
                on_ground,
                ..
            } => {
                state
                    .broadcast_in_dimension_except(
                        dimension,
                        &MoveEntityPosRot {
                            entity_id: VarInt(entity_id),
                            steps: Vec::new(),
                            dx,
                            dy,
                            dz,
                            yaw: 0,
                            pitch: 0,
                            on_ground,
                        },
                        None,
                    )
                    .await;
            }
            MobTickEvent::ItemMerged {
                dimension,
                kept_entity_id,
                removed_entity_id,
                stack,
            } => {
                state
                    .broadcast_in_dimension_except(
                        dimension,
                        &RemoveEntities {
                            entity_ids: vec![VarInt(removed_entity_id)],
                        },
                        None,
                    )
                    .await;
                state
                    .broadcast_in_dimension_except(
                        dimension,
                        &rad_core::packet::play::SetEntityData {
                            entity_id: VarInt(kept_entity_id),
                            entries: vec![rad_core::packet::play::MetadataEntry {
                                index: 8,
                                value: rad_core::packet::play::MetadataValue::ItemStack(stack),
                            }],
                        },
                        None,
                    )
                    .await;
            }
            MobTickEvent::ItemDespawned {
                dimension,
                entity_id,
            } => {
                state
                    .broadcast_in_dimension_except(
                        dimension,
                        &RemoveEntities {
                            entity_ids: vec![VarInt(entity_id)],
                        },
                        None,
                    )
                    .await;
            }
            MobTickEvent::SetEntityMetadata {
                dimension,
                entity_id,
                entries,
            } => {
                state
                    .broadcast_in_dimension_except(
                        dimension,
                        &rad_core::packet::play::SetEntityData {
                            entity_id: VarInt(entity_id),
                            entries,
                        },
                        None,
                    )
                    .await;
            }
        }
    }

    // Atomic player pickup pass for ready dropped items (pickup_delay_ticks == 0).
    let pickup_players: Vec<(
        i32,
        Uuid,
        crate::world::worldgen::DimensionId,
        f64,
        f64,
        f64,
        OutboundSender,
    )> = {
        let players = state.players.read();
        players
            .values()
            .filter(|p| !p.dead && p.game_mode != 3)
            .map(|p| {
                (
                    p.entity_id,
                    p.uuid,
                    p.dimension,
                    p.x,
                    p.y,
                    p.z,
                    p.tx.clone(),
                )
            })
            .collect()
    };

    if !pickup_players.is_empty() {
        enum PickupOutcome {
            Removed {
                dim: crate::world::worldgen::DimensionId,
                item_eid: i32,
                player_eid: i32,
                player_uuid: Uuid,
                item_id: i32,
                count: i32,
                player_tx: OutboundSender,
                inv_packet: rad_core::packet::play::ContainerSetContentStacks,
                saved_inv: Vec<SavedSlot>,
            },
            Partial {
                dim: crate::world::worldgen::DimensionId,
                item_eid: i32,
                player_eid: i32,
                player_uuid: Uuid,
                item_id: i32,
                count: i32,
                remaining: rad_core::packet::play::ItemStack,
                player_tx: OutboundSender,
                inv_packet: rad_core::packet::play::ContainerSetContentStacks,
                saved_inv: Vec<SavedSlot>,
            },
        }

        let mut outcomes = Vec::new();
        {
            let live_invs = state.live_inventories.read();
            let mut entities = state.entities.write();
            let item_ids: Vec<i32> = entities
                .all_dropped_items()
                .filter(|item| item.pickup_delay_ticks == 0)
                .map(|item| item.entity_id)
                .collect();

            for iid in item_ids {
                let Some(item_pos) = entities
                    .get_dropped_item_mut(iid)
                    .map(|it| (it.dimension, it.x, it.y, it.z))
                else {
                    continue;
                };
                for &(pid, puuid, pdim, px, py, pz, ref ptx) in &pickup_players {
                    if pdim != item_pos.0 {
                        continue;
                    }
                    if (item_pos.1 - px).abs() > 1.25
                        || (item_pos.3 - pz).abs() > 1.25
                        || item_pos.2 < py - 0.5
                        || item_pos.2 > py + 2.0
                    {
                        continue;
                    }
                    let Some(inv_lock) = live_invs.get(&pid) else {
                        continue;
                    };
                    let Ok(mut inv) = inv_lock.lock() else {
                        continue;
                    };
                    let Some(item) = entities.get_dropped_item_mut(iid) else {
                        break;
                    };
                    let picked = inv.insert_item_stack(&mut item.stack);
                    if picked <= 0 {
                        continue;
                    }
                    let inv_packet = inv.to_container_set_content_stacks();
                    let saved_inv: Vec<SavedSlot> = inv
                        .slots
                        .iter()
                        .zip(inv.slot_components.iter())
                        .map(|(s, c)| SavedSlot {
                            count: s.count,
                            item_id: s.item_id,
                            components: c.clone(),
                        })
                        .collect();
                    let picked_item_id = item.stack.item_id;
                    if item.stack.count <= 0 {
                        entities.remove_dropped_item(iid);
                        outcomes.push(PickupOutcome::Removed {
                            dim: pdim,
                            item_eid: iid,
                            player_eid: pid,
                            player_uuid: puuid,
                            item_id: picked_item_id,
                            count: picked,
                            player_tx: ptx.clone(),
                            inv_packet,
                            saved_inv,
                        });
                    } else {
                        let remaining = item.stack.clone();
                        outcomes.push(PickupOutcome::Partial {
                            dim: pdim,
                            item_eid: iid,
                            player_eid: pid,
                            player_uuid: puuid,
                            item_id: picked_item_id,
                            count: picked,
                            remaining,
                            player_tx: ptx.clone(),
                            inv_packet,
                            saved_inv,
                        });
                    }
                    break;
                }
            }
        }

        if !outcomes.is_empty() {
            {
                let mut players = state.players.write();
                for outcome in &outcomes {
                    let (pid, saved) = match outcome {
                        PickupOutcome::Removed {
                            player_eid,
                            saved_inv,
                            ..
                        }
                        | PickupOutcome::Partial {
                            player_eid,
                            saved_inv,
                            ..
                        } => (*player_eid, saved_inv),
                    };
                    if let Some(p) = players.get_mut(&pid) {
                        p.inventory = saved.clone();
                    }
                }
            } // players guard dropped here

            for outcome in outcomes {
                match outcome {
                    PickupOutcome::Removed {
                        dim,
                        item_eid,
                        player_eid,
                        player_uuid,
                        item_id,
                        count,
                        player_tx,
                        inv_packet,
                        ..
                    } => {
                        if let Some(name) = state.registries.item_name_by_id(item_id) {
                            state.apply_advancement_event(
                                player_uuid,
                                &crate::gameplay::advancements::AdvancementEvent::InventoryItem(
                                    name.to_owned(),
                                ),
                            );
                        }
                        state
                            .broadcast_in_dimension_except(
                                dim,
                                &rad_core::packet::play::TakeItemEntity {
                                    collected_entity_id: VarInt(item_eid),
                                    collector_entity_id: VarInt(player_eid),
                                    pickup_item_count: VarInt(count),
                                },
                                None,
                            )
                            .await;
                        state
                            .broadcast_in_dimension_except(
                                dim,
                                &RemoveEntities {
                                    entity_ids: vec![VarInt(item_eid)],
                                },
                                None,
                            )
                            .await;
                        if let Ok(bytes) = encode_to_bytes(&inv_packet) {
                            let _ = player_tx.try_send(bytes);
                        }
                    }
                    PickupOutcome::Partial {
                        dim,
                        item_eid,
                        player_eid,
                        player_uuid,
                        item_id,
                        count,
                        remaining,
                        player_tx,
                        inv_packet,
                        ..
                    } => {
                        if let Some(name) = state.registries.item_name_by_id(item_id) {
                            state.apply_advancement_event(
                                player_uuid,
                                &crate::gameplay::advancements::AdvancementEvent::InventoryItem(
                                    name.to_owned(),
                                ),
                            );
                        }
                        state
                            .broadcast_in_dimension_except(
                                dim,
                                &rad_core::packet::play::TakeItemEntity {
                                    collected_entity_id: VarInt(item_eid),
                                    collector_entity_id: VarInt(player_eid),
                                    pickup_item_count: VarInt(count),
                                },
                                None,
                            )
                            .await;
                        state
                            .broadcast_in_dimension_except(
                                dim,
                                &rad_core::packet::play::SetEntityData {
                                    entity_id: VarInt(item_eid),
                                    entries: vec![rad_core::packet::play::MetadataEntry {
                                        index: 8,
                                        value: rad_core::packet::play::MetadataValue::ItemStack(
                                            remaining,
                                        ),
                                    }],
                                },
                                None,
                            )
                            .await;
                        if let Ok(bytes) = encode_to_bytes(&inv_packet) {
                            let _ = player_tx.try_send(bytes);
                        }
                    }
                }
            }
        }
    }
}

/// Spawns the deterministic [`crate::gameplay::entity::MobKind::death_loot`]
/// drops of a killed mob as dropped-item entities at `(x, y, z)` and broadcasts
/// them to the dimension. Loot entries the registry cannot resolve are skipped.
pub async fn spawn_mob_death_loot(
    state: &ServerState,
    dimension: crate::world::worldgen::DimensionId,
    kind: crate::gameplay::entity::MobKind,
    x: f64,
    y: f64,
    z: f64,
) {
    for &(name, count) in kind.death_loot() {
        let Some(item_id) = state.registries.item_by_name(name) else {
            continue;
        };
        let _ = spawn_and_broadcast_dropped_item(
            state,
            dimension,
            [x, y + 0.3, z],
            [0.0, 0.0, 0.0],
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

/// Spawns a dropped item entity in `dimension` and broadcasts `SpawnEntity` + `SetEntityData`
/// to all players in that dimension. Returns `Some(entity_id)` on success, `None` if invalid/empty.
pub async fn spawn_and_broadcast_dropped_item(
    state: &ServerState,
    dimension: crate::world::worldgen::DimensionId,
    pos: [f64; 3],
    vel: [f64; 3],
    stack: rad_core::packet::play::ItemStack,
    pickup_delay_ticks: u16,
) -> Option<i32> {
    if stack.item_id <= 0 || stack.count <= 0 {
        return None;
    }
    let eid = state.next_entity_id.fetch_add(1, Ordering::Relaxed);
    let (spawn_pkt, meta_pkt) = {
        let mut entities = state.entities.write();
        let item =
            entities.spawn_dropped_item_in(dimension, eid, pos, vel, stack, pickup_delay_ticks)?;
        (
            item.to_spawn_packet_with(&state.registries.entities),
            item.to_metadata_packet(),
        )
    };
    state
        .broadcast_in_dimension_except(dimension, &spawn_pkt, None)
        .await;
    state
        .broadcast_in_dimension_except(dimension, &meta_pkt, None)
        .await;
    Some(eid)
}

/// Deterministic BossBar UUID for a boss entity ID.
fn boss_bar_uuid(entity_id: i32) -> Uuid {
    Uuid::new_v3(&Uuid::NAMESPACE_OID, &entity_id.to_be_bytes())
}

/// Boss death handling: death drops, dragon exit portal, defeat XP to the
/// killer (or nearest same-dimension player), kill advancement, entity +
/// boss-bar removal. Caller removes the boss from `state.bosses` first
/// (or this fn does). Bounded: drops are a fixed table.
pub async fn handle_boss_death(
    state: &ServerState,
    entity_id: i32,
    boss: &crate::gameplay::vehicles_bosses::BossState,
    killer_uuid: Option<Uuid>,
) {
    use crate::gameplay::vehicles_bosses::BossKind;
    let dim = boss.dimension;
    let pos = [boss.x, boss.y, boss.z];
    for &(item_name, count) in boss.death_drops() {
        if let Some(item_id) = state.registries.item_by_name(item_name) {
            let _ = spawn_and_broadcast_dropped_item(
                state,
                dim,
                pos,
                [0.0, 0.15, 0.0],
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
    if matches!(boss.kind, BossKind::EnderDragon) {
        // Exit portal: 3x3 end_portal at the island centre (y=63).
        if let Some(entry) = state.registries.block_by_name("minecraft:end_portal") {
            let mut world = state.world.write();
            for dx in -1..=1 {
                for dz in -1..=1 {
                    world.set_block_in(
                        crate::world::worldgen::DimensionId::End,
                        dx,
                        63,
                        dz,
                        entry.min_state,
                    );
                }
            }
        }
    }
    // XP + advancement to killer / nearest same-dimension player.
    let beneficiary: Option<Uuid> = killer_uuid.or_else(|| {
        let players = state.players.read();
        players
            .values()
            .filter(|p| p.dimension == dim)
            .min_by(|a, b| {
                let da = (a.x - pos[0]).powi(2) + (a.z - pos[2]).powi(2);
                let db = (b.x - pos[0]).powi(2) + (b.z - pos[2]).powi(2);
                da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|p| p.uuid)
    });
    if let Some(uuid) = beneficiary {
        let xp = match boss.kind {
            BossKind::EnderDragon => boss.defeat_xp() as i32,
            BossKind::Wither => 50,
        };
        {
            let mut players = state.players.write();
            if let Some(p) = players.values_mut().find(|p| p.uuid == uuid)
                && xp > 0
            {
                p.xp.add_points(xp);
                if let Ok(bytes) = encode_to_bytes(&p.xp.as_packet()) {
                    let _ = p.tx.try_send(bytes);
                }
            }
        }
        let entity_name = match boss.kind {
            BossKind::EnderDragon => "minecraft:ender_dragon",
            BossKind::Wither => "minecraft:wither",
        };
        state.apply_advancement_event(
            uuid,
            &crate::gameplay::advancements::AdvancementEvent::KillEntity(entity_name.to_owned()),
        );
    }
    state.bosses.write().remove(&entity_id);
    state
        .broadcast_in_dimension_except(
            dim,
            &RemoveEntities {
                entity_ids: vec![VarInt(entity_id)],
            },
            None,
        )
        .await;
    let remove_bar = rad_core::packet::play::BossBar {
        uuid: boss_bar_uuid(entity_id),
        action: rad_core::packet::play::BossBarAction::Remove,
    };
    if let Ok(bytes) = encode_to_bytes(&remove_bar) {
        let _ = state
            .broadcast_bytes_in_dimension_except(dim, bytes, None)
            .await;
    }
    let death_msg = match boss.kind {
        BossKind::EnderDragon => "The Ender Dragon has been defeated!",
        BossKind::Wither => "The Wither has been defeated!",
    };
    state.broadcast_chat(death_msg.to_owned()).await;
}

/// Ticks every live boss once (bounded by the small boss map): movement /
/// phases via [`crate::gameplay::vehicles_bosses::BossState::tick`],
/// projectile fan-out, and BossBar Add/UpdateHealth sync to nearby
/// same-dimension players (<=128 blocks). No new locks beyond the
/// existing `bosses`/`players`/`entities` snapshots.
pub async fn step_boss_tick(state: &ServerState) {
    use crate::gameplay::vehicles_bosses::BossKind;
    if state.bosses.read().is_empty() {
        return;
    }
    // Player snapshot: (uuid, dim, x, y, z, tx).
    let players: Vec<(
        Uuid,
        crate::world::worldgen::DimensionId,
        f64,
        f64,
        f64,
        OutboundSender,
    )> = {
        let players = state.players.read();
        players
            .values()
            .map(|p| (p.uuid, p.dimension, p.x, p.y, p.z, p.tx.clone()))
            .collect()
    };
    let mut sends: Vec<(OutboundSender, bytes::Bytes)> = Vec::new();
    let mut dead: Vec<(i32, crate::gameplay::vehicles_bosses::BossState)> = Vec::new();
    let mut charge_done: Vec<crate::world::worldgen::DimensionId> = Vec::new();
    {
        let mut bosses = state.bosses.write();
        for (&eid, boss) in bosses.iter_mut() {
            // Nearest same-dimension player within 128 blocks.
            let mut target: Option<(f64, f64, f64)> = None;
            let mut best = f64::MAX;
            for &(_, dim, px, py, pz, _) in &players {
                if dim != boss.dimension {
                    continue;
                }
                let d2 = (px - boss.x).powi(2) + (py - boss.y).powi(2) + (pz - boss.z).powi(2);
                if d2 < best {
                    best = d2;
                    target = Some((px, py, pz));
                }
            }
            if best > 128.0 * 128.0 {
                target = None;
            }
            let outcome = boss.tick(target);
            // End crystals (dragon): materialise the pillar crystals once
            // and broadcast them; destroyed crystals are removed below.
            if matches!(boss.kind, BossKind::EnderDragon)
                && !boss.crystals_materialised
                && let Some(type_id) =
                    crate::gameplay::vehicles_bosses::end_crystal_type_id(&state.registries)
            {
                let spawns: Vec<rad_core::packet::play::SpawnEntity> = boss
                    .ensure_pillar_crystals(type_id, || {
                        state.next_entity_id.fetch_add(1, Ordering::Relaxed)
                    })
                    .iter()
                    .map(|c| c.to_spawn_packet())
                    .collect();
                for spawn in spawns {
                    if let Ok(bytes) = encode_to_bytes(&spawn) {
                        for &(_, dim, _, _, _, ref tx) in &players {
                            if dim == boss.dimension {
                                sends.push((tx.clone(), bytes.clone()));
                            }
                        }
                    }
                }
            }
            if !outcome.removed_crystals.is_empty()
                && let Ok(bytes) = encode_to_bytes(&rad_core::packet::play::RemoveEntities {
                    entity_ids: outcome
                        .removed_crystals
                        .iter()
                        .map(|c| VarInt(c.entity_id))
                        .collect(),
                })
            {
                for &(_, dim, _, _, _, ref tx) in &players {
                    if dim == boss.dimension {
                        sends.push((tx.clone(), bytes.clone()));
                    }
                }
            }
            if outcome.charge_complete {
                charge_done.push(boss.dimension);
            }
            if outcome.died {
                dead.push((eid, boss.clone()));
                continue;
            }
            for vel in outcome.projectiles {
                let pid = state.next_entity_id.fetch_add(1, Ordering::Relaxed);
                let (uuid, pos) = {
                    let mut entities = state.entities.write();
                    let proj = entities.spawn_projectile_in(
                        boss.dimension,
                        pid,
                        crate::gameplay::entity::ProjectileKind::Snowball,
                        eid,
                        [boss.x, boss.y + 1.0, boss.z],
                        vel,
                    );
                    (proj.uuid, [proj.x, proj.y, proj.z])
                };
                let spawn = rad_core::packet::play::SpawnEntity {
                    entity_id: VarInt(pid),
                    uuid,
                    entity_type: VarInt(
                        crate::gameplay::entity::ProjectileKind::Snowball
                            .entity_type_id_with(&state.registries.entities),
                    ),
                    x: pos[0],
                    y: pos[1],
                    z: pos[2],
                    velocity: rad_core::types::LpVec3::new(vel[0], vel[1], vel[2]),
                    pitch: 0,
                    yaw: 0,
                    head_yaw: 0,
                    data: VarInt(0),
                };
                if let Ok(bytes) = encode_to_bytes(&spawn) {
                    for &(_, dim, _, _, _, ref tx) in &players {
                        if dim == boss.dimension {
                            sends.push((tx.clone(), bytes.clone()));
                        }
                    }
                }
            }
            // BossBar sync to nearby same-dimension players.
            let bar_uuid = boss_bar_uuid(eid);
            let title = match boss.kind {
                BossKind::EnderDragon => "Ender Dragon",
                BossKind::Wither => "Wither",
            };
            for &(puuid, dim, px, py, pz, ref tx) in &players {
                if dim != boss.dimension {
                    continue;
                }
                let d2 = (px - boss.x).powi(2) + (py - boss.y).powi(2) + (pz - boss.z).powi(2);
                if d2 > 128.0 * 128.0 {
                    continue;
                }
                if !boss.bossbar_viewers.contains(&puuid) {
                    boss.bossbar_viewers.push(puuid);
                    let add = rad_core::packet::play::BossBar {
                        uuid: bar_uuid,
                        action: rad_core::packet::play::BossBarAction::Add {
                            title: rad_core::nbt::NbtTag::String(title.to_owned()),
                            health: boss.boss_bar_progress(),
                            color: rad_core::packet::play::BossBarColor::Purple,
                            division: rad_core::packet::play::BossBarDivision::None,
                            flags: 0,
                        },
                    };
                    if let Ok(bytes) = encode_to_bytes(&add) {
                        sends.push((tx.clone(), bytes));
                    }
                } else if boss.age_ticks % 20 == 0 {
                    let upd = rad_core::packet::play::BossBar {
                        uuid: bar_uuid,
                        action: rad_core::packet::play::BossBarAction::UpdateHealth {
                            health: boss.boss_bar_progress(),
                        },
                    };
                    if let Ok(bytes) = encode_to_bytes(&upd) {
                        sends.push((tx.clone(), bytes));
                    }
                }
            }
        }
    }
    for (tx, bytes) in sends {
        let _ = tx.try_send(bytes);
    }
    for dim in charge_done {
        let _ = dim;
        state
            .broadcast_chat("The Wither has awakened!".to_owned())
            .await;
    }
    for (eid, boss) in dead {
        handle_boss_death(state, eid, &boss, None).await;
    }
}

/// Advances sleep state one tick; on night-skip installs daybreak,
/// broadcasts `SetTime`, and wakes everyone (handled in the manager).
pub async fn step_sleep_tick(state: &ServerState) {
    use crate::gameplay::player_lifecycle::SleepTickOutcome;
    let total_overworld = {
        let players = state.players.read();
        players
            .values()
            .filter(|p| p.dimension == crate::world::worldgen::DimensionId::Overworld && !p.dead)
            .count()
    };
    if total_overworld == 0 {
        return;
    }
    let pct = state
        .game_rules
        .read()
        .players_sleeping_percentage
        .clamp(0, 100) as u32;
    let day_time = state.level_meta.read().day_time;
    let outcome = state
        .sleeping
        .write()
        .tick_all(total_overworld, pct, day_time);
    if let SleepTickOutcome::SkipNight { day_time: new_day } = outcome {
        let (game_time, day_time_now) = state.set_day_time(new_day).await;
        if let Ok(bytes) = encode_to_bytes(&rad_core::packet::play::SetTime::overworld(
            game_time,
            day_time_now,
            1.0,
        )) {
            state
                .broadcast_bytes_in_dimension_except(
                    crate::world::worldgen::DimensionId::Overworld,
                    bytes,
                    None,
                )
                .await;
        }
        state
            .broadcast_chat("Sleeping through the night".to_owned())
            .await;
    }
}

/// Combined boss + sleep step for the main tick loop.
pub async fn step_boss_and_sleep_tick(state: &ServerState) {
    step_boss_tick(state).await;
    step_sleep_tick(state).await;
}

pub(super) async fn apply_player_damage(
    state: &ServerState,
    entity_id: i32,
    amount: f32,
    attack_yaw: f32,
    knockback: Option<(f64, f64, f64)>,
) {
    if amount <= 0.0 {
        return;
    }
    let damage_ctx = {
        let players = state.players.read();
        players.get(&entity_id).and_then(|p| {
            if p.dead || (p.game_mode != 0 && p.game_mode != 2) {
                None
            } else {
                Some(ServerPlayerContext {
                    entity_id: p.entity_id,
                    username: p.username.clone(),
                    x: p.x,
                    y: p.y,
                    z: p.z,
                    hp: p.hp,
                })
            }
        })
    };
    if let Some(ref ctx) = damage_ctx {
        let (res, actions) = state.radons.read().dispatch_damage(ctx, amount);
        state.execute_radon_actions(actions).await;
        if res == ServerEventResult::Cancel {
            return;
        }
    }
    let update = {
        let mut players = state.players.write();
        let Some(p) = players.get_mut(&entity_id) else {
            return;
        };
        if p.dead || (p.game_mode != 0 && p.game_mode != 2) {
            return;
        }
        p.hp = (p.hp - amount).max(0.0);
        if p.hp <= 0.0 {
            p.dead = true;
        }
        Some((
            p.hp,
            p.food,
            p.saturation,
            p.tx.clone(),
            p.username.clone(),
            p.dead,
            p.dimension,
            p.uuid,
        ))
    };

    let Some((hp, food, saturation, tx, username, died, player_dim, uuid)) = update else {
        return;
    };

    // Damage interrupts sleep (vanilla wakes a sleeping player).
    state.sleeping.write().on_player_damaged(uuid);

    if let Ok(bytes) = encode_to_bytes(&SetHealth {
        health: hp,
        food: VarInt(food),
        food_saturation: saturation,
    }) {
        let _ = tx.try_send(bytes);
    }

    state
        .broadcast_in_dimension_except(
            player_dim,
            &HurtAnimation {
                entity_id: VarInt(entity_id),
                yaw: attack_yaw,
            },
            None,
        )
        .await;

    if let Some((kx, ky, kz)) = knockback {
        state
            .broadcast_in_dimension_except(
                player_dim,
                &SetEntityMotion {
                    entity_id: VarInt(entity_id),
                    velocity: LpVec3::new(kx, ky, kz),
                },
                None,
            )
            .await;
    }

    if died {
        state.broadcast_chat(format!("{username} died.")).await;
    }
}

/// Checks if any active player is standing in a Nether or End portal and transitions dimensions.
#[allow(dead_code)]
pub async fn step_player_portals(state: &ServerState) {
    let mut scratch = Vec::new();
    step_player_portals_with_scratch(state, &mut scratch).await;
}

/// [`step_player_portals`] reusing a caller-owned snapshot buffer
/// (plan 8.8): the buffer is cleared and refilled on every call.
pub(crate) async fn step_player_portals_with_scratch(
    state: &ServerState,
    snapshot_scratch: &mut Vec<(
        i32,
        crate::world::worldgen::DimensionId,
        f64,
        f64,
        f64,
        u8,
        bool,
    )>,
) {
    use crate::registries::state_in_entry;
    use crate::world::worldgen::DimensionId;

    let nether_portal = state.registries.block_by_name("minecraft:nether_portal");
    let end_portal = state.registries.block_by_name("minecraft:end_portal");
    let end_gateway = state.registries.block_by_name("minecraft:end_gateway");
    if nether_portal.is_none() && end_portal.is_none() && end_gateway.is_none() {
        return;
    }

    snapshot_scratch.clear();
    {
        let players = state.players.read();
        snapshot_scratch.extend(
            players
                .iter()
                .map(|(&eid, p)| (eid, p.dimension, p.x, p.y, p.z, p.game_mode, p.dead)),
        );
    }
    let snapshot = &*snapshot_scratch;

    type PortalTransition = (
        i32,
        DimensionId,
        (f64, f64, f64),
        crate::world::portals::PortalBlockUpdates,
    );
    let mut transitions: Vec<PortalTransition> = Vec::new();

    {
        let mut world = state.world.write();
        let mut pstate = state.portal_state.write();

        // Prune disconnected players.
        pstate.retain(|eid, _| snapshot.iter().any(|(id, ..)| id == eid));

        for (eid, dim, x, y, z, mode, dead) in snapshot_scratch.drain(..) {
            let entry = pstate.entry(eid).or_insert((0, 0));
            if entry.1 > 0 {
                entry.1 -= 1;
            }
            if dead {
                entry.0 = 0;
                continue;
            }
            let bx = x.floor() as i32;
            let by = y.floor() as i32;
            let bz = z.floor() as i32;
            let feet_block = world.get_block_in(dim, bx, by, bz);

            if end_portal
                .as_ref()
                .is_some_and(|ep| state_in_entry(ep, feet_block))
            {
                if entry.1 == 0 {
                    entry.0 = 0;
                    entry.1 = 40;
                    if dim == DimensionId::End {
                        let spawn = (
                            state.config.spawn_x,
                            state.config.spawn_y,
                            state.config.spawn_z,
                        );
                        transitions.push((eid, DimensionId::Overworld, spawn, Vec::new()));
                    } else {
                        let updates = crate::world::portals::ensure_end_spawn_platform(&mut world);
                        transitions.push((eid, DimensionId::End, (100.5, 49.0, 0.5), updates));
                    }
                }
                continue;
            }

            // End gateway: same-dimension teleport between the main ring
            // and the outer partner ring (cooldown prevents bouncing back).
            if dim == DimensionId::End
                && end_gateway.is_some()
                && entry.1 == 0
                && let Some(dest) =
                    crate::world::portals::resolve_end_gateway_teleport(&mut world, dim, x, y, z)
            {
                entry.1 = crate::world::portals::END_GATEWAY_COOLDOWN_TICKS;
                transitions.push((eid, DimensionId::End, dest, Vec::new()));
                continue;
            }

            if nether_portal
                .as_ref()
                .is_some_and(|np| state_in_entry(np, feet_block))
                && matches!(dim, DimensionId::Overworld | DimensionId::Nether)
            {
                if entry.1 == 0 {
                    let threshold = if mode == 1 { 1 } else { 80 };
                    entry.0 = entry.0.saturating_add(1);
                    if entry.0 >= threshold {
                        entry.0 = 0;
                        entry.1 = 80;
                        let target_dim = if dim == DimensionId::Overworld {
                            DimensionId::Nether
                        } else {
                            DimensionId::Overworld
                        };
                        let (tx, tz) = if dim == DimensionId::Overworld {
                            (bx.div_euclid(8), bz.div_euclid(8))
                        } else {
                            (bx.saturating_mul(8), bz.saturating_mul(8))
                        };
                        let (target_pos, updates) =
                            crate::world::portals::find_or_create_nether_portal(
                                &mut world, target_dim, tx, by, tz,
                            );
                        transitions.push((eid, target_dim, target_pos, updates));
                    }
                }
            } else {
                entry.0 = 0;
            }
        }
    }

    for (eid, target_dim, target_pos, updates) in transitions {
        state
            .switch_player_dimension_at(eid, target_dim, Some(target_pos))
            .await;
        for (ux, uy, uz, st) in updates {
            state
                .broadcast_in_dimension_except(
                    target_dim,
                    &BlockUpdate {
                        pos: BlockPos::new(ux, uy, uz),
                        block_state: VarInt(i32::from(st)),
                    },
                    None,
                )
                .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;

    fn batch_state(chunk_credit: f32, unacknowledged_batches: u8) -> ChunkBatchState {
        ChunkBatchState {
            desired_chunks_per_tick: 0.0,
            unacknowledged_batches,
            chunk_credit,
        }
    }

    fn pending(coords: &[(i32, i32)]) -> VecDeque<(i32, i32)> {
        coords.iter().copied().collect()
    }

    #[test]
    fn failed_send_retains_front_chunk_and_credit_in_order() {
        let mut queue = pending(&[(0, 0), (1, 0), (2, 0)]);
        let mut state = batch_state(10.0, 0);
        let attempted = RefCell::new(Vec::new());

        let outcome = attempt_front_pending_chunk(&mut queue, &mut state, |coord| {
            attempted.borrow_mut().push(coord);
            false
        });

        assert_eq!(outcome, PendingChunkAttempt::SendFailedRetained);
        // Only the front chunk was attempted (no leapfrogging), exactly once.
        assert_eq!(*attempted.borrow(), [(0, 0)]);
        // The whole queue, including the failed chunk, is retained in order.
        assert_eq!(queue, pending(&[(0, 0), (1, 0), (2, 0)]));
        // No credit or unacknowledged-batch window was consumed.
        assert_eq!(state.chunk_credit, 10.0);
        assert_eq!(state.unacknowledged_batches, 0);
    }

    #[test]
    fn retained_chunk_is_retried_first_and_sent_on_later_tick() {
        let mut queue = pending(&[(0, 0), (1, 0)]);
        let mut state = batch_state(10.0, 0);
        let attempted = RefCell::new(Vec::new());

        let first = attempt_front_pending_chunk(&mut queue, &mut state, |coord| {
            attempted.borrow_mut().push(coord);
            false
        });
        let second = attempt_front_pending_chunk(&mut queue, &mut state, |coord| {
            attempted.borrow_mut().push(coord);
            true
        });

        assert_eq!(first, PendingChunkAttempt::SendFailedRetained);
        assert_eq!(second, PendingChunkAttempt::Sent);
        // The failed chunk stayed at the head and was retried before (1, 0).
        assert_eq!(*attempted.borrow(), [(0, 0), (0, 0)]);
        assert_eq!(queue, pending(&[(1, 0)]));
        // Credit was consumed exactly once, by the successful send.
        assert_eq!(state.chunk_credit, 9.0);
        assert_eq!(state.unacknowledged_batches, 1);
    }

    #[test]
    fn successful_send_pops_front_and_consumes_credit() {
        let mut queue = pending(&[(3, -1), (4, -1)]);
        let mut state = batch_state(2.0, 1);

        let outcome = attempt_front_pending_chunk(&mut queue, &mut state, |_| true);

        assert_eq!(outcome, PendingChunkAttempt::Sent);
        assert_eq!(queue, pending(&[(4, -1)]));
        assert_eq!(state.chunk_credit, 1.0);
        assert_eq!(state.unacknowledged_batches, 2);
    }

    #[test]
    fn insufficient_credit_or_full_batch_window_never_attempts_send() {
        for state in [batch_state(0.5, 0), batch_state(10.0, 3)] {
            let mut queue = pending(&[(0, 0), (1, 0)]);
            let (credit, unacknowledged) = (state.chunk_credit, state.unacknowledged_batches);
            let mut state = state;
            let called = Cell::new(false);

            let outcome = attempt_front_pending_chunk(&mut queue, &mut state, |_| {
                called.set(true);
                true
            });

            assert_eq!(outcome, PendingChunkAttempt::AwaitingCredit);
            assert!(!called.get());
            assert_eq!(queue, pending(&[(0, 0), (1, 0)]));
            assert_eq!(state.chunk_credit, credit);
            assert_eq!(state.unacknowledged_batches, unacknowledged);
        }
    }

    #[test]
    fn empty_pending_queue_never_attempts_send() {
        let mut queue = VecDeque::new();
        let mut state = batch_state(10.0, 0);
        let called = Cell::new(false);

        let outcome = attempt_front_pending_chunk(&mut queue, &mut state, |_| {
            called.set(true);
            true
        });

        assert_eq!(outcome, PendingChunkAttempt::NoPendingChunk);
        assert!(!called.get());
        assert_eq!(state.chunk_credit, 10.0);
        assert_eq!(state.unacknowledged_batches, 0);
    }

    fn raw_frame(id: i32, payload: &'static [u8]) -> rad_core::codec::RawPacket {
        rad_core::codec::RawPacket {
            id,
            payload: Bytes::from_static(payload),
        }
    }

    #[test]
    fn only_chunk_batch_received_is_forwarded_to_tick() {
        use rad_core::packet::Packet as _;

        // Body is a single VarInt: chunks_received = 3.
        let frame = raw_frame(rad_core::packet::play::ChunkBatchReceived::ID, &[0x03]);
        let Some(PlayTickInput::InboundFrame {
            session_id,
            payload,
            ..
        }) = inbound_frame_tick_input(42, &frame)
        else {
            panic!("ChunkBatchReceived must be forwarded to the tick loop");
        };
        assert_eq!(session_id, 42);

        // The forwarded payload must match the tick handler's decoding contract:
        // VarInt packet id followed by the packet body.
        let mut cursor = std::io::Cursor::new(payload);
        let packet_id = rad_core::types::VarInt::decode(&mut cursor).expect("packet id VarInt");
        assert_eq!(packet_id.0, rad_core::packet::play::ChunkBatchReceived::ID);
        let batch = rad_core::packet::play::ChunkBatchReceived::decode_body(&mut cursor)
            .expect("ChunkBatchReceived body");
        assert_eq!(batch.chunks_received.0, 3);

        // Traffic handled synchronously by the play loop must not be enqueued.
        for id in [
            rad_core::packet::play::KeepAliveServerbound::ID,
            rad_core::packet::play::ConfirmTeleportation::ID,
            rad_core::packet::play::MovePlayerPos::ID,
            rad_core::packet::play::MovePlayerPosRot::ID,
            0x7f,
        ] {
            assert!(
                inbound_frame_tick_input(42, &raw_frame(id, &[0x01])).is_none(),
                "packet id {id:#x} must not produce a tick input"
            );
        }
    }

    #[test]
    fn blob_store_quota_accounts_for_replacements() {
        // Pure accounting: replacing a key frees its old length first.
        assert_eq!(blob_total_after_put(0, 0, 10, 100), Some(10));
        assert_eq!(blob_total_after_put(10, 10, 25, 100), Some(25));
        assert_eq!(blob_total_after_put(90, 0, 10, 100), Some(100));
        assert_eq!(blob_total_after_put(90, 0, 11, 100), None);
        assert_eq!(blob_total_after_put(100, 40, 40, 100), Some(100));
        assert_eq!(blob_total_after_put(100, 40, 41, 100), None);

        // End-to-end through the FFI setter with a pre-filled total (no
        // 256 MiB allocation needed to exercise the rejection path).
        let players = FxHashMap::default();
        let mut blobs = FxHashMap::default();
        let mut total = MAX_BLOB_STORE_BYTES;
        let key = b"k";
        let value = b"v";
        let view = |s: &[u8]| ByteView {
            ptr: s.as_ptr(),
            len: s.len(),
        };
        {
            let mut services = HostServices {
                players: &players,
                blobs: &mut blobs,
                blobs_total_bytes: &mut total,
            };
            let ctx = std::ptr::from_mut(&mut services).cast::<c_void>();
            assert!(!unsafe { set_state_blob(ctx, view(key), view(value)) });
            assert!(services.blobs.is_empty());
        }

        // Once under quota the same put succeeds and updates the total.
        total = MAX_BLOB_STORE_BYTES - 1;
        {
            let mut services = HostServices {
                players: &players,
                blobs: &mut blobs,
                blobs_total_bytes: &mut total,
            };
            let ctx = std::ptr::from_mut(&mut services).cast::<c_void>();
            assert!(unsafe { set_state_blob(ctx, view(key), view(value)) });
            assert_eq!(
                services.blobs.get(key.as_slice()).map(Vec::as_slice),
                Some(value.as_slice())
            );
        }
        assert_eq!(total, MAX_BLOB_STORE_BYTES);
    }

    #[test]
    fn fan_out_collect_drains_queue_into_dimensioned_packets() {
        use crate::world::WorldState;
        use rad_core::packet::Packet as _;
        use std::sync::Arc;

        let regs = Arc::new(
            crate::registries::Version26_3Registries::from_provider(
                Arc::new(crate::registries::synthetic_26_3_test_provider()),
                true,
            )
            .expect("synthetic 26.3 registries"),
        );
        let mut world = WorldState::new_with_registries(None, regs);
        let dim = crate::world::worldgen::DimensionId::Overworld;
        let tables = world.light_tables_arc();
        let light_state = (1..=512u16)
            .find(|&s| tables.emission(s) > 0)
            .expect("synthetic provider should have a light-emitting block");
        drop(tables);

        // Populate stored light without queueing an update.
        let _ = world.chunk_packet_in(dim, 0, 0);
        assert!(
            world.pending_light_update_coords().is_empty(),
            "lazy stored-light population must not queue an update"
        );
        assert!(
            world.stored_light(dim, 0, 0).is_some(),
            "stored light populated by encode"
        );

        // A light-emitting edit relights and queues the centre chunk.
        assert!(world.set_block_in(dim, 4, 65, 4, light_state));
        let queued_before = world.pending_light_update_coords();
        assert!(
            queued_before.contains(&(dim, 0, 0)),
            "edit must queue (0, 0): {queued_before:?}"
        );

        let collected = collect_pending_light_updates(&mut world);
        assert_eq!(collected.len(), queued_before.len());
        assert!(collected.iter().all(|(d, _)| *d == dim));
        let (_, pkt) = collected
            .iter()
            .find(|(_, p)| p.chunk_x == 0 && p.chunk_z == 0)
            .expect("centre chunk packet collected");
        assert!(
            !pkt.block_lights.is_empty(),
            "emitting edit must produce non-empty block-light arrays"
        );
        // Collected packet must re-encode cleanly at the confirmed ID.
        assert_eq!(
            rad_core::packet::play::UpdateLight::ID,
            49,
            "Wave 19 confirmed light_update ID"
        );

        // Queue is drained: a second collect yields nothing.
        assert!(world.pending_light_update_coords().is_empty());
        assert!(collect_pending_light_updates(&mut world).is_empty());
    }
}
