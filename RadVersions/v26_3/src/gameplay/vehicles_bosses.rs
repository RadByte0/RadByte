//! Vehicles (Boats, Minecarts), Bosses (Wither, Ender Dragon), and dimension-specific entities.

use crate::world::worldgen::DimensionId;

/// Supported rideable vehicle types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VehicleKind {
    /// Wooden boat (`minecraft:oak_boat`).
    Boat,
    /// Standard minecart (`minecraft:minecart`).
    Minecart,
}

/// Server-authoritative vehicle state.
#[derive(Debug, Clone, PartialEq)]
pub struct VehicleState {
    /// Entity ID of the vehicle.
    pub entity_id: i32,
    /// Vehicle type.
    pub kind: VehicleKind,
    /// Dimension containing the vehicle.
    pub dimension: DimensionId,
    /// X coordinate.
    pub x: f64,
    /// Y coordinate.
    pub y: f64,
    /// Z coordinate.
    pub z: f64,
    /// Horizontal velocity X.
    pub vx: f64,
    /// Horizontal velocity Z.
    pub vz: f64,
    /// Optional passenger entity ID.
    pub passenger_id: Option<i32>,
}

impl VehicleState {
    /// Mounts `passenger_id` if the vehicle is currently empty.
    pub fn mount(&mut self, passenger_id: i32) -> bool {
        if self.passenger_id.is_some() {
            return false;
        }
        self.passenger_id = Some(passenger_id);
        true
    }

    /// Dismounts the current passenger, returning its entity ID if present.
    pub fn dismount(&mut self) -> Option<i32> {
        self.passenger_id.take()
    }

    /// Advances vehicle position by one tick with friction damping.
    pub fn step_tick(&mut self, on_water_or_rail: bool) {
        self.x += self.vx;
        self.z += self.vz;
        let drag = match (self.kind, on_water_or_rail) {
            (VehicleKind::Boat, true) => 0.90,
            (VehicleKind::Boat, false) => 0.50,
            (VehicleKind::Minecart, true) => 0.96,
            (VehicleKind::Minecart, false) => 0.50,
        };
        self.vx *= drag;
        self.vz *= drag;
        if self.vx.abs() < 1e-4 {
            self.vx = 0.0;
        }
        if self.vz.abs() < 1e-4 {
            self.vz = 0.0;
        }
    }
}

/// Boss entity archetypes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BossKind {
    /// `minecraft:ender_dragon` (`200` HP, End).
    EnderDragon,
    /// `minecraft:wither` (`300` HP, any dimension).
    Wither,
}

/// Ender Dragon flight phases (deterministic subset, tick-count driven).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnderDragonPhase {
    /// Circling the centre island.
    Circling,
    /// Diving toward the nearest player.
    Strafing,
    /// Approaching the perch / breathing fireballs at a target.
    LandingApproach,
    /// Perched on the exit portal bedrock, breathing.
    Perching,
    /// Taking off back to circling.
    Takeoff,
    /// Death throes.
    Dying,
}

/// Events produced by one [`BossState::tick`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BossTickOutcome {
    /// `true` on the tick a Wither's spawn charge completes.
    pub charge_complete: bool,
    /// Projectile velocities (blocks/tick) fired this tick.
    pub projectiles: Vec<[f64; 3]>,
    /// `true` if the dragon breathes (fireball) this tick.
    pub breath: bool,
    /// `true` once HP is 0 (caller consumes death handling).
    pub died: bool,
    /// Remaining healing crystals cleared when the dragon died this tick
    /// (empty on every other tick). The net layer broadcasts their removal
    /// (and may explode each one) — see the Wave 21 coordinator TODOs.
    pub removed_crystals: Vec<EndCrystalEntity>,
}

/// Namespaced entity-type name for end crystals. The numeric ID is always
/// resolved from the active registries by this name (never hardcoded);
/// [`EntityIds`](crate::registries::EntityIds) has no `end_crystal` field
/// yet, so resolution goes through the registry provider — the same
/// source `EntityIds` itself is built from.
pub const END_CRYSTAL_ENTITY_NAME: &str = "minecraft:end_crystal";
/// Simplified crystal health: any landed hit destroys the crystal
/// (vanilla-like one-hit breakage for melee/projectile damage paths).
pub const END_CRYSTAL_MAX_HP: f32 = 1.0;
/// Simplified explosion power of a destroyed crystal (vanilla-ish 6).
pub const END_CRYSTAL_EXPLOSION_POWER: f64 = 6.0;
/// Radius (blocks) inside which a crystal explosion deals damage.
pub const END_CRYSTAL_EXPLOSION_RADIUS: f64 = 6.0;

