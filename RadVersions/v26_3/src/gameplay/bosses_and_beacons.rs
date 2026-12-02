//! Vanilla bosses (Ender Dragon, Wither) and Beacon pyramid validation.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnderDragonPhase {
    Circling,
    Strafing,
    LandingApproach,
    Perching,
    Takeoff,
    Dying,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EnderDragonState {
    pub hp: f32,
    pub phase: EnderDragonPhase,
    pub active_crystals: u8,
    pub previously_defeated: bool,
    pub heal_tick_counter: u8,
}

impl EnderDragonState {
    pub const MAX_HP: f32 = 200.0;
    pub const FIRST_DEFEAT_XP: u32 = 12_000;
    pub const RESPAWN_DEFEAT_XP: u32 = 500;

    #[must_use]
    pub const fn new(previously_defeated: bool) -> Self {
        Self {
            hp: Self::MAX_HP,
            phase: EnderDragonPhase::Circling,
            active_crystals: 10,
            previously_defeated,
            heal_tick_counter: 0,
        }
    }

    pub fn tick_crystal_heal(&mut self) {
        if self.active_crystals == 0 || self.hp <= 0.0 {
            return;
        }
        self.heal_tick_counter += 1;
        if self.heal_tick_counter >= 10 {
            self.heal_tick_counter = 0;
            self.hp = (self.hp + 1.0).min(Self::MAX_HP);
        }
    }

    pub fn on_crystal_destroyed(&mut self) {
        self.active_crystals = self.active_crystals.saturating_sub(1);
        self.hp = (self.hp - 10.0).max(0.0);
    }

    #[must_use]
    pub const fn defeat_xp(&self) -> u32 {
        if self.previously_defeated {
            Self::RESPAWN_DEFEAT_XP
        } else {
            Self::FIRST_DEFEAT_XP
        }
    }

    #[must_use]
    pub const fn can_respawn_dragon(placed_end_crystals: u8) -> bool {
        placed_end_crystals >= 4
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WitherState {
    pub hp: f32,
    pub invulnerable_ticks: u16,
}

impl WitherState {
    pub const MAX_HP: f32 = 300.0;
    pub const INVULNERABLE_TICKS: u16 = 220;

    #[must_use]
    pub const fn spawn_new() -> Self {
        Self {
            hp: Self::MAX_HP,
            invulnerable_ticks: Self::INVULNERABLE_TICKS,
        }
    }

    #[must_use]
    pub fn is_armored(&self) -> bool {
        self.hp <= Self::MAX_HP * 0.5
    }

    /// Ticks spawn charge-up; returns `true` on the tick the spawn explosion triggers.
    pub fn tick_spawn_charge(&mut self) -> bool {
        if self.invulnerable_ticks > 0 {
            self.invulnerable_ticks -= 1;
            return self.invulnerable_ticks == 0;
        }
        false
    }

    pub fn take_damage(&mut self, amount: f32, is_projectile: bool) -> bool {
        if self.invulnerable_ticks > 0 || (is_projectile && self.is_armored()) {
            return false;
        }
        self.hp = (self.hp - amount).max(0.0);
        true
    }
}

#[must_use]
pub fn is_beacon_base_block(name: &str) -> bool {
    let bare = name.strip_prefix("minecraft:").unwrap_or(name);
    matches!(
        bare,
        "iron_block" | "gold_block" | "emerald_block" | "diamond_block" | "netherite_block"
    )
}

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

#[must_use]
pub fn beacon_effect_duration_ticks(tier: u8) -> u32 {
    (9 + u32::from(tier.min(4)) * 2) * 20
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ender_dragon_crystal_heal_damage_xp_and_respawn() {
        let mut dragon = EnderDragonState::new(false);
        assert_eq!(dragon.defeat_xp(), 12_000);
        dragon.on_crystal_destroyed();
        assert_eq!(dragon.active_crystals, 9);
        assert!((dragon.hp - 190.0).abs() < 1e-6);
        for _ in 0..10 {
            dragon.tick_crystal_heal();
        }
        assert!((dragon.hp - 191.0).abs() < 1e-6);
        assert!(EnderDragonState::can_respawn_dragon(4));
    }

    #[test]
    fn wither_charge_armor_immunity_and_beacon_tiers() {
        let mut wither = WitherState::spawn_new();
        assert!(!wither.take_damage(10.0, false));
        wither.invulnerable_ticks = 1;
        assert!(wither.tick_spawn_charge());
        assert!(wither.take_damage(160.0, false));
        assert!(wither.is_armored());
        assert!(!wither.take_damage(20.0, true));

        assert!(is_beacon_base_block("minecraft:netherite_block"));
        assert!((beacon_range_for_tier(4) - 50.0).abs() < 1e-9);
        assert_eq!(beacon_effect_duration_ticks(4), 340);
    }
}
