//! State owned by the synchronous 26.3 logic module.

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bytes::BytesMut;
use rad_core::codec::{RawPacket, encode_packet};
use rad_core::logic_abi::{ByteView, HostContext};
use rad_core::packet::Packet;
use rad_core::packet::play::{
    ContainerClick, ContainerClose, ContainerSetSlot, GameEvent, KeepAliveClientbound,
    KeepAliveServerbound, MoveEntityPosRot, MovePlayerPos, MovePlayerPosRot, MovePlayerRot,
    MovePlayerStatusOnly, PlayLogin, PlayerInfoAddEntry, PlayerInfoRemove, PlayerInfoUpdate,
    RemoveEntities, RotateHead, SetCarriedItem, SetChunkCacheCenter, SetDefaultSpawnPosition,
    SpawnEntity, SynchronizePlayerPosition,
};
use rad_core::types::{BlockPos, LpVec3, VarInt};
use rad_core::version_package::LoadedVersionPackage;

use crate::net::DllPlayerState;
use crate::registries::{ArcPackageRegistryProvider, Version26_3Registries};
use crate::world::{WorldState, containers::ContainerStore, worldgen::WorldGenerator};

const CHECKPOINT_KEY: &[u8] = b"v26_3_checkpoint";
const MAX_CHECKPOINT_BYTES: usize = 256 * 1024 * 1024;

/// World and session state with no socket writers or Tokio channels.
pub struct DllGameplayState {
    world: WorldState,
    chests: ContainerStore,
    players: HashMap<u64, DllPlayerState>,
}

