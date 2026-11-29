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

/// Tracks a boss's health, phase, and bossbar progress (`0.0..=1.0`).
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
}

impl BossState {
    /// Spawns a boss with vanilla maximum health.
    #[must_use]
    pub const fn new(kind: BossKind, dimension: DimensionId) -> Self {
        let max_hp = match kind {
            BossKind::EnderDragon => 200.0,
            BossKind::Wither => 300.0,
        };
        Self {
            kind,
            dimension,
            hp: max_hp,
            max_hp,
        }
    }

    /// Applies `amount` damage and returns `true` if the boss died on this hit.
    pub fn apply_damage(&mut self, amount: f32) -> bool {
        if self.hp <= 0.0 || amount <= 0.0 {
            return false;
        }
        self.hp = (self.hp - amount).max(0.0);
        self.hp <= 0.0
    }

    /// Returns normalized bossbar progress (`0.0..=1.0`).
    #[must_use]
    pub fn boss_bar_progress(&self) -> f32 {
        (self.hp / self.max_hp).clamp(0.0, 1.0)
    }

    /// Returns `true` when the Wither enters its melee armor phase (`hp <= 50%`).
    #[must_use]
    pub fn is_wither_armored(&self) -> bool {
        matches!(self.kind, BossKind::Wither) && self.hp <= (self.max_hp * 0.5)
    }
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