/// Resolves the `minecraft:end_crystal` entity-type ID from `registries`
/// by name. `None` when the provider has no such entry (callers must not
/// materialise crystals then — and must not fall back to a guess).
#[must_use]
pub fn end_crystal_type_id(registries: &crate::registries::Version26_3Registries) -> Option<i32> {
    registries
        .provider()
        .entity_by_name(END_CRYSTAL_ENTITY_NAME)
}

/// Simplified crystal-explosion damage at `distance_blocks` from the
/// blast centre: linear falloff from 20.0 at point-blank to 0.0 at
/// [`END_CRYSTAL_EXPLOSION_RADIUS`]. Block damage is *not* modelled
/// (documented simplification): the explosion never alters blocks, which
/// also keeps the bedrock pillars under the crystals safe by construction.
/// The net layer applies this to players/mobs near a destroyed crystal.
#[must_use]
pub fn end_crystal_explosion_damage(distance_blocks: f64) -> f32 {
    if !distance_blocks.is_finite() || distance_blocks >= END_CRYSTAL_EXPLOSION_RADIUS {
        return 0.0;
    }
    let d = distance_blocks.max(0.0);
    (20.0 * (1.0 - d / END_CRYSTAL_EXPLOSION_RADIUS)) as f32
}

/// A real end-crystal entity on an obsidian pillar pedestal.
///
/// Crystals are owned by the dragon's [`BossState`] (their only consumer
/// is dragon healing), not by `EntityManager` (whose `MobKind` roster has
/// no crystal archetype and whose AI/pathing/despawn rules do not apply to
/// stationary crystals). The net attack path routes hits here via
/// [`BossState::damage_crystal`] / [`damage_end_crystal_in_bosses`].
#[derive(Debug, Clone, PartialEq)]
pub struct EndCrystalEntity {
    /// Server-assigned entity ID.
    pub entity_id: i32,
    /// Deterministic UUID (same OID derivation as `EntityManager` spawns).
    pub uuid: uuid::Uuid,
    /// Dimension containing the crystal (always End for pillar crystals).
    pub dimension: DimensionId,
    /// World X coordinate (pedestal block centre).
    pub x: f64,
    /// World Y coordinate (`pillar_crystal_positions` pedestal Y).
    pub y: f64,
    /// World Z coordinate (pedestal block centre).
    pub z: f64,
    /// Remaining health (starts at [`END_CRYSTAL_MAX_HP`]).
    pub hp: f32,
    /// Resolved `minecraft:end_crystal` entity-type ID (by name, see
    /// [`end_crystal_type_id`]).
    pub entity_type_id: i32,
}

impl EndCrystalEntity {
    /// Chunk coordinates `(dimension, cx, cz)` containing this crystal.
    #[must_use]
    pub fn chunk_coords(&self) -> (DimensionId, i32, i32) {
        (
            self.dimension,
            (self.x.floor() as i32).div_euclid(16),
            (self.z.floor() as i32).div_euclid(16),
        )
    }

    /// Builds the clientbound `SpawnEntity` packet for the crystal.
    #[must_use]
    pub fn to_spawn_packet(&self) -> rad_core::packet::play::SpawnEntity {
        rad_core::packet::play::SpawnEntity {
            entity_id: rad_core::types::VarInt(self.entity_id),
            uuid: self.uuid,
            entity_type: rad_core::types::VarInt(self.entity_type_id),
            x: self.x,
            y: self.y,
            z: self.z,
            velocity: rad_core::types::LpVec3::new(0.0, 0.0, 0.0),
            pitch: 0,
            yaw: 0,
            head_yaw: 0,
            data: rad_core::types::VarInt(0),
        }
    }
}

