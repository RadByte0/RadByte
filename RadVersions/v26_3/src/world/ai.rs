//! Vanilla-style 20 TPS mob AI goal selector, Creeper fuse, and 3D grid pathfinding.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiGoal {
    Float,
    Panic,
    CreeperSwell,
    LeapAtTarget,
    MeleeAttack,
    RangedBowAttack,
    Tempt,
    WaterAvoidingRandomStroll,
    LookAtPlayer,
}

impl AiGoal {
    #[must_use]
    pub const fn priority(self) -> u8 {
        match self {
            Self::Float => 0,
            Self::Panic => 1,
            Self::CreeperSwell => 2,
            Self::LeapAtTarget => 3,
            Self::MeleeAttack | Self::RangedBowAttack => 4,
            Self::Tempt => 5,
            Self::WaterAvoidingRandomStroll => 6,
            Self::LookAtPlayer => 7,
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct GoalSelector {
    goals: Vec<AiGoal>,
}

impl GoalSelector {
    pub fn add_goal(&mut self, goal: AiGoal) {
        if !self.goals.contains(&goal) {
            self.goals.push(goal);
            self.goals.sort_by_key(|g| g.priority());
        }
    }

    #[must_use]
    pub fn select_best(&self, can_run: impl Fn(AiGoal) -> bool) -> Option<AiGoal> {
        self.goals.iter().copied().find(|&g| can_run(g))
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CreeperFuse {
    pub swell_ticks: u8,
}

impl CreeperFuse {
    pub const MAX_FUSE_TICKS: u8 = 30;

    pub fn tick(&mut self, dist_sq: f64) -> bool {
        if dist_sq <= 9.0 {
            self.swell_ticks = self.swell_ticks.saturating_add(1);
            if self.swell_ticks >= Self::MAX_FUSE_TICKS {
                return true;
            }
        } else if dist_sq > 49.0 {
            self.swell_ticks = self.swell_ticks.saturating_sub(1);
        }
        false
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Node {
    f_cost: i32,
    g_cost: i32,
    pos: (i32, i32, i32),
}

impl Ord for Node {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .f_cost
            .cmp(&self.f_cost)
            .then_with(|| self.g_cost.cmp(&other.g_cost))
    }
}

impl PartialOrd for Node {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[must_use]
pub fn find_path_3d(
    start: (i32, i32, i32),
    goal: (i32, i32, i32),
    max_nodes: usize,
    is_solid: impl Fn(i32, i32, i32) -> bool,
) -> Option<Vec<(i32, i32, i32)>> {
    let heuristic =
        |a: (i32, i32, i32)| (a.0 - goal.0).abs() + (a.1 - goal.1).abs() + (a.2 - goal.2).abs();

    let mut open = BinaryHeap::new();
    let mut came_from: HashMap<(i32, i32, i32), (i32, i32, i32)> = HashMap::new();
    let mut g_score: HashMap<(i32, i32, i32), i32> = HashMap::new();

    g_score.insert(start, 0);
    open.push(Node {
        f_cost: heuristic(start),
        g_cost: 0,
        pos: start,
    });

    let mut visited = 0;
    while let Some(current) = open.pop() {
        if current.pos == goal {
            let mut path = vec![goal];
            let mut cur = goal;
            while let Some(&prev) = came_from.get(&cur) {
                path.push(prev);
                cur = prev;
                if cur == start {
                    break;
                }
            }
            path.reverse();
            return Some(path);
        }
        visited += 1;
        if visited >= max_nodes {
            break;
        }

        for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
            let nx = current.pos.0 + dx;
            let nz = current.pos.2 + dz;
            // Try same Y, +1 step/jump, or safe drops up to 3 blocks.
            for dy in [0, 1, -1, -2, -3] {
                let ny = current.pos.1 + dy;
                if !is_solid(nx, ny, nz) && !is_solid(nx, ny + 1, nz) && is_solid(nx, ny - 1, nz) {
                    let next = (nx, ny, nz);
                    let tentative_g = current.g_cost + 1 + dy.abs();
                    if tentative_g < *g_score.get(&next).unwrap_or(&i32::MAX) {
                        came_from.insert(next, current.pos);
                        g_score.insert(next, tentative_g);
                        open.push(Node {
                            f_cost: tentative_g + heuristic(next),
                            g_cost: tentative_g,
                            pos: next,
                        });
                    }
                    break;
                }
            }
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MobCategory {
    Monster,
    Creature,
    Ambient,
    WaterCreature,
}

impl MobCategory {
    #[must_use]
    pub const fn cap(self) -> usize {
        match self {
            Self::Monster => 70,
            Self::Creature => 10,
            Self::Ambient => 15,
            Self::WaterCreature => 5,
        }
    }
}

#[must_use]
pub fn can_natural_spawn(
    cat: MobCategory,
    count: usize,
    nearest_player_dist: f64,
    block_light: u8,
) -> bool {
    if count >= cat.cap() || !(24.0..=128.0).contains(&nearest_player_dist) {
        return false;
    }
    match cat {
        MobCategory::Monster => block_light == 0,
        _ => true,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DespawnDecision {
    Keep,
    SoftDespawn,
    HardDespawn,
}

#[must_use]
pub fn evaluate_despawn(
    nearest_player_dist: f64,
    inactive_ticks: u32,
    persistent: bool,
) -> DespawnDecision {
    if persistent {
        return DespawnDecision::Keep;
    }
    if nearest_player_dist > 128.0 {
        DespawnDecision::HardDespawn
    } else if nearest_player_dist > 32.0 && inactive_ticks >= 600 {
        DespawnDecision::SoftDespawn
    } else {
        DespawnDecision::Keep
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BabyGrowthState {
    pub age_ticks: i32,
}

impl BabyGrowthState {
    pub const BABY_GROWTH_TICKS: i32 = -24_000;

    #[must_use]
    pub const fn new_baby() -> Self {
        Self {
            age_ticks: Self::BABY_GROWTH_TICKS,
        }
    }

    pub fn step_tick(&mut self) -> bool {
        if self.age_ticks < 0 {
            self.age_ticks += 1;
            return self.age_ticks == 0;
        }
        false
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SheepWoolState {
    pub sheared: bool,
}

impl SheepWoolState {
    pub fn shear(&mut self) -> bool {
        if self.sheared {
            false
        } else {
            self.sheared = true;
            true
        }
    }

    pub fn eat_grass_regrow(&mut self) {
        self.sheared = false;
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TameableState {
    pub tamed: bool,
    pub sitting: bool,
}

impl TameableState {
    pub fn try_tame(&mut self, success: bool) -> bool {
        if !self.tamed && success {
            self.tamed = true;
            self.sitting = true;
            return true;
        }
        false
    }

    pub fn toggle_sit(&mut self) {
        if self.tamed {
            self.sitting = !self.sitting;
        }
    }
}

#[must_use]
pub const fn can_milk_cow(holding_bucket: bool, is_baby: bool) -> bool {
    holding_bucket && !is_baby
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goal_selector_prioritizes_float_panic_and_melee() {
        let mut selector = GoalSelector::default();
        selector.add_goal(AiGoal::WaterAvoidingRandomStroll);
        selector.add_goal(AiGoal::MeleeAttack);
        selector.add_goal(AiGoal::Panic);
        selector.add_goal(AiGoal::Float);

        assert_eq!(selector.select_best(|_| true), Some(AiGoal::Float));
        assert_eq!(
            selector.select_best(|g| g != AiGoal::Float),
            Some(AiGoal::Panic)
        );
        assert_eq!(
            selector.select_best(|g| g == AiGoal::MeleeAttack || g == AiGoal::WaterAvoidingRandomStroll),
            Some(AiGoal::MeleeAttack)
        );
    }

    #[test]
    fn creeper_fuse_swells_and_cancels_at_vanilla_distances() {
        let mut fuse = CreeperFuse::default();
        for _ in 0..29 {
            assert!(!fuse.tick(4.0));
        }
        assert!(fuse.tick(4.0));

        let mut cancel_fuse = CreeperFuse { swell_ticks: 10 };
        assert!(!cancel_fuse.tick(64.0));
        assert_eq!(cancel_fuse.swell_ticks, 9);
    }

    #[test]
    fn pathfinder_steps_over_one_block_obstacle() {
        let path = find_path_3d((0, 64, 0), (3, 64, 0), 256, |x, y, _z| {
            y < 64 || (x == 1 && y == 64)
        })
        .expect("path over 1-block ledge");
        assert!(path.contains(&(1, 65, 0)));
        assert_eq!(path.last().copied(), Some((3, 64, 0)));
    }

    #[test]
    fn mob_cap_spawn_sphere_and_despawn_rules() {
        assert_eq!(MobCategory::Monster.cap(), 70);
        assert_eq!(MobCategory::Creature.cap(), 10);
        assert!(can_natural_spawn(MobCategory::Monster, 0, 30.0, 0));
        assert!(!can_natural_spawn(MobCategory::Monster, 0, 10.0, 0));
        assert!(!can_natural_spawn(MobCategory::Monster, 70, 30.0, 0));
        assert!(!can_natural_spawn(MobCategory::Monster, 0, 30.0, 8));

        assert_eq!(
            evaluate_despawn(130.0, 0, false),
            DespawnDecision::HardDespawn
        );
        assert_eq!(
            evaluate_despawn(40.0, 600, false),
            DespawnDecision::SoftDespawn
        );
        assert_eq!(evaluate_despawn(130.0, 999, true), DespawnDecision::Keep);
    }

    #[test]
    fn breeding_baby_growth_shearing_milking_and_taming() {
        let mut baby = BabyGrowthState::new_baby();
        assert_eq!(baby.age_ticks, -24_000);
        assert!(!baby.step_tick());

        let mut sheep = SheepWoolState::default();
        assert!(sheep.shear());
        assert!(!sheep.shear());
        sheep.eat_grass_regrow();
        assert!(!sheep.sheared);

        assert!(can_milk_cow(true, false));
        assert!(!can_milk_cow(true, true));

        let mut wolf = TameableState::default();
        assert!(wolf.try_tame(true));
        assert!(wolf.tamed && wolf.sitting);
        wolf.toggle_sit();
        assert!(!wolf.sitting);
    }
}
