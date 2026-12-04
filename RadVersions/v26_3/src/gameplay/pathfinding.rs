//! Bounded 3D A* grid pathfinding for mobs (stepping up 1 block and dropping up to 3 blocks).

use rustc_hash::FxHashMap;
use std::cmp::Ordering;
use std::collections::BinaryHeap;

/// Integer block coordinate `(x, y, z)` used by the pathfinder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GridPos {
    /// Block X.
    pub x: i32,
    /// Block Y (feet position).
    pub y: i32,
    /// Block Z.
    pub z: i32,
}

impl GridPos {
    /// Creates a new [`GridPos`].
    #[must_use]
    pub const fn new(x: i32, y: i32, z: i32) -> Self {
        Self { x, y, z }
    }

    #[inline]
    fn manhattan(self, other: Self) -> i32 {
        self.x
            .abs_diff(other.x)
            .saturating_add(self.z.abs_diff(other.z))
            .min(i32::MAX as u32) as i32
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Node {
    pos: GridPos,
    f_score: i32,
    g_score: i32,
}

impl Ord for Node {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .f_score
            .cmp(&self.f_score)
            .then_with(|| self.g_score.cmp(&other.g_score))
    }
}

impl PartialOrd for Node {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Finds a walkable 3D path from `start` to `goal` using bounded A* search.
///
/// `is_solid(x, y, z)` returns `true` for solid blocking terrain and `false` for passable air.
/// `is_water(x, y, z)` returns `true` for fluid blocks that terrestrial mobs should avoid.
/// Mobs require 2 blocks of vertical clearance (`y`, `y + 1`) and solid ground at `y - 1`.
/// Supports stepping up 1 block and dropping down up to 3 blocks.
/// `water_penalty` adds extra cost to water blocks (8.0 for terrestrial mobs to avoid water).
#[must_use]
pub fn find_mob_path<F, W>(
    start: GridPos,
    goal: GridPos,
    max_expansions: usize,
    water_penalty: f32,
    mut is_solid: F,
    mut is_water: W,
) -> Option<Vec<GridPos>>
where
    F: FnMut(i32, i32, i32) -> bool,
    W: FnMut(i32, i32, i32) -> bool,
{
    if start == goal {
        return Some(vec![start]);
    }

    let mut open = BinaryHeap::new();
    let mut came_from: FxHashMap<GridPos, GridPos> = FxHashMap::default();
    let mut g_scores: FxHashMap<GridPos, i32> = FxHashMap::default();

    g_scores.insert(start, 0);
    open.push(Node {
        pos: start,
        f_score: start.manhattan(goal),
        g_score: 0,
    });

    let dirs = [(1, 0), (-1, 0), (0, 1), (0, -1)];
    let mut expansions = 0usize;

    while let Some(current) = open.pop() {
        if current.pos == goal {
            let mut path = vec![goal];
            let mut cur = goal;
            while let Some(&prev) = came_from.get(&cur) {
                path.push(prev);
                cur = prev;
            }
            path.reverse();
            return Some(path);
        }

        expansions += 1;
        if expansions > max_expansions {
            return None;
        }

        if let Some(&best_g) = g_scores.get(&current.pos)
            && current.g_score > best_g
        {
            continue;
        }

        for (dx, dz) in dirs {
            let nx = current.pos.x + dx;
            let nz = current.pos.z + dz;

            // Candidate Y transitions: flat (0), step-up (+1), or drop (-1..-3).
            let mut candidate_y = None;
            let mut penalty = 0.0;
            if !is_solid(nx, current.pos.y, nz)
                && !is_solid(nx, current.pos.y + 1, nz)
                && is_solid(nx, current.pos.y - 1, nz)
            {
                candidate_y = Some(current.pos.y);
                if is_water(nx, current.pos.y, nz) {
                    penalty += water_penalty;
                }
            } else if !is_solid(current.pos.x, current.pos.y + 2, current.pos.z)
                && !is_solid(nx, current.pos.y + 1, nz)
                && !is_solid(nx, current.pos.y + 2, nz)
                && is_solid(nx, current.pos.y, nz)
            {
                candidate_y = Some(current.pos.y + 1);
                if is_water(nx, current.pos.y + 1, nz) {
                    penalty += water_penalty;
                }
            } else if !is_solid(nx, current.pos.y, nz) && !is_solid(nx, current.pos.y + 1, nz) {
                for drop in 1..=3 {
                    let ty = current.pos.y - drop;
                    if is_solid(nx, ty, nz) || is_solid(nx, ty + 1, nz) {
                        break;
                    }
                    if is_solid(nx, ty - 1, nz) {
                        candidate_y = Some(ty);
                        if is_water(nx, ty, nz) {
                            penalty += water_penalty;
                        }
                        break;
                    }
                }
            }

            let Some(ny) = candidate_y else {
                continue;
            };
            let next = GridPos::new(nx, ny, nz);
            let tentative_g = current.g_score + 1 + penalty as i32;
            if tentative_g < *g_scores.get(&next).unwrap_or(&i32::MAX) {
                came_from.insert(next, current.pos);
                g_scores.insert(next, tentative_g);
                open.push(Node {
                    pos: next,
                    f_score: tentative_g + next.manhattan(goal),
                    g_score: tentative_g,
                });
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pathfinder_navigates_around_wall_and_steps_up_ledge() {
        // Flat floor at y=0, wall at x=2, z in -1..=1 (height 2), ledge at x=4..=5 (y=1).
        let is_solid = |x: i32, y: i32, z: i32| -> bool {
            if y < 0 {
                return true;
            }
            if x == 2 && (-1..=1).contains(&z) && (0..=1).contains(&y) {
                return true;
            }
            if x >= 4 && y == 0 {
                return true;
            }
            false
        };

        let is_water = |_x, _y, _z| false;
        let path = find_mob_path(
            GridPos::new(0, 0, 0),
            GridPos::new(5, 1, 0),
            500,
            8.0,
            is_solid,
            is_water,
        )
        .expect("should find path around wall and onto ledge");

        assert_eq!(*path.first().unwrap(), GridPos::new(0, 0, 0));
        assert_eq!(*path.last().unwrap(), GridPos::new(5, 1, 0));
        // Must not step through the wall at x=2, z=0, y=0.
        assert!(!path.contains(&GridPos::new(2, 0, 0)));
    }

    #[test]
    fn falling_path_requires_headroom_at_landing() {
        // The only adjacent column has a two-block drop but a ceiling above
        // its landing square. A two-block-tall mob cannot occupy that square.
        let solid = |x: i32, y: i32, z: i32| {
            if x == 0 && z == 0 {
                return y < 0;
            }
            if x == 1 && z == 0 {
                return y <= -3 || y == -1;
            }
            true
        };
        let is_water = |_x, _y, _z| false;
        assert!(
            find_mob_path(
                GridPos::new(0, 0, 0),
                GridPos::new(1, -2, 0),
                20,
                8.0,
                solid,
                is_water
            )
            .is_none()
        );
    }
}