/// Outcome of [`BossState::damage_crystal`].
#[derive(Debug, Clone, PartialEq)]
pub struct CrystalDamageOutcome {
    /// Entity ID of the damaged crystal.
    pub entity_id: i32,
    /// `true` when this hit destroyed the crystal (it was removed).
    pub destroyed: bool,
    /// Remaining HP after the hit (`0.0` when destroyed).
    pub remaining_hp: f32,
    /// Blast centre (crystal position) for explosion application.
    pub x: f64,
    /// Blast centre Y.
    pub y: f64,
    /// Blast centre Z.
    pub z: f64,
    /// Explosion power (see [`END_CRYSTAL_EXPLOSION_POWER`]).
    pub explosion_power: f64,
    /// Explosion radius in blocks (see [`END_CRYSTAL_EXPLOSION_RADIUS`]).
    pub explosion_radius: f64,
}

/// Tracks a boss's health, phase, position, and bossbar progress (`0.0..=1.0`).
///
/// Single authoritative boss state (Wave 14-15 Agent 4): `ServerState.bosses`
/// stores it and the net tick loop ticks it. `bosses_and_beacons.rs` is
/// parked as a shim re-exporting these types (it had no callers; this module
/// was already wired into `ServerState` and the `/summon` command).
#[derive(Debug, Clone, PartialEq)]
pub struct BossState {
    /// Boss archetype.
    pub kind: BossKind,
    /// Dimension containing the boss.
    pub dimension: DimensionId,
    /// Current health.
    pub hp: f32,
    /// Maximum health.
    pub max_hp: f32,
    /// World X coordinate.
    pub x: f64,
    /// World Y coordinate.
    pub y: f64,
    /// World Z coordinate.
    pub z: f64,
    /// Dragon flight phase (unused for Wither).
    pub phase: EnderDragonPhase,
    /// Ticks spent in the current phase.
    pub phase_ticks: u32,
    /// Remaining Wither spawn-charge invulnerability ticks.
    pub invulnerable_ticks: u16,
    /// Cached live-crystal count (dragon).
    ///
    /// Source-of-truth decision (Wave 21): once crystals are materialised
    /// as [`EndCrystalEntity`]s in [`Self::crystals`], that entity list is
    /// authoritative and this field is a synced cache of its alive count
    /// (see [`Self::sync_crystal_count`]). Before materialisation (legacy
    /// boss spawns with no entity IDs allocated yet) the seeded counter
    /// (`10` for dragons) is the effective count, preserving the old
    /// counter-only behaviour.
    pub active_crystals: u8,
    /// Materialised healing-crystal entities (dragon; empty until
    /// [`Self::ensure_pillar_crystals`] runs). Authoritative crystal
    /// store once [`Self::crystals_materialised`] is `true`.
    pub crystals: Vec<EndCrystalEntity>,
    /// Whether [`Self::crystals`] has been populated from the pillar
    /// pedestals (one-way: once `true` the entity list is the source of
    /// truth and [`Self::active_crystals`] is derived from it).
    pub crystals_materialised: bool,
    /// Crystal-heal counter (1 HP per 10 ticks while crystals live).
    pub heal_tick_counter: u8,
    /// Whether this dragon was already defeated before (respawn XP).
    pub previously_defeated: bool,
    /// Ticks until the next attack (Wither barrage / dragon breath).
    pub attack_cooldown: u16,
    /// Total ticks lived (deterministic orbit driver).
    pub age_ticks: u64,
    /// Player UUIDs already sent a BossBar `Add` for this boss.
    pub bossbar_viewers: Vec<uuid::Uuid>,
}

impl BossState {
    /// Ender Dragon maximum health.
    pub const DRAGON_MAX_HP: f32 = 200.0;
    /// Wither maximum health.
    pub const WITHER_MAX_HP: f32 = 300.0;
    /// Wither spawn-charge duration in ticks.
    pub const WITHER_INVULNERABLE_TICKS: u16 = 220;
    /// First dragon defeat XP.
    pub const DRAGON_FIRST_DEFEAT_XP: u32 = 12_000;
    /// Respawned dragon defeat XP.
    pub const DRAGON_RESPAWN_DEFEAT_XP: u32 = 500;

