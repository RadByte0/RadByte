//! Vanilla player lifecycle: hunger/exhaustion, natural regen/starvation, beds, anchors, and XP orbs.

use crate::world::worldgen::DimensionId;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HungerState {
    pub food: i32,
    pub saturation: f32,
    pub exhaustion: f32,
    pub tick_timer: u32,
}

impl Default for HungerState {
    fn default() -> Self {
        Self {
            food: 20,
            saturation: 5.0,
            exhaustion: 0.0,
            tick_timer: 0,
        }
    }
}

impl HungerState {
    pub fn add_exhaustion(&mut self, amount: f32) {
        self.exhaustion = (self.exhaustion + amount.max(0.0)).min(40.0);
        while self.exhaustion >= 4.0 {
            self.exhaustion -= 4.0;
            if self.saturation > 0.0 {
                self.saturation = (self.saturation - 1.0).max(0.0);
            } else if self.food > 0 {
                self.food -= 1;
            }
        }
    }

    pub fn tick_health_delta(&mut self, hp: f32, difficulty: u8) -> f32 {
        if self.food == 20 && self.saturation > 0.0 && hp < 20.0 {
            self.tick_timer += 1;
            if self.tick_timer >= 10 {
                self.tick_timer = 0;
                self.add_exhaustion(6.0);
                return 1.0;
            }
        } else if self.food >= 18 && hp < 20.0 {
            self.tick_timer += 1;
            if self.tick_timer >= 80 {
                self.tick_timer = 0;
                self.add_exhaustion(6.0);
                return 1.0;
            }
        } else if self.food == 0 {
            self.tick_timer += 1;
            if self.tick_timer >= 80 {
                self.tick_timer = 0;
                let min_hp = match difficulty {
                    1 => 10.0,
                    2 => 1.0,
                    3 => 0.0,
                    _ => return 0.0,
                };
                if hp > min_hp {
                    return -1.0;
                }
            }
        } else {
            self.tick_timer = 0;
        }
        0.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BedUseOutcome {
    SleepAndSetSpawn,
    NoSleepDaytime,
    NotSafeMonstersNearby,
    ExplodePower5,
}

#[must_use]
pub const fn evaluate_bed_use(
    dim: DimensionId,
    is_night_or_thunder: bool,
    monsters_nearby: bool,
) -> BedUseOutcome {
    if !matches!(dim, DimensionId::Overworld) {
        return BedUseOutcome::ExplodePower5;
    }
    if !is_night_or_thunder {
        return BedUseOutcome::NoSleepDaytime;
    }
    if monsters_nearby {
        return BedUseOutcome::NotSafeMonstersNearby;
    }
    BedUseOutcome::SleepAndSetSpawn
}

#[must_use]
pub fn should_skip_night(sleeping: usize, total: usize, pct: u32, sleep_ticks: u32) -> bool {
    if total == 0 || sleep_ticks < 100 {
        return false;
    }
    let needed = (total * (pct.min(100) as usize)).div_ceil(100).max(1);
    sleeping >= needed
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RespawnAnchorState {
    pub charges: u8,
}

impl RespawnAnchorState {
    pub fn charge_glowstone(&mut self) -> bool {
        if self.charges >= 4 {
            return false;
        }
        self.charges += 1;
        true
    }

    pub fn consume_charge(&mut self) -> bool {
        if self.charges == 0 {
            return false;
        }
        self.charges -= 1;
        true
    }

    #[must_use]
    pub const fn explodes_in(dim: DimensionId) -> bool {
        !matches!(dim, DimensionId::Nether)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExperienceOrb {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub value: u32,
}

impl ExperienceOrb {
    pub const ATTRACTION_RADIUS: f64 = 7.25;
}

pub fn apply_xp_with_mending(xp: u32, item_damage: &mut u32) -> u32 {
    if *item_damage == 0 || xp == 0 {
        return xp;
    }
    let max_repair = xp * 2;
    let repaired = (*item_damage).min(max_repair);
    *item_damage -= repaired;
    let xp_used = repaired.div_ceil(2);
    xp.saturating_sub(xp_used)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hunger_exhaustion_regen_and_difficulty_starvation() {
        let mut h = HungerState::default();
        h.add_exhaustion(4.0);
        assert!((h.saturation - 4.0).abs() < 1e-6);

        h.food = 0;
        h.saturation = 0.0;
        h.tick_timer = 79;
        assert!((h.tick_health_delta(10.0, 1) - 0.0).abs() < 1e-6);
        h.tick_timer = 79;
        assert!((h.tick_health_delta(10.0, 2) - (-1.0)).abs() < 1e-6);
    }

    #[test]
    fn beds_respawn_anchors_night_skip_and_xp_mending() {
        assert_eq!(
            evaluate_bed_use(DimensionId::Nether, true, false),
            BedUseOutcome::ExplodePower5
        );
        assert_eq!(
            evaluate_bed_use(DimensionId::Overworld, true, false),
            BedUseOutcome::SleepAndSetSpawn
        );
        assert!(should_skip_night(1, 2, 50, 100));

        let mut anchor = RespawnAnchorState::default();
        assert!(anchor.charge_glowstone());
        assert!(anchor.consume_charge());
        assert!(RespawnAnchorState::explodes_in(DimensionId::Overworld));
        assert!(!RespawnAnchorState::explodes_in(DimensionId::Nether));

        let mut dmg = 6;
        let leftover = apply_xp_with_mending(5, &mut dmg);
        assert_eq!(dmg, 0);
        assert_eq!(leftover, 2);
    }
}
