//! Core survival physics helpers: AABB collision, fall damage, and mob spawn caps.

/// Default natural mob cap per world.
pub const DEFAULT_MAX_MOBS: usize = 70;

/// Axis-aligned bounding box for entity/block collision.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aabb {
    /// Minimum corner `[x, y, z]`.
    pub min: [f64; 3],
    /// Maximum corner `[x, y, z]`.
    pub max: [f64; 3],
}

impl Aabb {
    /// Returns `true` if `self` overlaps `other` on all 3 axes.
    #[must_use]
    pub fn intersects(&self, other: &Self) -> bool {
        self.min[0] < other.max[0]
            && self.max[0] > other.min[0]
            && self.min[1] < other.max[1]
            && self.max[1] > other.min[1]
            && self.min[2] < other.max[2]
            && self.max[2] > other.min[2]
    }
}

/// Computes vanilla fall damage (`(fall_distance - 3.0).max(0.0)`).
#[must_use]
pub fn compute_fall_damage(fall_distance: f32) -> f32 {
    (fall_distance - 3.0).max(0.0)
}

/// Returns `true` if a mob may naturally spawn given `current_mobs`, `max_mobs`, and `light_level`.
#[must_use]
pub const fn can_spawn_mob(
    current_mobs: usize,
    max_mobs: usize,
    light_level: u8,
    hostile: bool,
) -> bool {
    if current_mobs >= max_mobs {
        return false;
    }
    if hostile {
        light_level == 0
    } else {
        light_level >= 9
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aabb_collision_and_fall_damage_work() {
        let player = Aabb {
            min: [0.0, 64.0, 0.0],
            max: [0.6, 65.8, 0.6],
        };
        let block = Aabb {
            min: [0.5, 64.0, 0.5],
            max: [1.5, 65.0, 1.5],
        };
        assert!(player.intersects(&block));
        assert_eq!(compute_fall_damage(3.0), 0.0);
        assert_eq!(compute_fall_damage(7.5), 4.5);
    }

    #[test]
    fn mob_spawn_cap_enforces_max_mobs_and_light_level() {
        assert!(can_spawn_mob(69, DEFAULT_MAX_MOBS, 0, true));
        assert!(!can_spawn_mob(70, DEFAULT_MAX_MOBS, 0, true));
        assert!(!can_spawn_mob(10, DEFAULT_MAX_MOBS, 7, true));
        assert!(can_spawn_mob(10, DEFAULT_MAX_MOBS, 9, false));
    }
}