    /// Spawns a boss with vanilla maximum health at a default arena position.
    #[must_use]
    pub fn new(kind: BossKind, dimension: DimensionId) -> Self {
        let (max_hp, y) = match kind {
            BossKind::EnderDragon => (Self::DRAGON_MAX_HP, 76.0),
            BossKind::Wither => (Self::WITHER_MAX_HP, 66.0),
        };
        Self {
            kind,
            dimension,
            hp: max_hp,
            max_hp,
            x: 0.0,
            y,
            z: 0.0,
            phase: EnderDragonPhase::Circling,
            phase_ticks: 0,
            invulnerable_ticks: if kind == BossKind::Wither {
                Self::WITHER_INVULNERABLE_TICKS
            } else {
                0
            },
            active_crystals: if kind == BossKind::EnderDragon { 10 } else { 0 },
            crystals: Vec::new(),
            crystals_materialised: false,
            heal_tick_counter: 0,
            previously_defeated: false,
            attack_cooldown: 40,
            age_ticks: 0,
            bossbar_viewers: Vec::new(),
        }
    }

    /// Spawns a boss at `(x, y, z)`.
    #[must_use]
    pub fn spawn_at(kind: BossKind, dimension: DimensionId, x: f64, y: f64, z: f64) -> Self {
        let mut boss = Self::new(kind, dimension);
        boss.x = x;
        boss.y = y;
        boss.z = z;
        boss
    }

    /// Applies melee damage; `true` if the boss died on this hit.
    /// Withers are invulnerable during their spawn charge.
    pub fn apply_damage(&mut self, amount: f32) -> bool {
        self.apply_damage_kind(amount, false)
    }

    /// Applies projectile damage; armored Withers resist projectiles.
    pub fn apply_damage_projectile(&mut self, amount: f32) -> bool {
        self.apply_damage_kind(amount, true)
    }

    fn apply_damage_kind(&mut self, amount: f32, is_projectile: bool) -> bool {
        if self.hp <= 0.0 || amount <= 0.0 || !amount.is_finite() {
            return false;
        }
        if self.invulnerable_ticks > 0 {
            return false;
        }
        if is_projectile && self.is_wither_armored() {
            return false;
        }
        self.hp = (self.hp - amount).max(0.0);
        self.hp <= 0.0
    }

    /// Returns normalized bossbar progress (`0.0..=1.0`).
    #[must_use]
    pub fn boss_bar_progress(&self) -> f32 {
        if self.max_hp <= 0.0 {
            return 0.0;
        }
        (self.hp / self.max_hp).clamp(0.0, 1.0)
    }

    /// Returns `true` when the Wither enters its melee armor phase (`hp <= 50%`).
    #[must_use]
    pub fn is_wither_armored(&self) -> bool {
        matches!(self.kind, BossKind::Wither) && self.hp <= (self.max_hp * 0.5)
    }

    /// Dragon defeat XP (12,000 first / 500 on respawn); Wither: 0 here
    /// (its XP is granted by the kill path like other mobs).
    #[must_use]
    pub const fn defeat_xp(&self) -> u32 {
        match self.kind {
            BossKind::EnderDragon => {
                if self.previously_defeated {
                    Self::DRAGON_RESPAWN_DEFEAT_XP
                } else {
                    Self::DRAGON_FIRST_DEFEAT_XP
                }
            }
            BossKind::Wither => 0,
        }
    }

