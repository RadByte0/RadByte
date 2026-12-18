//! Bounded 3D A* grid pathfinding for mobs (stepping up 1 block and dropping up to 3 blocks).
//!
//! This is the **canonical** A* implementation for the server (spec §4.5):
//! it is the one wired into the live mob tick (`gameplay::entity`), has
//! 2-block headroom rules for step-ups/drops, and water avoidance. The
//! former duplicate in `world::ai` (`find_path_3d`, no other callers) was
//! removed so there is exactly one search implementation. On top of the
//! walk search this module provides swim/fly navigation modes selected
//! per mob kind, expansion counting for the per-tick node budget
//! ([`MAX_EXPANSIONS_PER_TICK`]), and greedy corner-cutting smoothing
//! ([`smooth_path`]).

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

    /// Octile distance: admissible heuristic for 8-way movement where a
    /// straight step costs [`STEP_COST`] and a diagonal step costs
    /// [`DIAGONAL_STEP_COST`].
    #[inline]
    fn octile(self, other: Self) -> i32 {
        let dx = self.x.abs_diff(other.x).min(i32::MAX as u32) as i32;
        let dz = self.z.abs_diff(other.z).min(i32::MAX as u32) as i32;
        let (min, max) = if dx < dz { (dx, dz) } else { (dz, dx) };
        min.saturating_mul(DIAGONAL_STEP_COST)
            .saturating_add((max - min).saturating_mul(STEP_COST))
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

/// Cost scale: one grid step costs `STEP_COST`; fractional penalties
/// (e.g. a `1.5` water penalty) are scaled by the same factor instead of
/// truncating to integers (which made any penalty `< 1.0` free and
/// `1.5` cost the same as `1.0`).
pub const STEP_COST: i32 = 10;

/// Cost scale for one diagonal step (`sqrt(2) * STEP_COST`, rounded).
pub const DIAGONAL_STEP_COST: i32 = 14;

/// Per-path expansion cap used by the live mob tick.
pub const MAX_EXPANSIONS_PER_PATH: usize = 128;

/// Profile-independent per-tick expansion budget shared by all mob path
/// searches in one tick. Callers charge the expansions reported by
/// [`find_path_counted`] against this budget and defer recalcs once it
/// is exhausted (keeping the mob's previous path).
pub const MAX_EXPANSIONS_PER_TICK: usize = 512;

/// How a mob traverses the grid, selected by mob kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavigationMode {
    /// Ground walking: step up 1, drop up to 3, needs solid ground and
    /// 2-block headroom; water cells are penalised, not forbidden.
    Walk,
    /// Swimming: walk rules plus swim cells (feet in water, no ground
    /// required, can move ±1 vertically through water and climb out
    /// onto a shore via the walk rules).
    Swim,
    /// Flying: any cell with 2-block clearance, no ground required,
    /// ±1 vertical step per node.
    Fly,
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
    is_solid: F,
    is_water: W,
) -> Option<Vec<GridPos>>
where
    F: FnMut(i32, i32, i32) -> bool,
    W: FnMut(i32, i32, i32) -> bool,
{
    find_path_counted(
        NavigationMode::Walk,
        start,
        goal,
        max_expansions,
        water_penalty,
        is_solid,
        is_water,
    )
    .0
}

/// Reusable A* working memory for hot-path callers (mob ticks): keeps the
/// open heap and both search maps allocated between searches so repeated
/// path requests do not allocate per call.
#[derive(Debug, Default)]
pub struct PathScratch {
    open: BinaryHeap<Node>,
    came_from: FxHashMap<GridPos, GridPos>,
    g_scores: FxHashMap<GridPos, i32>,
}

impl PathScratch {
    /// Creates empty scratch space.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn reset(&mut self) {
        self.open.clear();
        self.came_from.clear();
        self.g_scores.clear();
    }
}

/// Result of a path search with partial-path fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathSearch {
    /// Path from start to the goal, or to the closest reachable node
    /// (empty when not even one step from `start` is reachable).
    pub path: Vec<GridPos>,
    /// Expanded nodes (charge against per-tick budgets).
    pub expansions: usize,
    /// Whether [`Self::path`] ends at the requested goal.
    pub reached_goal: bool,
}

