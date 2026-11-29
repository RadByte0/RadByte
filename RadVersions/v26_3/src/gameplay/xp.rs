//! Vanilla-compatible player experience (XP) curve, levels, and cost helpers.

use rad_core::packet::play::SetExperience;
use rad_core::types::VarInt;

/// Returns the XP points required to advance from `level` to `level + 1` in Minecraft Java Edition.
#[must_use]
pub const fn xp_for_next_level(level: i32) -> i32 {
    if level < 0 {
        return 7;
    }
    if level <= 15 {
        2 * level + 7
    } else if level <= 30 {
        5 * level - 38
    } else {
        9 * level - 158
    }
}

/// Returns total cumulative XP required to reach `level` from level `0`.
#[must_use]
pub fn total_xp_for_level(level: i32) -> i32 {
    if level <= 0 {
        return 0;
    }
    let mut sum = 0_i32;
    for lvl in 0..level {
        sum = sum.saturating_add(xp_for_next_level(lvl));
    }
    sum
}

/// Tracks a player's experience level, bar progress (`0.0..1.0`), and total points.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PlayerXpState {
    /// Current XP level (`>= 0`).
    pub level: i32,
    /// Progress toward the next level (`0.0..1.0`).
    pub progress: f32,
    /// Total accumulated XP points (`>= 0`).
    pub total_xp: i32,
}

impl PlayerXpState {
    /// Constructs a normalized [`PlayerXpState`] from persisted fields.
    #[must_use]
    pub fn from_parts(level: i32, progress: f32, total_xp: i32) -> Self {
        let lvl = level.max(0);
        let prog = if progress.is_finite() {
            progress.clamp(0.0, 0.999_999)
        } else {
            0.0
        };
        let total = total_xp.max(0);
        Self {
            level: lvl,
            progress: prog,
            total_xp: total,
        }
    }

    /// Adds `points` (may be negative) to the player's experience, updating `level` and `progress`.
    pub fn add_points(&mut self, points: i32) {
        let new_total = self.total_xp.saturating_add(points).max(0);
        self.set_total_xp(new_total);
    }

    /// Recomputes `level` and `progress` from a total XP point count.
    pub fn set_total_xp(&mut self, total: i32) {
        let mut remaining = total.max(0);
        self.total_xp = remaining;
        let mut lvl = 0_i32;
        loop {
            let need = xp_for_next_level(lvl);
            if remaining < need {
                self.level = lvl;
                self.progress = (remaining as f32 / need as f32).clamp(0.0, 0.999_999);
                return;
            }
            remaining -= need;
            lvl = lvl.saturating_add(1);
        }
    }

    /// Adds `levels` (may be negative, clamped at `0`) while preserving fractional `progress`.
    pub fn add_levels(&mut self, levels: i32) {
        self.level = self.level.saturating_add(levels).max(0);
        let base = total_xp_for_level(self.level);
        let extra = (self.progress * xp_for_next_level(self.level) as f32).round() as i32;
        self.total_xp = base.saturating_add(extra.max(0));
    }

    /// Consumes `cost` levels if the player has at least `cost` levels.
    pub fn consume_levels(&mut self, cost: i32) -> bool {
        if cost <= 0 {
            return true;
        }
        if self.level < cost {
            return false;
        }
        self.add_levels(-cost);
        true
    }

    /// Converts this state into a clientbound [`SetExperience`] packet.
    #[must_use]
    pub fn as_packet(&self) -> SetExperience {
        SetExperience {
            experience_bar: self.progress.clamp(0.0, 1.0),
            level: VarInt(self.level.max(0)),
            total_experience: VarInt(self.total_xp.max(0)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vanilla_xp_curve_and_level_ups_match_thresholds() {
        assert_eq!(xp_for_next_level(0), 7);
        assert_eq!(xp_for_next_level(15), 37);
        assert_eq!(xp_for_next_level(16), 42);
        assert_eq!(xp_for_next_level(30), 112);
        assert_eq!(xp_for_next_level(31), 121);

        let mut xp = PlayerXpState::default();
        xp.add_points(7);
        assert_eq!(xp.level, 1);
        assert!(xp.progress.abs() < 1e-6);

        // Level 16 requires 352 total XP in vanilla.
        xp.set_total_xp(352);
        assert_eq!(xp.level, 16);
        assert!(xp.progress.abs() < 1e-6);

        // Level 30 requires 1395 total XP in vanilla.
        xp.set_total_xp(1395);
        assert_eq!(xp.level, 30);
        assert!(xp.progress.abs() < 1e-6);
    }

    #[test]
    fn consume_levels_and_negative_clamping_work() {
        let mut xp = PlayerXpState::default();
        xp.add_levels(5);
        assert_eq!(xp.level, 5);
        assert!(!xp.consume_levels(6));
        assert_eq!(xp.level, 5);
        assert!(xp.consume_levels(3));
        assert_eq!(xp.level, 2);

        xp.add_points(-10_000);
        assert_eq!(xp.level, 0);
        assert_eq!(xp.total_xp, 0);
        assert!(xp.progress.abs() < 1e-6);
    }

    #[test]
    fn xp_orb_collection_awards_xp_and_removes_nearby_orbs() {
        let mut orbs = vec![
            XpOrb {
                entity_id: 1,
                dimension: crate::world::worldgen::DimensionId::Overworld,
                x: 0.5,
                y: 64.0,
                z: 0.5,
                xp_value: 7,
            },
            XpOrb {
                entity_id: 2,
                dimension: crate::world::worldgen::DimensionId::Nether,
                x: 0.5,
                y: 64.0,
                z: 0.5,
                xp_value: 10,
            },
        ];
        let mut xp = PlayerXpState::default();
        let collected = collect_nearby_xp_orbs(
            &mut orbs,
            crate::world::worldgen::DimensionId::Overworld,
            0.0,
            64.0,
            0.0,
            &mut xp,
        );
        assert_eq!(collected, vec![1]);
        assert_eq!(orbs.len(), 1);
        assert_eq!(xp.level, 1);
        assert_eq!(xp.total_xp, 7);
    }
}

/// World XP orb entity awaiting player pickup.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct XpOrb {
    /// Server-assigned entity ID.
    pub entity_id: i32,
    /// Dimension containing the orb.
    pub dimension: crate::world::worldgen::DimensionId,
    /// X coordinate.
    pub x: f64,
    /// Y coordinate.
    pub y: f64,
    /// Z coordinate.
    pub z: f64,
    /// Experience points granted on pickup.
    pub xp_value: i32,
}

/// Collects all [`XpOrb`]s within `2.0` blocks of `(px, py, pz)` in `dim`, returning collected entity IDs.
pub fn collect_nearby_xp_orbs(
    orbs: &mut Vec<XpOrb>,
    dim: crate::world::worldgen::DimensionId,
    px: f64,
    py: f64,
    pz: f64,
    xp: &mut PlayerXpState,
) -> Vec<i32> {
    let mut collected = Vec::new();
    orbs.retain(|orb| {
        if orb.dimension != dim {
            return true;
        }
        let dx = orb.x - px;
        let dy = orb.y - py;
        let dz = orb.z - pz;
        if dx * dx + dy * dy + dz * dz <= 4.0 {
            xp.add_points(orb.xp_value.max(0));
            collected.push(orb.entity_id);
            false
        } else {
            true
        }
    });
    collected
}