    /// Death drops `(item resource name, count)`: dragon egg / nether star.
    #[must_use]
    pub const fn death_drops(&self) -> &'static [(&'static str, i32)] {
        match self.kind {
            BossKind::EnderDragon => &[("minecraft:dragon_egg", 1)],
            BossKind::Wither => &[("minecraft:nether_star", 1)],
        }
    }

    /// Registers a destroyed healing crystal (dragon, counter-only path).
    ///
    /// Only meaningful before crystal entities are materialised: once
    /// [`Self::crystals_materialised`] is set, destruction must go through
    /// [`Self::damage_crystal`] so the entity list (source of truth) and
    /// the cached counter stay in sync; this then just re-syncs.
    pub fn on_crystal_destroyed(&mut self) {
        if self.crystals_materialised {
            self.sync_crystal_count();
        } else {
            self.active_crystals = self.active_crystals.saturating_sub(1);
        }
    }

    /// Effective live-crystal count: the alive entity count once
    /// materialised, otherwise the seeded counter.
    #[must_use]
    pub fn alive_crystal_count(&self) -> u8 {
        if self.crystals_materialised {
            u8::try_from(self.crystals.iter().filter(|c| c.hp > 0.0).count()).unwrap_or(u8::MAX)
        } else {
            self.active_crystals
        }
    }

    /// Syncs the cached [`Self::active_crystals`] counter from the entity
    /// store (when materialised) and returns the effective count. Healing
    /// decisions always go through this so the two representations can
    /// never silently diverge after materialisation.
    pub fn sync_crystal_count(&mut self) -> u8 {
        if self.crystals_materialised {
            self.active_crystals = self.alive_crystal_count();
        }
        self.active_crystals
    }

    /// Materialises the 10 pillar end crystals as real entities.
    ///
    /// Hook point (chosen, Wave 21): when the dragon boss first activates
    /// in the End — the net boss tick (`step_boss_tick`) calls this before
    /// ticking a dragon whose crystals are not yet materialised, allocates
    /// IDs from the shared entity counter, and broadcasts each crystal's
    /// `SpawnEntity` packet (the same spawn pattern projectiles use
    /// there). Chunk generation returns blocks only, so generation-time
    /// spawning is impossible; boss activation is the earliest point with
    /// both an entity-ID allocator and a dimension context. Idempotent:
    /// later calls return the existing entities unchanged.
    ///
    /// Only End dragons materialise pillar crystals; other bosses/dims
    /// return an empty list. `entity_type_id` must come from
    /// [`end_crystal_type_id`] (resolved by name, never hardcoded).
    pub fn ensure_pillar_crystals(
        &mut self,
        entity_type_id: i32,
        mut alloc_entity_id: impl FnMut() -> i32,
    ) -> &[EndCrystalEntity] {
        if self.crystals_materialised
            || !matches!(self.kind, BossKind::EnderDragon)
            || !matches!(self.dimension, DimensionId::End)
        {
            return &self.crystals;
        }
        for &(x, y, z) in &crate::world_core::worldgen::vanilla::end::pillar_crystal_positions() {
            let entity_id = alloc_entity_id();
            self.crystals.push(EndCrystalEntity {
                entity_id,
                uuid: uuid::Uuid::new_v3(&uuid::Uuid::NAMESPACE_OID, &entity_id.to_be_bytes()),
                dimension: self.dimension,
                x: f64::from(x) + 0.5,
                y: f64::from(y),
                z: f64::from(z) + 0.5,
                hp: END_CRYSTAL_MAX_HP,
                entity_type_id,
            });
        }
        self.crystals_materialised = true;
        self.sync_crystal_count();
        &self.crystals
    }

    /// Looks up a live crystal by entity ID.
    #[must_use]
    pub fn crystal(&self, crystal_entity_id: i32) -> Option<&EndCrystalEntity> {
        self.crystals
            .iter()
            .find(|c| c.entity_id == crystal_entity_id)
    }

    /// Materialised-crystal position snapshot for attack reach checks.
    pub fn crystal_pos(&self, crystal_entity_id: i32) -> Option<(DimensionId, f64, f64, f64)> {
        self.crystal(crystal_entity_id)
            .map(|c| (c.dimension, c.x, c.y, c.z))
    }

    /// Applies damage to one crystal entity. Returns `None` when no such
    /// crystal exists or the amount is non-positive/non-finite. A hit
    /// that drops HP to `<= 0` removes the crystal from the store, syncs
    /// the cached counter, and reports the explosion centre/power for the
    /// caller to apply area damage (see [`end_crystal_explosion_damage`];
    /// no block damage by design). Melee reach/LOS and hurt feedback are
    /// the net attack path's job, mirroring the boss branch there.
    pub fn damage_crystal(
        &mut self,
        crystal_entity_id: i32,
        amount: f32,
    ) -> Option<CrystalDamageOutcome> {
        if !amount.is_finite() || amount <= 0.0 {
            return None;
        }
        let idx = self
            .crystals
            .iter()
            .position(|c| c.entity_id == crystal_entity_id)?;
        let (x, y, z) = {
            let c = &mut self.crystals[idx];
            c.hp = (c.hp - amount).max(0.0);
            (c.x, c.y, c.z)
        };
        let destroyed = self.crystals[idx].hp <= 0.0;
        let remaining_hp = self.crystals[idx].hp;
        if destroyed {
            self.crystals.remove(idx);
            self.sync_crystal_count();
        }
        Some(CrystalDamageOutcome {
            entity_id: crystal_entity_id,
            destroyed,
            remaining_hp,
            x,
            y,
            z,
            explosion_power: END_CRYSTAL_EXPLOSION_POWER,
            explosion_radius: END_CRYSTAL_EXPLOSION_RADIUS,
        })
    }

    /// Clears every remaining crystal (dragon death). Returns the removed
    /// entities so the caller can broadcast removal (and optionally
    /// explode each, vanilla-ish simplified subset: every remaining
    /// crystal explodes at its pedestal). Counter syncs to `0`.
    pub fn clear_crystals_on_death(&mut self) -> Vec<EndCrystalEntity> {
        let removed = std::mem::take(&mut self.crystals);
        if self.crystals_materialised {
            self.sync_crystal_count();
        }
        removed
    }

    /// Whether >=4 end crystals placed on the exit portal can respawn the dragon.
    #[must_use]
    pub const fn can_respawn_dragon(placed_end_crystals: u8) -> bool {
        placed_end_crystals >= 4
    }

    /// Advances one deterministic tick. `target` = nearest same-dimension
    /// player position. Dragon: crystal heal + phase cycle with breath
    /// fireballs on approach/perch. Wither: charge countdown, then a
    /// 3-skull barrage every 40 ticks while hovering toward `target`.
    pub fn tick(&mut self, target: Option<(f64, f64, f64)>) -> BossTickOutcome {
        let mut outcome = BossTickOutcome::default();
        if self.hp <= 0.0 {
            // Dragon death clears every remaining healing crystal
            // (exploded/removed by the net layer from `removed_crystals`).
            if matches!(self.kind, BossKind::EnderDragon) {
                outcome.removed_crystals = self.clear_crystals_on_death();
            }
            outcome.died = true;
            return outcome;
        }
        self.age_ticks = self.age_ticks.saturating_add(1);
        self.phase_ticks = self.phase_ticks.saturating_add(1);
        if self.attack_cooldown > 0 {
            self.attack_cooldown -= 1;
        }
        match self.kind {
            BossKind::EnderDragon => self.tick_dragon(target, &mut outcome),
            BossKind::Wither => self.tick_wither(target, &mut outcome),
        }
        outcome.died = self.hp <= 0.0;
        outcome
    }

    fn tick_dragon(&mut self, target: Option<(f64, f64, f64)>, outcome: &mut BossTickOutcome) {
        // Healing derives from the synced crystal count (entity store when
        // materialised): while >= 1 crystal lives the dragon heals.
        if self.sync_crystal_count() > 0 {
            self.heal_tick_counter = self.heal_tick_counter.saturating_add(1);
            if self.heal_tick_counter >= 10 {
                self.heal_tick_counter = 0;
                self.hp = (self.hp + 1.0).min(self.max_hp);
            }
        }
        let duration = match self.phase {
            EnderDragonPhase::Circling => 300,
            EnderDragonPhase::Strafing => 120,
            EnderDragonPhase::LandingApproach => 120,
            EnderDragonPhase::Perching => 240,
            EnderDragonPhase::Takeoff => 80,
            EnderDragonPhase::Dying => 200,
        };
        if self.phase_ticks >= duration {
            self.phase = match self.phase {
                EnderDragonPhase::Circling => EnderDragonPhase::Strafing,
                EnderDragonPhase::Strafing => EnderDragonPhase::LandingApproach,
                EnderDragonPhase::LandingApproach => EnderDragonPhase::Perching,
                EnderDragonPhase::Perching => EnderDragonPhase::Takeoff,
                EnderDragonPhase::Takeoff | EnderDragonPhase::Dying => EnderDragonPhase::Circling,
            };
            self.phase_ticks = 0;
        }
        match self.phase {
            EnderDragonPhase::Circling => {
                let angle = self.age_ticks as f64 * 0.01;
                self.x = angle.cos() * 32.0;
                self.z = angle.sin() * 32.0;
                self.y = 76.0 + (self.age_ticks % 40) as f64 * 0.05;
            }
            EnderDragonPhase::Strafing | EnderDragonPhase::LandingApproach => {
                if let Some((tx, ty, tz)) = target {
                    let step = if self.phase == EnderDragonPhase::Strafing {
                        0.35
                    } else {
                        0.18
                    };
                    move_toward(self, tx, ty, tz, step);
                }
            }
            EnderDragonPhase::Perching => {
                self.x = 0.0;
                self.z = 0.0;
                self.y = 66.0;
            }
            EnderDragonPhase::Takeoff => {
                self.y += 0.25;
            }
            EnderDragonPhase::Dying => {
                self.y = self.y.max(65.0);
            }
        }
        if matches!(
            self.phase,
            EnderDragonPhase::LandingApproach | EnderDragonPhase::Perching
        ) && self.attack_cooldown == 0
        {
            if let Some(t) = target
                && let Some(vel) = aim_velocity((self.x, self.y, self.z), t, 0.7)
            {
                outcome.projectiles.push(vel);
                outcome.breath = true;
            }
            self.attack_cooldown = 20;
        }
    }

    fn tick_wither(&mut self, target: Option<(f64, f64, f64)>, outcome: &mut BossTickOutcome) {
        if self.invulnerable_ticks > 0 {
            self.invulnerable_ticks -= 1;
            if self.invulnerable_ticks == 0 {
                outcome.charge_complete = true;
            }
            return;
        }
        if let Some((tx, ty, tz)) = target {
            move_toward(self, tx, ty + 2.0, tz, 0.15);
            if self.attack_cooldown == 0 {
                for offset in [-0.6, 0.0, 0.6] {
                    if let Some(vel) = aim_velocity(
                        (self.x, self.y + 1.0, self.z),
                        (tx + offset, ty + 1.0, tz + offset),
                        0.8,
                    ) {
                        outcome.projectiles.push(vel);
                    }
                }
                self.attack_cooldown = 40;
            }
        }
    }
}