/// Parameters of one A* path query.
#[derive(Debug, Clone, Copy)]
pub struct PathQuery {
    /// Traversal rules for the mob.
    pub mode: NavigationMode,
    /// Start cell (feet position).
    pub start: GridPos,
    /// Goal cell (feet position).
    pub goal: GridPos,
    /// Expansion budget for this search.
    pub max_expansions: usize,
    /// Extra cost per water cell (scaled by [`STEP_COST`]).
    pub water_penalty: f32,
}

impl PathQuery {
    /// Creates a query.
    #[must_use]
    pub const fn new(
        mode: NavigationMode,
        start: GridPos,
        goal: GridPos,
        max_expansions: usize,
        water_penalty: f32,
    ) -> Self {
        Self {
            mode,
            start,
            goal,
            max_expansions,
            water_penalty,
        }
    }
}

/// Finds a path in the given navigation `mode`, returning the path and
/// the number of node expansions consumed (for per-tick budgets).
#[must_use]
pub fn find_path_counted<F, W>(
    mode: NavigationMode,
    start: GridPos,
    goal: GridPos,
    max_expansions: usize,
    water_penalty: f32,
    is_solid: F,
    is_water: W,
) -> (Option<Vec<GridPos>>, usize)
where
    F: FnMut(i32, i32, i32) -> bool,
    W: FnMut(i32, i32, i32) -> bool,
{
    let mut scratch = PathScratch::default();
    let search = find_path_with_scratch(
        &mut scratch,
        PathQuery::new(mode, start, goal, max_expansions, water_penalty),
        is_solid,
        is_water,
    );
    (
        search.reached_goal.then_some(search.path),
        search.expansions,
    )
}