impl DllGameplayState {
    /// Registers a new session and emits its initial Play state.
    /// Returns false if validation fails or the host rejects initial packets.
    ///
    /// # Safety
    /// The host context must remain valid and copy emitted packets before returning.
    pub unsafe fn handle_session_joined(
        &mut self,
        host: &HostContext,
        session_id: u64,
        mut player: DllPlayerState,
        config: &crate::config::ServerConfig,
    ) -> rad_core::error::Result<bool> {
        if player.validate_checkpoint().is_err()
            || self.players.contains_key(&session_id)
            || self.players.values().any(|other| {
                other.checkpoint_entity_id() == player.checkpoint_entity_id()
                    || other.checkpoint_uuid() == player.checkpoint_uuid()
            })
        {
            return Ok(false);
        }
        let dim = player.dimension;
        let (x, y, z, yaw, pitch) = player.transform;
        let world_limit = f64::from(config.max_world_size);
        if x.abs() > world_limit || z.abs() > world_limit {
            return Ok(false);
        }
        let cx = (x / 16.0).floor() as i32;
        let cz = (z / 16.0).floor() as i32;
        let initial_radius = config.view_distance.clamp(2, 4);
        let info = |p: &DllPlayerState| PlayerInfoAddEntry {
            uuid: p.checkpoint_uuid(),
            name: p.username.clone(),
            properties: Vec::new(),
            game_mode: VarInt(i32::from(p.game_mode)),
            listed: true,
            latency: VarInt(0),
        };
        let spawn = |p: &DllPlayerState| {
            let (x, y, z, yaw, pitch) = p.transform;
            SpawnEntity {
                entity_id: VarInt(p.checkpoint_entity_id()),
                uuid: p.checkpoint_uuid(),
                entity_type: VarInt(self.world.registries().entities.player),
                x,
                y,
                z,
                velocity: LpVec3::ZERO,
                pitch: crate::net::deg_to_angle(pitch),
                yaw: crate::net::deg_to_angle(yaw),
                head_yaw: crate::net::deg_to_angle(yaw),
                data: VarInt(0),
            }
        };
        let mut initial = BytesMut::new();
        encode_packet(
            &PlayLogin {
                entity_id: player.checkpoint_entity_id(),
                is_hardcore: config.hardcore,
                dimension_names: vec![
                    "minecraft:overworld".into(),
                    "minecraft:the_nether".into(),
                    "minecraft:the_end".into(),
                ],
                max_players: VarInt(config.max_players),
                view_distance: VarInt(config.view_distance),
                simulation_distance: VarInt(config.simulation_distance),
                reduced_debug_info: false,
                enable_respawn_screen: true,
                do_limited_crafting: false,
                dimension_type: VarInt(dim.type_id()),
                dimension_name: dim.resource_name().into(),
                hashed_seed: 0,
                game_mode: player.game_mode,
                previous_game_mode: -1,
                is_debug: false,
                is_flat: !config.world_type.eq_ignore_ascii_case("seeded")
                    && !self
                        .world
                        .world_dir()
                        .is_some_and(|dir| dir.join("dimensions").is_dir()),
                portal_cooldown: VarInt(0),
                sea_level: VarInt(64),
                online_mode: false,
                enforces_secure_chat: false,
            },
            &mut initial,
        )?;
        encode_packet(
            &SetChunkCacheCenter {
                chunk_x: VarInt(cx),
                chunk_z: VarInt(cz),
            },
            &mut initial,
        )?;
        encode_packet(
            &SetDefaultSpawnPosition {
                dimension_name: dim.resource_name().into(),
                location: BlockPos::new(
                    config.spawn_x as i32,
                    config.spawn_y as i32,
                    config.spawn_z as i32,
                ),
                yaw: 0.0,
                pitch: 0.0,
            },
            &mut initial,
        )?;
        encode_packet(
            &GameEvent {
                event: GameEvent::START_WAITING_FOR_CHUNKS,
                value: 0.0,
            },
            &mut initial,
        )?;
        encode_packet(
            &SynchronizePlayerPosition {
                teleport_id: VarInt(1),
                x,
                y,
                z,
                vx: 0.0,
                vy: 0.0,
                vz: 0.0,
                yaw,
                pitch,
                flags: 0,
            },
            &mut initial,
        )?;
        encode_packet(
            &PlayerInfoUpdate {
                entries: self
                    .players
                    .values()
                    .map(info)
                    .chain(std::iter::once(info(&player)))
                    .collect(),
            },
            &mut initial,
        )?;
        for other in self.players.values().filter(|other| other.dimension == dim) {
            encode_packet(&spawn(other), &mut initial)?;
        }
        let mut announcement = BytesMut::new();
        encode_packet(
            &PlayerInfoUpdate {
                entries: vec![info(&player)],
            },
            &mut announcement,
        )?;
        encode_packet(&spawn(&player), &mut announcement)?;
        // SAFETY: The host copies each packet batch during the callback.
        if !unsafe { (host.emit_packet)(host.ctx, session_id, initial.as_ptr(), initial.len()) } {
            return Ok(false);
        }
        player.loaded_chunks.clear();
        self.players.insert(session_id, player);
        for (chunk_x, chunk_z) in crate::world::chunks_in_radius(cx, cz, initial_radius) {
            // SAFETY: Same host context and callback lifetime as the join.
            let sent = unsafe { self.emit_chunk(host, session_id, chunk_x, chunk_z) };
            if !matches!(sent, Ok(true)) {
                self.players.remove(&session_id);
                // SAFETY: The session has received only part of its initial state.
                unsafe { (host.disconnect_session)(host.ctx, session_id) };
                return sent;
            }
        }
        for (&recipient, other) in &self.players {
            if recipient != session_id && other.dimension == dim {
                // SAFETY: The host copies this borrowed buffer during the call.
                unsafe {
                    (host.emit_packet)(
                        host.ctx,
                        recipient,
                        announcement.as_ptr(),
                        announcement.len(),
                    )
                };
            }
        }
        Ok(true)
    }

    /// Removes a session and updates the remaining players' entity and tab lists.
    ///
    /// # Safety
    /// The host context must remain valid and copy emitted bytes before returning.
    pub unsafe fn handle_session_left(
        &mut self,
        host: &HostContext,
        session_id: u64,
    ) -> rad_core::error::Result<()> {
        let Some(player) = self.players.get(&session_id) else {
            return Ok(());
        };
        let dimension = player.dimension;
        let mut entity = BytesMut::new();
        encode_packet(
            &RemoveEntities {
                entity_ids: vec![VarInt(player.checkpoint_entity_id())],
            },
            &mut entity,
        )?;
        let mut player_info = BytesMut::new();
        encode_packet(
            &PlayerInfoRemove {
                uuids: vec![player.checkpoint_uuid()],
            },
            &mut player_info,
        )?;
        self.players.remove(&session_id);
        for (&recipient, viewer) in &self.players {
            // SAFETY: The host copies each borrowed buffer during the call.
            unsafe {
                if viewer.dimension == dimension
                    && !(host.emit_packet)(host.ctx, recipient, entity.as_ptr(), entity.len())
                {
                    continue;
                }
                (host.emit_packet)(host.ctx, recipient, player_info.as_ptr(), player_info.len());
            }
        }
        Ok(())
    }