/// Routes crystal damage to whichever boss owns `crystal_entity_id`
/// (the net-layer attack entry point: crystals live in the owning
/// dragon's [`BossState`], not in `EntityManager`, so `damage_mob` can
/// never reach them). Returns `(boss_entity_id, outcome)`.
pub fn damage_end_crystal_in_bosses(
    bosses: &mut rustc_hash::FxHashMap<i32, BossState>,
    crystal_entity_id: i32,
    amount: f32,
) -> Option<(i32, CrystalDamageOutcome)> {
    for (&boss_eid, boss) in bosses.iter_mut() {
        if boss.crystal(crystal_entity_id).is_some() {
            return boss
                .damage_crystal(crystal_entity_id, amount)
                .map(|outcome| (boss_eid, outcome));
        }
    }
    None
}

fn move_toward(boss: &mut BossState, tx: f64, ty: f64, tz: f64, step: f64) {
    let (dx, dy, dz) = (tx - boss.x, ty - boss.y, tz - boss.z);
    let len = (dx * dx + dy * dy + dz * dz).sqrt();
    if len <= 1e-9 {
        return;
    }
    let s = step.min(len) / len;
    boss.x += dx * s;
    boss.y += dy * s;
    boss.z += dz * s;
}

fn aim_velocity(from: (f64, f64, f64), to: (f64, f64, f64), speed: f64) -> Option<[f64; 3]> {
    let (dx, dy, dz) = (to.0 - from.0, to.1 - from.1, to.2 - from.2);
    let len = (dx * dx + dy * dy + dz * dz).sqrt();
    if len <= 1e-9 || !len.is_finite() {
        return None;
    }
    Some([dx / len * speed, dy / len * speed, dz / len * speed])
}