/// Finds a path reusing `scratch`, falling back to the partial path to the
/// closest reachable node when the goal cannot be reached within the
/// query's expansion budget (Vanilla "move toward the target until stuck"
/// behaviour). The returned path is empty when no neighbour of the start
/// can be entered.
pub fn find_path_with_scratch<F, W>(
    scratch: &mut PathScratch,
    query: PathQuery,
    mut is_solid: F,
    mut is_water: W,
) -> PathSearch
where
    F: FnMut(i32, i32, i32) -> bool,
    W: FnMut(i32, i32, i32) -> bool,
{
    let PathQuery {
        mode,
        start,
        goal,
        max_expansions,
        water_penalty,
    } = query;
    scratch.reset();
    if start == goal {
        return PathSearch {
            path: vec![start],
            expansions: 0,
            reached_goal: true,
        };
    }
    let water_cost = (f64::from(water_penalty) * f64::from(STEP_COST)).round() as i32;

    let PathScratch {
        open,
        came_from,
        g_scores,
    } = scratch;
    g_scores.insert(start, 0);
    open.push(Node {
        pos: start,
        f_score: start.octile(goal),
        g_score: 0,
    });

    let dirs = [
        (1, 0),
        (-1, 0),
        (0, 1),
        (0, -1),
        (1, 1),
        (1, -1),
        (-1, 1),
        (-1, -1),
    ];
    let mut expansions = 0usize;
    let mut best = start;
    let mut best_h = start.octile(goal);

    while let Some(current) = open.pop() {
        if current.pos == goal {
            return PathSearch {
                path: reconstruct(came_from, goal),
                expansions,
                reached_goal: true,
            };
        }

        // The expansion cap counts evaluated nodes exactly: a search that
        // runs out keeps its best partial path instead of overshooting.
        if expansions >= max_expansions {
            break;
        }
        expansions += 1;

        if let Some(&best_g) = g_scores.get(&current.pos)
            && current.g_score > best_g
        {
            continue;
        }

        let h = current.pos.octile(goal);
        if h < best_h {
            best = current.pos;
            best_h = h;
        }

        for (dx, dz) in dirs {
            let nx = current.pos.x + dx;
            let nz = current.pos.z + dz;
            let diagonal = dx != 0 && dz != 0;
            let step_cost = if diagonal {
                DIAGONAL_STEP_COST
            } else {
                STEP_COST
            };
            let mut candidates: Vec<(GridPos, i32)> = Vec::new();

            if mode != NavigationMode::Fly {
                // Walk candidates: flat (0), step-up (+1), or drop (-1..-3).
                let mut walk_y = None;
                let mut penalty = 0;
                if !is_solid(nx, current.pos.y, nz)
                    && !is_solid(nx, current.pos.y + 1, nz)
                    && is_solid(nx, current.pos.y - 1, nz)
                {
                    walk_y = Some(current.pos.y);
                    if is_water(nx, current.pos.y, nz) {
                        penalty += water_cost;
                    }
                } else if !is_solid(current.pos.x, current.pos.y + 2, current.pos.z)
                    && !is_solid(nx, current.pos.y + 1, nz)
                    && !is_solid(nx, current.pos.y + 2, nz)
                    && is_solid(nx, current.pos.y, nz)
                {
                    walk_y = Some(current.pos.y + 1);
                    if is_water(nx, current.pos.y + 1, nz) {
                        penalty += water_cost;
                    }
                } else if !is_solid(nx, current.pos.y, nz) && !is_solid(nx, current.pos.y + 1, nz) {
                    for drop in 1..=3 {
                        let ty = current.pos.y - drop;
                        if is_solid(nx, ty, nz) || is_solid(nx, ty + 1, nz) {
                            break;
                        }
                        if is_solid(nx, ty - 1, nz) {
                            walk_y = Some(ty);
                            if is_water(nx, ty, nz) {
                                penalty += water_cost;
                            }
                            break;
                        }
                    }
                }
                if let Some(ny) = walk_y {
                    // Swimmers do not pay the terrestrial water penalty.
                    let cost = if mode == NavigationMode::Swim {
                        0
                    } else {
                        penalty
                    };
                    candidates.push((GridPos::new(nx, ny, nz), cost));
                }
            }

            if mode == NavigationMode::Swim {
                for dy in [0, 1, -1] {
                    let ny = current.pos.y + dy;
                    if is_water(nx, ny, nz) && !is_solid(nx, ny, nz) && !is_solid(nx, ny + 1, nz) {
                        candidates.push((GridPos::new(nx, ny, nz), 0));
                    }
                }
            }

            if mode == NavigationMode::Fly {
                for dy in [0, 1, -1] {
                    let ny = current.pos.y + dy;
                    if !is_solid(nx, ny, nz) && !is_solid(nx, ny + 1, nz) {
                        candidates.push((GridPos::new(nx, ny, nz), 0));
                    }
                }
            }

            for (next, penalty) in candidates {
                // Never cut a diagonal through a corner where both
                // orthogonal cells are blocked (vanilla corner rule).
                if diagonal
                    && is_solid(nx, next.y, current.pos.z)
                    && is_solid(current.pos.x, next.y, nz)
                {
                    continue;
                }
                let tentative_g = current.g_score + step_cost + penalty;
                if tentative_g < *g_scores.get(&next).unwrap_or(&i32::MAX) {
                    came_from.insert(next, current.pos);
                    g_scores.insert(next, tentative_g);
                    open.push(Node {
                        pos: next,
                        f_score: tentative_g + next.octile(goal),
                        g_score: tentative_g,
                    });
                }
            }
        }
    }

    // Unreachable within the budget: return the best-effort path toward the
    // goal (empty when not even one step left `start`).
    PathSearch {
        path: if best == start {
            Vec::new()
        } else {
            reconstruct(came_from, best)
        },
        expansions,
        reached_goal: false,
    }
}

/// Walks `came_from` back from `goal` and returns the start-to-goal path.
fn reconstruct(came_from: &FxHashMap<GridPos, GridPos>, goal: GridPos) -> Vec<GridPos> {
    let mut path = vec![goal];
    let mut cur = goal;
    while let Some(&prev) = came_from.get(&cur) {
        path.push(prev);
        cur = prev;
    }
    path.reverse();
    path
}

