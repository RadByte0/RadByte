//! Vanilla redstone comparators, piston limits, hopper cooldowns, and `PrimedTnt`.

pub const PISTON_PUSH_LIMIT: usize = 12;
pub const HOPPER_COOLDOWN_TICKS: u8 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComparatorMode {
    Compare,
    Subtract,
}

#[must_use]
pub const fn evaluate_comparator(back: u8, side_max: u8, mode: ComparatorMode) -> u8 {
    match mode {
        ComparatorMode::Compare => {
            if back >= side_max {
                back
            } else {
                0
            }
        }
        ComparatorMode::Subtract => back.saturating_sub(side_max),
    }
}

#[must_use]
pub fn container_comparator_signal(filled_fraction: f32, has_any_item: bool) -> u8 {
    if !has_any_item {
        return 0;
    }
    let scaled = (filled_fraction.clamp(0.0, 1.0) * 14.0).floor() as u8;
    scaled.saturating_add(1).min(15)
}

#[must_use]
pub const fn can_piston_push(block_count: usize, contains_immovable: bool) -> bool {
    !contains_immovable && block_count <= PISTON_PUSH_LIMIT
}

#[must_use]
pub const fn repeater_delay_ticks(setting: u8) -> u8 {
    match setting {
        1..=4 => setting,
        _ => 1,
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HopperState {
    pub cooldown_ticks: u8,
}

impl HopperState {
    /// Advances hopper cooldown by 1 tick; returns `true` when ready to transfer and resets cooldown.
    pub fn tick_transfer(&mut self) -> bool {
        if self.cooldown_ticks > 0 {
            self.cooldown_ticks -= 1;
            return false;
        }
        self.cooldown_ticks = HOPPER_COOLDOWN_TICKS;
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PrimedTnt {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub vy: f64,
    pub fuse_ticks: u8,
}

impl PrimedTnt {
    pub const DEFAULT_FUSE_TICKS: u8 = 80;

    /// Advances TNT physics & fuse by 1 tick; returns `true` on detonation.
    pub fn step_tick(&mut self) -> bool {
        self.vy = (self.vy - 0.04) * 0.98;
        self.y += self.vy;
        if self.fuse_ticks == 0 {
            return true;
        }
        self.fuse_ticks -= 1;
        self.fuse_ticks == 0
    }
}

#[must_use]
pub fn explosion_damage(dist: f64, power: f64) -> f32 {
    let double_power = power * 2.0;
    if dist >= double_power || double_power <= 0.0 {
        return 0.0;
    }
    let impact = (1.0 - dist / double_power).max(0.0);
    ((impact * impact + impact) * 7.0 * power + 1.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comparator_compare_subtract_and_container_signal() {
        assert_eq!(evaluate_comparator(10, 5, ComparatorMode::Compare), 10);
        assert_eq!(evaluate_comparator(4, 5, ComparatorMode::Compare), 0);
        assert_eq!(evaluate_comparator(10, 4, ComparatorMode::Subtract), 6);
        assert_eq!(container_comparator_signal(0.0, false), 0);
        assert_eq!(container_comparator_signal(0.01, true), 1);
        assert_eq!(container_comparator_signal(1.0, true), 15);
    }

    #[test]
    fn piston_push_limit_hopper_cooldown_and_primed_tnt() {
        assert!(can_piston_push(12, false));
        assert!(!can_piston_push(13, false));
        assert!(!can_piston_push(1, true));
        assert_eq!(repeater_delay_ticks(4), 4);

        let mut hopper = HopperState::default();
        assert!(hopper.tick_transfer());
        assert_eq!(hopper.cooldown_ticks, 8);
        assert!(!hopper.tick_transfer());

        let mut tnt = PrimedTnt {
            x: 0.5,
            y: 64.0,
            z: 0.5,
            vy: 0.0,
            fuse_ticks: 2,
        };
        assert!(!tnt.step_tick());
        assert!(tnt.step_tick());
        assert!(explosion_damage(0.0, 4.0) > 50.0);
        assert_eq!(explosion_damage(10.0, 4.0), 0.0);
    }
}