/// `true` if blocks around `(x, y, z)` form the Wither spawn structure:
/// vertical soul-sand column `y-1..=y+1`, three wither skeleton skulls
/// across `y+2` at x-1, x, x+1. `block_name` resolves a position.
pub fn is_wither_spawn_structure(
    block_name: impl Fn(i32, i32, i32) -> Option<String>,
    x: i32,
    y: i32,
    z: i32,
) -> bool {
    let is = |bx: i32, by: i32, bz: i32, want: &str| {
        block_name(bx, by, bz)
            .is_some_and(|n| n == want || n.strip_prefix("minecraft:").is_some_and(|b| b == want))
    };
    if !(is(x, y - 1, z, "soul_sand") && is(x, y, z, "soul_sand") && is(x, y + 1, z, "soul_sand")) {
        return false;
    }
    is(x - 1, y + 2, z, "wither_skeleton_skull")
        && is(x, y + 2, z, "wither_skeleton_skull")
        && is(x + 1, y + 2, z, "wither_skeleton_skull")
}

/// `true` for beacon base blocks (iron/gold/emerald/diamond/netherite).
#[must_use]
pub fn is_beacon_base_block(name: &str) -> bool {
    let bare = name.strip_prefix("minecraft:").unwrap_or(name);
    matches!(
        bare,
        "iron_block" | "gold_block" | "emerald_block" | "diamond_block" | "netherite_block"
    )
}