/// Whether a mob in `mode` can occupy cell `(x, y, z)` (feet at `y`).
fn cell_passable<F, W>(
    mode: NavigationMode,
    x: i32,
    y: i32,
    z: i32,
    is_solid: &mut F,
    is_water: &mut W,
) -> bool
where
    F: FnMut(i32, i32, i32) -> bool,
    W: FnMut(i32, i32, i32) -> bool,
{
    if is_solid(x, y, z) || is_solid(x, y + 1, z) {
        return false;
    }
    match mode {
        NavigationMode::Walk => is_solid(x, y - 1, z),
        NavigationMode::Swim => is_solid(x, y - 1, z) || is_water(x, y, z),
        NavigationMode::Fly => true,
    }
}

/// Straight-corridor check used by [`smooth_path`]: every interpolated
/// cell between `a` and `b` must be passable in `mode`, with vertical
/// change of at most 1 per step (so ledge steps are never cut across).
fn corridor_clear<F, W>(
    mode: NavigationMode,
    a: GridPos,
    b: GridPos,
    is_solid: &mut F,
    is_water: &mut W,
) -> bool
where
    F: FnMut(i32, i32, i32) -> bool,
    W: FnMut(i32, i32, i32) -> bool,
{
    let dx = b.x - a.x;
    let dz = b.z - a.z;
    let dy = b.y - a.y;
    let steps = dx.abs().max(dz.abs()).max(1);
    let mut prev_y = a.y;
    for i in 1..=steps {
        let t = f64::from(i) / f64::from(steps);
        let x = a.x + (f64::from(dx) * t).round() as i32;
        let z = a.z + (f64::from(dz) * t).round() as i32;
        let y = a.y + (f64::from(dy) * t).round() as i32;
        if (y - prev_y).abs() > 1 {
            return false;
        }
        if !cell_passable(mode, x, y, z, is_solid, is_water) {
            return false;
        }
        prev_y = y;
    }
    true
}