    /// Builds an isolated gameplay state from a validated 26.3 version package
    /// and the selected world's persisted containers.
    pub fn from_version_package(
        package: Arc<LoadedVersionPackage>,
        world_dir: PathBuf,
        generator: WorldGenerator,
    ) -> io::Result<Self> {
        let provider = Arc::new(ArcPackageRegistryProvider(package));
        let registries = Version26_3Registries::from_provider(provider, false)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
        let chests = ContainerStore::try_load_from_dir(&world_dir)?;
        let world = WorldState::new_with_registries(Some(world_dir), Arc::new(registries))
            .with_generator(generator);
        Ok(Self::new(world, chests))
    }

    /// Initializes the gameplay state with the selected world's registries and containers.
    pub fn new(world: WorldState, chests: ContainerStore) -> Self {
        Self {
            world,
            chests,
            players: HashMap::new(),
        }
    }

    /// Sends a column in the player's current dimension.
    /// Returns false if the session is missing or the host rejects the packet.
    ///
    /// # Safety
    /// The host context must remain valid for this call and copy emitted bytes
    /// before returning.
    pub unsafe fn emit_chunk(
        &mut self,
        host: &HostContext,
        session_id: u64,
        x: i32,
        z: i32,
    ) -> rad_core::error::Result<bool> {
        let Some(player) = self.players.get_mut(&session_id) else {
            return Ok(false);
        };
        if player.loaded_chunks.contains(&(x, z)) {
            return Ok(true);
        }
        let chunk = self.world.chunk_packet_in(player.dimension, x, z);
        let mut bytes = BytesMut::new();
        encode_packet(&chunk, &mut bytes)?;
        // SAFETY: The host copies this borrowed buffer during the callback.
        if unsafe { (host.emit_packet)(host.ctx, session_id, bytes.as_ptr(), bytes.len()) } {
            player.loaded_chunks.insert((x, z));
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Acknowledges a Keep Alive frame for a registered player.
    /// Returns false for an unknown session, malformed frame, or mismatched token.
    pub fn acknowledge_keep_alive(&mut self, session_id: u64, frame: &RawPacket) -> bool {
        let Some(player) = self.players.get_mut(&session_id) else {
            return false;
        };
        let Ok(reply) = frame.decode_as::<KeepAliveServerbound>() else {
            return false;
        };
        if player
            .pending_keep_alive
            .is_none_or(|(id, _)| id != reply.id)
        {
            return false;
        }
        player.pending_keep_alive = None;
        true
    }

    /// Advances keep-alive deadlines and emits probes to sessions without a pending token.
    ///
    /// # Safety
    /// The host context must provide valid callbacks for the duration of the call.
    pub unsafe fn tick_keep_alive(
        &mut self,
        host: &HostContext,
        elapsed: Duration,
        probe_id: Option<i64>,
    ) -> rad_core::error::Result<()> {
        let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        let packet = if let Some(id) = probe_id {
            let mut bytes = BytesMut::new();
            encode_packet(&KeepAliveClientbound { id }, &mut bytes)?;
            Some((id, bytes))
        } else {
            None
        };
        for (&session_id, player) in &mut self.players {
            if let Some((_, age)) = &mut player.pending_keep_alive {
                *age = age.saturating_add(elapsed_ms);
                if *age >= 30_000 {
                    // SAFETY: The caller supplies a valid host context.
                    unsafe { (host.disconnect_session)(host.ctx, session_id) };
                }
            } else if let Some((id, bytes)) = &packet {
                // SAFETY: The host copies the packet before this borrow ends.
                if unsafe { (host.emit_packet)(host.ctx, session_id, bytes.as_ptr(), bytes.len()) }
                {
                    player.pending_keep_alive = Some((*id, 0));
                }
            }
        }
        Ok(())
    }

    /// Writes the full checkpoint to the host's temporary swap storage.
    ///
    /// # Safety
    /// The host must provide a valid ABI v6 context for the duration of this call.
    pub unsafe fn save_state(&self, host: &HostContext) -> io::Result<()> {
        let checkpoint = crate::checkpoint::save(&self.world, &self.chests, &self.players)?;
        let key = ByteView {
            ptr: CHECKPOINT_KEY.as_ptr(),
            len: CHECKPOINT_KEY.len(),
        };
        let value = ByteView {
            ptr: checkpoint.as_ptr(),
            len: checkpoint.len(),
        };
        // SAFETY: The key and checkpoint remain readable until the host copies them.
        if !unsafe { (host.set_state_blob)(host.ctx, key, value) } {
            return Err(io::Error::other("host rejected the 26.3 checkpoint"));
        }
        Ok(())
    }

    /// Reads and validates a staged checkpoint before replacing gameplay state.
    ///
    /// # Safety
    /// The host must provide a valid ABI v6 context for the duration of this call.
    pub unsafe fn restore_state(&mut self, host: &HostContext) -> io::Result<()> {
        let key = ByteView {
            ptr: CHECKPOINT_KEY.as_ptr(),
            len: CHECKPOINT_KEY.len(),
        };
        // SAFETY: A null output with zero capacity requests the required length.
        let size = unsafe { (host.get_state_blob)(host.ctx, key, std::ptr::null_mut(), 0) };
        if size == 0 || size > MAX_CHECKPOINT_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "missing or oversized 26.3 checkpoint",
            ));
        }
        let mut checkpoint = vec![0; size];
        // SAFETY: The output buffer remains writable for the reported capacity.
        let copied = unsafe { (host.get_state_blob)(host.ctx, key, checkpoint.as_mut_ptr(), size) };
        if copied != size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "26.3 checkpoint changed during restore",
            ));
        }
        crate::checkpoint::restore(
            &mut self.world,
            &mut self.chests,
            &mut self.players,
            &checkpoint,
        )
    }

    /// Dispatches one decrypted Play frame synchronously for a registered session.
    ///
    /// # Safety
    /// The host context must remain valid and copy emitted packets before returning.
    pub unsafe fn handle_play_frame(
        &mut self,
        host: &HostContext,
        session_id: u64,
        _seq: u64,
        frame: &RawPacket,
        config: &crate::config::ServerConfig,
    ) -> rad_core::error::Result<bool> {
        if frame.id == KeepAliveServerbound::ID {
            return Ok(self.acknowledge_keep_alive(session_id, frame));
        }

        if frame.id == MovePlayerPos::ID {
            if let Ok(mv) = frame.decode_as::<MovePlayerPos>() {
                // SAFETY: Same host context lifetime.
                return unsafe {
                    self.handle_move(
                        host,
                        session_id,
                        Some((mv.x, mv.y, mv.z)),
                        None,
                        (mv.flags & 1) != 0,
                        config,
                    )
                };
            }
            return Ok(false);
        }

        if frame.id == MovePlayerPosRot::ID {
            if let Ok(mv) = frame.decode_as::<MovePlayerPosRot>() {
                // SAFETY: Same host context lifetime.
                return unsafe {
                    self.handle_move(
                        host,
                        session_id,
                        Some((mv.x, mv.y, mv.z)),
                        Some((mv.yaw, mv.pitch)),
                        (mv.flags & 1) != 0,
                        config,
                    )
                };
            }
            return Ok(false);
        }

        if frame.id == MovePlayerRot::ID {
            if let Ok(mv) = frame.decode_as::<MovePlayerRot>() {
                // SAFETY: Same host context lifetime.
                return unsafe {
                    self.handle_move(
                        host,
                        session_id,
                        None,
                        Some((mv.yaw, mv.pitch)),
                        (mv.flags & 1) != 0,
                        config,
                    )
                };
            }
            return Ok(false);
        }

        if frame.id == MovePlayerStatusOnly::ID {
            return Ok(frame.decode_as::<MovePlayerStatusOnly>().is_ok());
        }

        if frame.id == SetCarriedItem::ID {
            if let Ok(carried) = frame.decode_as::<SetCarriedItem>()
                && let Some(player) = self.players.get_mut(&session_id)
            {
                player.selected_hotbar = (carried.slot.clamp(0, 8)) as u8;
                return Ok(true);
            }
            return Ok(false);
        }

        if frame.id == ContainerClose::ID {
            if frame.decode_as::<ContainerClose>().is_ok()
                && let Some(player) = self.players.get_mut(&session_id)
            {
                player.open_chest = None;
                return Ok(true);
            }
            return Ok(false);
        }

        if frame.id == ContainerClick::ID {
            if let Ok(click) = frame.decode_as::<ContainerClick>()
                && let Some(player) = self.players.get_mut(&session_id)
            {
                if click.window_id.0 == 0 {
                    // Player inventory slot sync.
                    let mut bytes = BytesMut::new();
                    encode_packet(
                        &ContainerSetSlot {
                            window_id: VarInt(0),
                            state_id: VarInt(click.state_id.0.wrapping_add(1)),
                            slot: click.slot,
                            item: click.carried_item,
                        },
                        &mut bytes,
                    )?;
                    // SAFETY: The host copies emitted bytes before returning.
                    unsafe {
                        (host.emit_packet)(host.ctx, session_id, bytes.as_ptr(), bytes.len());
                    }
                } else if let Some((_dim, bx, by, bz)) = player.open_chest {
                    let _ = self.chests.get_chest_mut(bx, by, bz);
                }
                return Ok(true);
            }
            return Ok(false);
        }

        Ok(true)
    }

    /// Updates a player's transform, broadcasts movement to peers, and streams newly entered chunks.
    ///
    /// # Safety
    /// The host context must remain valid and copy emitted packets before returning.
    unsafe fn handle_move(
        &mut self,
        host: &HostContext,
        session_id: u64,
        pos: Option<(f64, f64, f64)>,
        rot: Option<(f32, f32)>,
        on_ground: bool,
        config: &crate::config::ServerConfig,
    ) -> rad_core::error::Result<bool> {
        let Some(player) = self.players.get_mut(&session_id) else {
            return Ok(false);
        };
        let (old_x, old_y, old_z, old_yaw, old_pitch) = player.transform;
        let (new_x, new_y, new_z) = pos.unwrap_or((old_x, old_y, old_z));
        let (new_yaw, new_pitch) = rot.unwrap_or((old_yaw, old_pitch));
        let world_limit = f64::from(config.max_world_size);
        if new_x.abs() > world_limit || new_z.abs() > world_limit {
            return Ok(false);
        }
        player.transform = (new_x, new_y, new_z, new_yaw, new_pitch);
        let dim = player.dimension;
        let entity_id = VarInt(player.checkpoint_entity_id());

        let old_cx = (old_x / 16.0).floor() as i32;
        let old_cz = (old_z / 16.0).floor() as i32;
        let new_cx = (new_x / 16.0).floor() as i32;
        let new_cz = (new_z / 16.0).floor() as i32;

        let mut broadcast = BytesMut::new();
        let dx = ((new_x - old_x) * 4096.0).round() as i16;
        let dy = ((new_y - old_y) * 4096.0).round() as i16;
        let dz = ((new_z - old_z) * 4096.0).round() as i16;
        let yaw_byte = crate::net::deg_to_angle(new_yaw);
        let pitch_byte = crate::net::deg_to_angle(new_pitch);

        if pos.is_some() || rot.is_some() {
            encode_packet(
                &MoveEntityPosRot {
                    entity_id,
                    dx,
                    dy,
                    dz,
                    yaw: yaw_byte,
                    pitch: pitch_byte,
                    on_ground,
                    steps: Vec::new(),
                },
                &mut broadcast,
            )?;
            if rot.is_some() {
                encode_packet(
                    &RotateHead {
                        entity_id,
                        head_yaw: yaw_byte,
                    },
                    &mut broadcast,
                )?;
            }
        }

        if !broadcast.is_empty() {
            for (&recipient, other) in &self.players {
                if recipient != session_id && other.dimension == dim {
                    // SAFETY: The host copies emitted bytes before returning.
                    unsafe {
                        (host.emit_packet)(
                            host.ctx,
                            recipient,
                            broadcast.as_ptr(),
                            broadcast.len(),
                        );
                    }
                }
            }
        }

        if new_cx != old_cx || new_cz != old_cz {
            let mut center = BytesMut::new();
            encode_packet(
                &SetChunkCacheCenter {
                    chunk_x: VarInt(new_cx),
                    chunk_z: VarInt(new_cz),
                },
                &mut center,
            )?;
            // SAFETY: The host copies emitted bytes before returning.
            unsafe {
                (host.emit_packet)(host.ctx, session_id, center.as_ptr(), center.len());
            }
            let radius = config.view_distance.clamp(2, 4);
            for (cx, cz) in crate::world::chunks_in_radius(new_cx, new_cz, radius) {
                // SAFETY: Same host context lifetime.
                let _ = unsafe { self.emit_chunk(host, session_id, cx, cz) };
            }
        }

        Ok(true)
    }
}
