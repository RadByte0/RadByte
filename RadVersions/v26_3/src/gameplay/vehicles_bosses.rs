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
    /// Live healing crystals (dragon; seeded from End pillar crystals).
    pub active_crystals: u8,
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

    /// Registers a destroyed healing crystal (dragon).
    pub fn on_crystal_destroyed(&mut self) {
        self.active_crystals = self.active_crystals.saturating_sub(1);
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
        if self.active_crystals > 0 {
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