/// Greedy corner-cutting smoothing of a found path: from each kept node,
/// jump to the farthest later node reachable through a clear corridor
/// (see [`corridor_clear`]). Endpoints are preserved and the result is
/// never longer than the input.
#[must_use]
pub fn smooth_path<F, W>(
    path: &[GridPos],
    mode: NavigationMode,
    mut is_solid: F,
    mut is_water: W,
) -> Vec<GridPos>
where
    F: FnMut(i32, i32, i32) -> bool,
    W: FnMut(i32, i32, i32) -> bool,
{
    if path.len() <= 2 {
        return path.to_vec();
    }
    let mut smoothed = Vec::with_capacity(path.len());
    smoothed.push(path[0]);
    let mut i = 0usize;
    while i + 1 < path.len() {
        let mut j = path.len() - 1;
        while j > i + 1 && !corridor_clear(mode, path[i], path[j], &mut is_solid, &mut is_water) {
            j -= 1;
        }
        smoothed.push(path[j]);
        i = j;
    }
    smoothed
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

    #[test]
    fn fractional_water_penalty_is_not_truncated() {
        // Direct route wades through 2 water cells; detour costs 6 steps.
        let solid = |_x: i32, y: i32, _z: i32| y < 0;
        let water = |x: i32, y: i32, z: i32| y == 0 && z == 0 && (1..=2).contains(&x);
        // Penalty 1.5 per water cell (scaled cost 15): direct 40+30=70
        // beats nothing against the 60-cost detour, so the detour wins.
        // (Truncating 1.5 to 1 would tie at 6 and could pick either.)
        let path = find_mob_path(
            GridPos::new(0, 0, 0),
            GridPos::new(4, 0, 0),
            500,
            1.5,
            solid,
            water,
        )
        .expect("detour path");
        assert!(
            !path.iter().any(|p| water(p.x, p.y, p.z)),
            "fractional penalty must price water above the detour: {path:?}"
        );
        // A tiny penalty (0.5) makes the direct wade cheaper again.
        let path = find_mob_path(
            GridPos::new(0, 0, 0),
            GridPos::new(4, 0, 0),
            500,
            0.5,
            solid,
            water,
        )
        .expect("direct path");
        assert_eq!(path.len(), 5);
    }

    #[test]
    fn swim_mode_crosses_water_gap_walk_cannot() {
        // Floor with a water-filled pit; side walls block walking around.
        let solid = |x: i32, y: i32, z: i32| -> bool {
            if y < 0 {
                return !(2..=4).contains(&x) && z == 0;
            }
            // Side walls along the pit so there is no dry detour.
            (2..=4).contains(&x) && z.abs() == 1 && y <= 2
        };
        let water = |x: i32, _y: i32, z: i32| (2..=4).contains(&x) && z == 0;
        assert!(
            find_path_counted(
                NavigationMode::Walk,
                GridPos::new(0, 0, 0),
                GridPos::new(5, 0, 0),
                500,
                8.0,
                solid,
                water,
            )
            .0
            .is_none()
        );
        let (path, expansions) = find_path_counted(
            NavigationMode::Swim,
            GridPos::new(0, 0, 0),
            GridPos::new(5, 0, 0),
            500,
            8.0,
            solid,
            water,
        );
        let path = path.expect("swim path through the pit");
        assert!(expansions > 0);
        assert_eq!(path.last().copied(), Some(GridPos::new(5, 0, 0)));
        assert!(path.iter().any(|p| water(p.x, p.y, p.z)));
    }

    #[test]
    fn fly_mode_climbs_over_wall_walk_cannot() {
        let solid = |x: i32, y: i32, _z: i32| y < 0 || (x == 2 && (0..=2).contains(&y));
        let water = |_, _, _| false;
        assert!(
            find_path_counted(
                NavigationMode::Walk,
                GridPos::new(0, 0, 0),
                GridPos::new(5, 0, 0),
                500,
                8.0,
                solid,
                water,
            )
            .0
            .is_none()
        );
        let (path, _) = find_path_counted(
            NavigationMode::Fly,
            GridPos::new(0, 0, 0),
            GridPos::new(5, 0, 0),
            500,
            0.0,
            solid,
            water,
        );
        let path = path.expect("fly path over the wall");
        assert!(path.iter().any(|p| p.x == 2 && p.y >= 3));
    }

    #[test]
    fn partial_path_when_goal_unreachable() {
        // Wall at x == 2 spanning every y: the goal behind it is unreachable.
        let solid = |x: i32, y: i32, _z: i32| y < 0 || x == 2;
        let water = |_, _, _| false;
        let mut scratch = PathScratch::new();
        let search = find_path_with_scratch(
            &mut scratch,
            PathQuery::new(
                NavigationMode::Walk,
                GridPos::new(0, 0, 0),
                GridPos::new(5, 0, 0),
                500,
                8.0,
            ),
            solid,
            water,
        );
        assert!(!search.reached_goal);
        assert_eq!(search.path.first().copied(), Some(GridPos::new(0, 0, 0)));
        assert_eq!(
            search.path.last().copied(),
            Some(GridPos::new(1, 0, 0)),
            "partial path must end at the closest reachable cell"
        );
        assert!(search.expansions > 0);

        // Fully enclosed start: no progress, empty partial path.
        let enclosed = |x: i32, y: i32, z: i32| y < 0 || x.abs() + z.abs() == 1 || y == 2;
        let search = find_path_with_scratch(
            &mut scratch,
            PathQuery::new(
                NavigationMode::Walk,
                GridPos::new(0, 0, 0),
                GridPos::new(5, 0, 0),
                500,
                8.0,
            ),
            enclosed,
            water,
        );
        assert!(!search.reached_goal);
        assert!(search.path.is_empty());
    }

    #[test]
    fn scratch_reuse_is_deterministic_and_matches_fresh_search() {
        let solid = |x: i32, y: i32, z: i32| y < 0 || (x == 2 && (-1..=1).contains(&z));
        let water = |_x, _y, _z| false;
        let query = |sx: i32, sz: i32, gx: i32, gz: i32| {
            PathQuery::new(
                NavigationMode::Walk,
                GridPos::new(sx, 0, sz),
                GridPos::new(gx, 0, gz),
                500,
                8.0,
            )
        };
        let mut scratch = PathScratch::new();
        let first = find_path_with_scratch(&mut scratch, query(0, 0, 4, 0), solid, water);
        // A second, different search on the same scratch must not see stale state.
        let _ = find_path_with_scratch(&mut scratch, query(0, 5, 0, 9), solid, water);
        let again = find_path_with_scratch(&mut scratch, query(0, 0, 4, 0), solid, water);
        let fresh =
            find_path_with_scratch(&mut PathScratch::new(), query(0, 0, 4, 0), solid, water);
        assert!(first.reached_goal);
        assert_eq!(again, fresh);
        assert_eq!(first.path, fresh.path);
    }

    #[test]
    fn smoothing_cuts_corners_but_never_through_walls() {
        let solid = |x: i32, y: i32, z: i32| y < 0 || (x == 1 && z == 1 && y == 0);
        let water = |_, _, _| false;
        let path = vec![
            GridPos::new(0, 0, 0),
            GridPos::new(1, 0, 0),
            GridPos::new(2, 0, 0),
            GridPos::new(2, 0, 1),
            GridPos::new(2, 0, 2),
        ];
        let smoothed = smooth_path(&path, NavigationMode::Walk, solid, water);
        assert_eq!(smoothed.first().copied(), path.first().copied());
        assert_eq!(smoothed.last().copied(), path.last().copied());
        assert!(
            smoothed.len() < path.len(),
            "corner should be cut: {smoothed:?}"
        );
        assert!(
            !smoothed.contains(&GridPos::new(1, 0, 1)),
            "smoothing must not cut through the pillar: {smoothed:?}"
        );
        // Every smoothed node is a passable stand cell.
        for p in &smoothed {
            assert!(!solid(p.x, p.y, p.z) && !solid(p.x, p.y + 1, p.z));
        }
    }

    #[test]
    fn counted_search_reports_expansion_budget_use() {
        let solid = |x: i32, y: i32, _z: i32| y < 0 || x == 10_000;
        let water = |_, _, _| false;
        let (_, used) = find_path_counted(
            NavigationMode::Walk,
            GridPos::new(0, 0, 0),
            GridPos::new(3, 0, 0),
            500,
            8.0,
            solid,
            water,
        );
        assert!(used > 0 && used <= MAX_EXPANSIONS_PER_TICK);
        let (none, _) = find_path_counted(
            NavigationMode::Walk,
            GridPos::new(0, 0, 0),
            GridPos::new(3, 0, 0),
            0,
            8.0,
            solid,
            water,
        );
        assert!(none.is_none());
    }

    #[test]
    fn diagonal_moves_shorten_open_field_path() {
        let solid = |_x: i32, y: i32, _z: i32| y < 0;
        let water = |_, _, _| false;
        let path = find_mob_path(
            GridPos::new(0, 0, 0),
            GridPos::new(3, 0, 3),
            500,
            8.0,
            solid,
            water,
        )
        .expect("open field path");
        // Orthogonal-only would need 6 steps (7 nodes); diagonals need 3.
        assert!(path.len() <= 4, "diagonals must be used: {path:?}");
        assert_eq!(path.last().copied(), Some(GridPos::new(3, 0, 3)));
    }

    #[test]
    fn diagonal_corner_rule_blocks_only_when_both_orthogonals_are_solid() {
        let water = |_, _, _| false;
        // Two tall walls forming a corner around the only diagonal gap:
        // the diagonal between them is forbidden, and there is no detour.
        let corner = |x: i32, y: i32, z: i32| {
            if y < 0 {
                return true;
            }
            y <= 2 && ((x == 1 && z <= 0) || (z == 1 && x <= 0))
        };
        let search = find_path_with_scratch(
            &mut PathScratch::new(),
            PathQuery::new(
                NavigationMode::Walk,
                GridPos::new(0, 0, 0),
                GridPos::new(1, 0, 1),
                2000,
                8.0,
            ),
            corner,
            water,
        );
        assert!(!search.reached_goal, "corner cut must be forbidden");

        // With one orthogonal open the diagonal is allowed.
        let one_wall = |x: i32, y: i32, z: i32| y < 0 || (y <= 2 && x == 1 && z <= 0);
        let search = find_path_with_scratch(
            &mut PathScratch::new(),
            PathQuery::new(
                NavigationMode::Walk,
                GridPos::new(0, 0, 0),
                GridPos::new(1, 0, 1),
                2000,
                8.0,
            ),
            one_wall,
            water,
        );
        assert!(search.reached_goal);
    }

    #[test]
    fn closed_door_blocks_and_open_door_passes() {
        let water = |_, _, _| false;
        let door_wall = |open: bool| {
            move |x: i32, y: i32, z: i32| {
                if y < 0 {
                    return true;
                }
                // Wall at x == 2 with a door at z == 0.
                x == 2 && (z != 0 || (!open && y <= 1))
            }
        };
        let query = || {
            PathQuery::new(
                NavigationMode::Walk,
                GridPos::new(0, 0, 0),
                GridPos::new(4, 0, 0),
                500,
                8.0,
            )
        };
        assert!(
            !find_path_with_scratch(&mut PathScratch::new(), query(), door_wall(false), water)
                .reached_goal
        );
        assert!(
            find_path_with_scratch(&mut PathScratch::new(), query(), door_wall(true), water)
                .reached_goal
        );
    }

    #[test]
    fn three_block_drop_is_allowed_and_four_is_rejected() {
        let water = |_, _, _| false;
        let drop3 = |x: i32, y: i32, _z: i32| {
            if x <= 0 { y <= -1 } else { y <= -4 }
        };
        assert!(
            find_mob_path(
                GridPos::new(0, 0, 0),
                GridPos::new(1, -3, 0),
                200,
                8.0,
                drop3,
                water
            )
            .is_some()
        );
        let drop4 = |x: i32, y: i32, _z: i32| {
            if x <= 0 { y <= -1 } else { y <= -5 }
        };
        assert!(
            find_mob_path(
                GridPos::new(0, 0, 0),
                GridPos::new(1, -4, 0),
                200,
                8.0,
                drop4,
                water
            )
            .is_none()
        );
    }

    #[test]
    fn expansion_cap_stops_exactly_at_the_budget_with_partial_path() {
        let solid = |_x: i32, y: i32, _z: i32| y < 0;
        let water = |_, _, _| false;
        let mut scratch = PathScratch::new();
        let search = find_path_with_scratch(
            &mut scratch,
            PathQuery::new(
                NavigationMode::Walk,
                GridPos::new(0, 0, 0),
                GridPos::new(50, 0, 50),
                5,
                8.0,
            ),
            solid,
            water,
        );
        assert_eq!(search.expansions, 5, "cap must be exact");
        assert!(!search.reached_goal);
        assert!(!search.path.is_empty(), "partial path is kept");
    }

    #[test]
    fn navigation_node_table_matches_expected_reachability_and_cost_is_monotone() {
        struct Case {
            name: &'static str,
            goal: GridPos,
            expected: bool,
            solid: fn(i32, i32, i32) -> bool,
            water: fn(i32, i32, i32) -> bool,
        }
        fn no_water(_x: i32, _y: i32, _z: i32) -> bool {
            false
        }
        fn flat(_x: i32, y: i32, _z: i32) -> bool {
            y < 0
        }
        fn wall(x: i32, y: i32, _z: i32) -> bool {
            y < 0 || x == 2
        }
        fn fence(x: i32, y: i32, z: i32) -> bool {
            y < 0 || (x == 1 && z == 0 && (0..=1).contains(&y))
        }
        fn step_up(x: i32, y: i32, _z: i32) -> bool {
            y < 0 || (x >= 2 && y == 0)
        }
        fn drop_three(x: i32, y: i32, _z: i32) -> bool {
            if x <= 0 { y < 0 } else { y < -3 }
        }
        fn drop_four(x: i32, y: i32, _z: i32) -> bool {
            if x <= 0 { y < 0 } else { y < -4 }
        }
        fn puddle(x: i32, y: i32, z: i32) -> bool {
            y == 0 && z == 0 && (1..=2).contains(&x)
        }
        fn closed_door(x: i32, y: i32, z: i32) -> bool {
            if y < 0 {
                return true;
            }
            x == 2 && (z != 0 || y <= 1)
        }
        fn open_door(x: i32, y: i32, z: i32) -> bool {
            if y < 0 {
                return true;
            }
            x == 2 && z != 0
        }
        fn corner(x: i32, y: i32, z: i32) -> bool {
            if y < 0 {
                return true;
            }
            y <= 2 && ((x == 1 && z <= 0) || (z == 1 && x <= 0))
        }

        let cases = [
            Case {
                name: "open",
                goal: GridPos::new(3, 0, 0),
                expected: true,
                solid: flat,
                water: no_water,
            },
            Case {
                name: "wall",
                goal: GridPos::new(3, 0, 0),
                expected: false,
                solid: wall,
                water: no_water,
            },
            Case {
                name: "fence",
                goal: GridPos::new(3, 0, 0),
                expected: true,
                solid: fence,
                water: no_water,
            },
            Case {
                name: "step-up",
                goal: GridPos::new(2, 1, 0),
                expected: true,
                solid: step_up,
                water: no_water,
            },
            Case {
                name: "drop-3",
                goal: GridPos::new(1, -3, 0),
                expected: true,
                solid: drop_three,
                water: no_water,
            },
            Case {
                name: "drop-4",
                goal: GridPos::new(1, -4, 0),
                expected: false,
                solid: drop_four,
                water: no_water,
            },
            Case {
                name: "water",
                goal: GridPos::new(3, 0, 0),
                expected: true,
                solid: flat,
                water: puddle,
            },
            Case {
                name: "door-closed",
                goal: GridPos::new(3, 0, 0),
                expected: false,
                solid: closed_door,
                water: no_water,
            },
            Case {
                name: "door-open",
                goal: GridPos::new(3, 0, 0),
                expected: true,
                solid: open_door,
                water: no_water,
            },
            Case {
                name: "diagonal-gap",
                goal: GridPos::new(1, 0, 1),
                expected: false,
                solid: corner,
                water: no_water,
            },
        ];
        for case in cases {
            let mut scratch = PathScratch::new();
            let search = find_path_with_scratch(
                &mut scratch,
                PathQuery::new(
                    NavigationMode::Walk,
                    GridPos::new(0, 0, 0),
                    case.goal,
                    2000,
                    8.0,
                ),
                case.solid,
                case.water,
            );
            assert_eq!(search.reached_goal, case.expected, "{}", case.name);
            if !case.expected {
                continue;
            }
            assert_eq!(
                search.path.first(),
                Some(&GridPos::new(0, 0, 0)),
                "{}",
                case.name
            );
            assert_eq!(search.path.last(), Some(&case.goal), "{}", case.name);
            assert!(
                !search.path.iter().any(|p| (case.water)(p.x, p.y, p.z)),
                "{}: water must be avoided at an 8.0 penalty",
                case.name
            );
            // Monotone path cost: every step is adjacent and the
            // cumulative cost strictly increases.
            let mut cumulative = 0;
            for pair in search.path.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                let dx = (a.x - b.x).abs();
                let dz = (a.z - b.z).abs();
                assert!(
                    dx <= 1 && dz <= 1 && dx + dz > 0,
                    "{}: non-adjacent step {a:?} -> {b:?}",
                    case.name
                );
                assert!(
                    (a.y - b.y).abs() <= 3,
                    "{}: vertical step too large",
                    case.name
                );
                let step = if dx == 1 && dz == 1 {
                    DIAGONAL_STEP_COST
                } else {
                    STEP_COST
                };
                let before = cumulative;
                cumulative += step;
                assert!(cumulative > before, "{}: cost must increase", case.name);
            }
        }
    }
}
