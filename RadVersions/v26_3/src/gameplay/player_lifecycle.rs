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
    /// Just woke / skipped night: cannot sleep again yet (cooldown).
    TooTired,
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

/// `true` when `day_time` is in the bed-usable night window
/// (12,500..23,500 of the 24,000-tick day) or a thunderstorm is active.
#[must_use]
pub fn is_night_or_thunder(day_time: i64, thundering: bool) -> bool {
    if thundering {
        return true;
    }
    let t = day_time.rem_euclid(24_000);
    (12_500..23_500).contains(&t)
}

/// `true` if any hostile mob `(x, y, z, hostile)` is within `radius`
/// blocks (3D) of the bed position — vanilla prevents sleeping then.
#[must_use]
pub fn monsters_nearby(bed: (f64, f64, f64), mobs: &[(f64, f64, f64, bool)], radius: f64) -> bool {
    if radius <= 0.0 {
        return false;
    }
    let r2 = radius * radius;
    mobs.iter().any(|&(x, y, z, hostile)| {
        hostile && (x - bed.0).powi(2) + (y - bed.1).powi(2) + (z - bed.2).powi(2) <= r2
    })
}

/// Next daybreak (`0` of the following day) strictly after `day_time`.
#[must_use]
pub const fn daybreak_after(day_time: i64) -> i64 {
    (day_time.div_euclid(24_000) + 1) * 24_000
}

/// Per-player sleep state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SleepState {
    /// Currently sleeping in a bed.
    pub sleeping: bool,
    /// Ticks spent asleep in the current sleep.
    pub sleep_ticks: u32,
    /// Remaining tiredness cooldown before sleeping again.
    pub cooldown_ticks: u32,
}

/// Outcome of one [`SleepManager::tick_all`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SleepTickOutcome {
    /// Enough players slept: night skipped to `daybreak_after(day_time)`.
    SkipNight {
        /// New `day_time` the caller must install.
        day_time: i64,
    },
    /// No skip this tick.
    None,
}

/// Tracks sleeping players server-side (deterministic tick counts only).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SleepManager {
    states: std::collections::BTreeMap<uuid::Uuid, SleepState>,
}

impl SleepManager {
    /// Cooldown applied after waking (tiredness), in ticks.
    pub const WAKE_COOLDOWN_TICKS: u32 = 20;
    /// Ticks a player must sleep before a night skip can trigger.
    pub const MIN_SLEEP_TICKS: u32 = 100;

    /// Attempts to put `uuid` to sleep in a bed at `bed`.
    /// On [`BedUseOutcome::SleepAndSetSpawn`] the caller must persist
    /// `bed` as the player's respawn point.
    pub fn try_sleep(
        &mut self,
        uuid: uuid::Uuid,
        dim: DimensionId,
        night_or_thunder: bool,
        monsters: bool,
        _bed: (f64, f64, f64),
    ) -> BedUseOutcome {
        let state = self.states.entry(uuid).or_default();
        if state.cooldown_ticks > 0 {
            return BedUseOutcome::TooTired;
        }
        let outcome = evaluate_bed_use(dim, night_or_thunder, monsters);
        if outcome == BedUseOutcome::SleepAndSetSpawn {
            state.sleeping = true;
            state.sleep_ticks = 0;
        }
        outcome
    }

    /// Wakes one player with a tiredness cooldown; `true` if they were asleep.
    pub fn wake(&mut self, uuid: uuid::Uuid) -> bool {
        match self.states.get_mut(&uuid) {
            Some(s) if s.sleeping => {
                s.sleeping = false;
                s.sleep_ticks = 0;
                s.cooldown_ticks = Self::WAKE_COOLDOWN_TICKS;
                true
            }
            _ => false,
        }
    }

    /// Wakes a damaged player (sleep is interrupted by damage).
    pub fn on_player_damaged(&mut self, uuid: uuid::Uuid) -> bool {
        self.wake(uuid)
    }

    /// Removes a disconnected player's sleep state.
    pub fn remove(&mut self, uuid: uuid::Uuid) {
        self.states.remove(&uuid);
    }

    /// `true` if `uuid` is currently sleeping.
    #[must_use]
    pub fn is_sleeping(&self, uuid: uuid::Uuid) -> bool {
        self.states.get(&uuid).is_some_and(|s| s.sleeping)
    }

    /// Number of currently sleeping players.
    #[must_use]
    pub fn sleeping_count(&self) -> usize {
        self.states.values().filter(|s| s.sleeping).count()
    }

    /// Advances every tracked player one tick. When the sleeping
    /// percentage ([`should_skip_night`], gated on the *minimum* sleep
    /// duration among sleepers) is met, everyone is woken with a
    /// cooldown and [`SleepTickOutcome::SkipNight`] is returned.
    ///
    /// `total_overworld` = online Overworld players (the percentage base).
    pub fn tick_all(
        &mut self,
        total_overworld: usize,
        sleeping_percentage: u32,
        day_time: i64,
    ) -> SleepTickOutcome {
        for s in self.states.values_mut() {
            if s.cooldown_ticks > 0 {
                s.cooldown_ticks -= 1;
            }
            if s.sleeping {
                s.sleep_ticks = s.sleep_ticks.saturating_add(1);
            }
        }
        let sleeping = self.sleeping_count();
        if sleeping == 0 || total_overworld == 0 {
            return SleepTickOutcome::None;
        }
        let min_sleep_ticks = self
            .states
            .values()
            .filter(|s| s.sleeping)
            .map(|s| s.sleep_ticks)
            .min()
            .unwrap_or(0);
        if !should_skip_night(
            sleeping,
            total_overworld,
            sleeping_percentage,
            min_sleep_ticks,
        ) {
            return SleepTickOutcome::None;
        }
        // Wake everyone (sleepers get the tiredness cooldown).
        let sleepers: Vec<uuid::Uuid> = self
            .states
            .iter()
            .filter(|(_, s)| s.sleeping)
            .map(|(id, _)| *id)
            .collect();
        for id in sleepers {
            self.wake(id);
        }
        SleepTickOutcome::SkipNight {
            day_time: daybreak_after(day_time),
        }
    }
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