/// Beacon effect range for a pyramid tier (`0..=4`).
#[must_use]
pub fn beacon_range_for_tier(tier: u8) -> f64 {
    match tier.min(4) {
        1 => 20.0,
        2 => 30.0,
        3 => 40.0,
        4 => 50.0,
        _ => 0.0,
    }
}

/// Beacon effect duration in ticks for a pyramid tier.
#[must_use]
pub fn beacon_effect_duration_ticks(tier: u8) -> u32 {
    (9 + u32::from(tier.min(4)) * 2) * 20
}

/// Dimension-specific hostile/neutral mob archetypes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DimensionMobKind {
    /// `minecraft:blaze` (Nether).
    Blaze,
    /// `minecraft:ghast` (Nether).
    Ghast,
    /// `minecraft:enderman` (all dimensions, primary in End).
    Enderman,
    /// `minecraft:shulker` (End).
    Shulker,
}

/// Returns `true` if `mob` naturally spawns in `dimension`.
#[must_use]
pub const fn natural_spawn_allowed(mob: DimensionMobKind, dimension: DimensionId) -> bool {
    match mob {
        DimensionMobKind::Blaze | DimensionMobKind::Ghast => {
            matches!(dimension, DimensionId::Nether)
        }
        DimensionMobKind::Shulker => matches!(dimension, DimensionId::End),
        DimensionMobKind::Enderman => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vehicle_mount_dismount_and_drag_work() {
        let mut boat = VehicleState {
            entity_id: 50,
            kind: VehicleKind::Boat,
            dimension: DimensionId::Overworld,
            x: 0.0,
            y: 63.0,
            z: 0.0,
            vx: 1.0,
            vz: 0.0,
            passenger_id: None,
        };
        assert!(boat.mount(10));
        assert!(!boat.mount(11));
        boat.step_tick(true);
        assert!((boat.x - 1.0).abs() < 1e-6);
        assert!((boat.vx - 0.9).abs() < 1e-6);
        assert_eq!(boat.dismount(), Some(10));
    }

    #[test]
    fn boss_phases_and_dimension_spawn_rules_work() {
        let mut wither = BossState::new(BossKind::Wither, DimensionId::Nether);
        assert!(!wither.is_wither_armored());
        // Spawn charge: invulnerable until the charge completes.
        assert!(!wither.apply_damage(150.0));
        wither.invulnerable_ticks = 0;
        assert!(!wither.apply_damage(150.0));
        assert!(wither.is_wither_armored());
        assert!((wither.boss_bar_progress() - 0.5).abs() < 1e-6);
        assert!(wither.apply_damage(200.0));

        assert!(natural_spawn_allowed(
            DimensionMobKind::Blaze,
            DimensionId::Nether
        ));
        assert!(!natural_spawn_allowed(
            DimensionMobKind::Blaze,
            DimensionId::Overworld
        ));
        assert!(natural_spawn_allowed(
            DimensionMobKind::Shulker,
            DimensionId::End
        ));
    }
}
