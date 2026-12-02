//! Dual-channel `SkyLight` / `BlockLight` (0..=15) BFS propagation, `randomTickSpeed`, and growth.

use std::collections::{HashMap, VecDeque};

pub const DEFAULT_RANDOM_TICK_SPEED: u32 = 3;

/// Propagates `SkyLight` or `BlockLight` (0..=15) via BFS across arbitrary chunk/block bounds.
#[must_use]
pub fn propagate_light_bfs(
    sources: &[((i32, i32, i32), u8)],
    is_sky: bool,
    opacity: impl Fn(i32, i32, i32) -> u8,
) -> HashMap<(i32, i32, i32), u8> {
    let mut levels: HashMap<(i32, i32, i32), u8> = HashMap::new();
    let mut queue: VecDeque<(i32, i32, i32)> = VecDeque::new();

    for &(pos, lvl) in sources {
        let clamped = lvl.min(15);
        if clamped > 0 {
            levels.insert(pos, clamped);
            queue.push_back(pos);
        }
    }

    const DIRS: [(i32, i32, i32); 6] = [
        (1, 0, 0),
        (-1, 0, 0),
        (0, 1, 0),
        (0, -1, 0),
        (0, 0, 1),
        (0, 0, -1),
    ];

    while let Some(pos) = queue.pop_front() {
        let cur = levels.get(&pos).copied().unwrap_or(0);
        if cur <= 1 && !(is_sky && cur == 1) {
            continue;
        }
        for (dx, dy, dz) in DIRS {
            let next = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
            if !(-64..320).contains(&next.1) {
                continue;
            }
            let op = opacity(next.0, next.1, next.2);
            if op >= 15 {
                continue;
            }
            let drop = if is_sky && dy == -1 && op == 0 {
                0
            } else {
                op.max(1)
            };
            let candidate = cur.saturating_sub(drop);
            if candidate > levels.get(&next).copied().unwrap_or(0) {
                levels.insert(next, candidate);
                queue.push_back(next);
            }
        }
    }

    levels
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CropKind {
    Wheat,
    Carrots,
    Potatoes,
    Beetroots,
    NetherWart,
    Cocoa,
}

impl CropKind {
    #[must_use]
    pub const fn max_age(self) -> u8 {
        match self {
            Self::Wheat | Self::Carrots | Self::Potatoes => 7,
            Self::Beetroots | Self::NetherWart => 3,
            Self::Cocoa => 2,
        }
    }
}

/// Advances crop age by 1 when light requirements are satisfied.
#[must_use]
pub const fn step_crop_age(kind: CropKind, age: u8, light_level: u8) -> u8 {
    let max = kind.max_age();
    if age >= max {
        return max;
    }
    if matches!(kind, CropKind::NetherWart) || light_level >= 9 {
        age + 1
    } else {
        age
    }
}

/// Advances sugar cane / bamboo / cactus height up to `max_height`.
#[must_use]
pub const fn step_tall_plant_height(current_height: u8, max_height: u8) -> u8 {
    if current_height < max_height {
        current_height + 1
    } else {
        current_height
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrassTickOutcome {
    Unchanged,
    Spread,
    DecayToDirt,
}

/// Evaluates vanilla grass/mycelium spread vs decay on a random tick.
#[must_use]
pub const fn step_grass_block(light_above: u8, above_opaque: bool) -> GrassTickOutcome {
    if above_opaque && light_above < 4 {
        GrassTickOutcome::DecayToDirt
    } else if light_above >= 9 {
        GrassTickOutcome::Spread
    } else {
        GrassTickOutcome::Unchanged
    }
}

/// Returns `true` when non-persistent leaves are beyond 6 blocks from a log.
#[must_use]
pub const fn should_leaf_decay(distance_to_log: u8, persistent: bool) -> bool {
    !persistent && distance_to_log > 6
}

/// Returns `true` when ice or snow melts from nearby block light.
#[must_use]
pub const fn should_melt_ice_or_snow(block_light: u8) -> bool {
    block_light > 11
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopperStage {
    Unaffected,
    Exposed,
    Weathered,
    Oxidized,
}

impl CopperStage {
    #[must_use]
    pub const fn next_stage(self, waxed: bool) -> Self {
        if waxed {
            return self;
        }
        match self {
            Self::Unaffected => Self::Exposed,
            Self::Exposed => Self::Weathered,
            Self::Weathered | Self::Oxidized => Self::Oxidized,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dual_channel_block_and_sky_light_bfs_propagation() {
        let block_map = propagate_light_bfs(&[((0, 64, 0), 14)], false, |_, _, _| 0);
        assert_eq!(block_map.get(&(0, 64, 0)), Some(&14));
        assert_eq!(block_map.get(&(1, 64, 0)), Some(&13));

        let sky_map = propagate_light_bfs(&[((0, 70, 0), 15)], true, |_, _, _| 0);
        assert_eq!(sky_map.get(&(0, 60, 0)), Some(&15));
        assert_eq!(sky_map.get(&(1, 70, 0)), Some(&14));
    }

    #[test]
    fn crops_tall_plants_grass_leaves_ice_and_copper_random_ticks() {
        assert_eq!(step_crop_age(CropKind::Wheat, 0, 9), 1);
        assert_eq!(step_crop_age(CropKind::Wheat, 0, 4), 0);
        assert_eq!(step_crop_age(CropKind::NetherWart, 0, 0), 1);
        assert_eq!(step_tall_plant_height(1, 3), 2);
        assert_eq!(step_grass_block(2, true), GrassTickOutcome::DecayToDirt);
        assert_eq!(step_grass_block(9, false), GrassTickOutcome::Spread);
        assert!(should_leaf_decay(7, false));
        assert!(!should_leaf_decay(7, true));
        assert!(should_melt_ice_or_snow(12));
        assert_eq!(
            CopperStage::Unaffected.next_stage(false),
            CopperStage::Exposed
        );
        assert_eq!(
            CopperStage::Unaffected.next_stage(true),
            CopperStage::Unaffected
        );
    }
}
