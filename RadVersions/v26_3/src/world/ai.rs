//! Vanilla-style 20 TPS mob AI goal selector, Creeper fuse, canonical
//! natural-spawn rules, and despawn/persistence rules.
//!
//! Pathfinding note: the canonical A* implementation is
//! `crate::gameplay::pathfinding::find_mob_path` (the one wired into the
//! live mob tick in `gameplay::entity`, with step-up/drop headroom and
//! water-cost rules). The former duplicate `find_path_3d` in this module
//! had no callers outside its own test and was removed in favour of that
//! single implementation; mob navigation modes, per-tick expansion
//! budgets, and path smoothing live with the canonical implementation.

use crate::world::worldgen::DimensionId;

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

// The duplicate `find_path_3d` A* that used to live here was removed:
// `crate::gameplay::pathfinding::find_mob_path` is the canonical A*
// (live-wired into mob ticking; this module's copy had no other callers).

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

/// Stored-light sample at a candidate spawn cell (`0..=15` per channel).
///
/// Callers fill this from `WorldState::stored_light` /
/// `ChunkLightStorage` (Wave 13) whenever valid stored light exists for
/// the chunk; the fabricated packet-time fallback (night `0` / day sky
/// `15`) is only for chunks with no stored light at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpawnLightSample {
    /// Stored sky-light nibble at the cell.
    pub sky: u8,
    /// Stored block-light nibble at the cell.
    pub block: u8,
}

impl SpawnLightSample {
    /// Combined stored light (`max(sky, block)`), as stored on disk/wire.
    #[must_use]
    pub const fn combined(self) -> u8 {
        if self.sky > self.block {
            self.sky
        } else {
            self.block
        }
    }

    /// Effective spawn light: stored block light always counts; stored
    /// sky light only counts while it is daytime. Stored sky nibbles stay
    /// `15` on open surface around the clock (day/night brightness is a
    /// time-of-day rendering effect, not a nibble change), so without the
    /// daytime gate monsters would either never spawn on the surface at
    /// night or would spawn in broad daylight. `daytime` is the caller's
    /// packet-time day/night judgement for the tick.
    #[must_use]
    pub const fn effective(self, daytime: bool) -> u8 {
        let sky = if daytime { self.sky } else { 0 };
        if sky > self.block { sky } else { self.block }
    }
}

/// Why a natural-spawn evaluation denied the candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnDeny {
    /// Category is not spawnable in this dimension.
    Dimension,
    /// Stored light at the cell forbids this category.
    Light,
    /// Per-category or overall (config) cap reached.
    Cap,
    /// Candidate is outside the `24..=128` spawn sphere of every player.
    Distance,
}

/// Inputs to the single canonical natural-spawn rule set.
#[derive(Debug, Clone, Copy)]
pub struct SpawnEvaluation {
    /// Mob category being spawned.
    pub category: MobCategory,
    /// Dimension of the candidate cell.
    pub dimension: DimensionId,
    /// Stored light at the candidate cell.
    pub light: SpawnLightSample,
    /// Whether it is daytime at evaluation time (gates sky light, see
    /// [`SpawnLightSample::effective`]).
    pub daytime: bool,
    /// Live mobs of this category in the candidate dimension.
    pub category_count: usize,
    /// Live mobs overall (all categories/dimensions), vs `total_cap`.
    pub total_count: usize,
    /// Overall config cap (`max_mobs`); both caps must have room.
    pub total_cap: usize,
    /// Distance from the nearest player in the dimension to the cell.
    pub nearest_player_dist: f64,
}

/// The one canonical natural-spawn rule set (spec §4.4), replacing the
/// three conflicting rule sets that previously lived in `survival.rs`,
/// this module, and `entity.rs::try_natural_spawn`:
///
/// - Distance: candidate must be `24..=128` blocks from the nearest
///   player (the vanilla spawn sphere; the old `18..=28` ring in
///   `try_natural_spawn` conflicted with this and was unified onto it).
/// - Dimension: passives/ambient/water creatures only in the Overworld;
///   monsters (the only natural-spawn kinds this server rolls) also in
///   the Nether and End.
/// - Light (stored): monsters require effective light `0` (hence block
///   light `0`, so torch-lit cells never spawn them, day or night);
///   creatures (passives) require effective light `>= 9`; ambient
///   requires block light `0`; water creatures have no light gate (the
///   surface/water scan owns placement).
/// - Caps: per-category vanilla caps ([`MobCategory::cap`]) **and** the
///   overall config cap must both have room.
pub fn evaluate_natural_spawn(eval: &SpawnEvaluation) -> Result<(), SpawnDeny> {
    if !(24.0..=128.0).contains(&eval.nearest_player_dist) {
        return Err(SpawnDeny::Distance);
    }
    let dimension_ok = match eval.dimension {
        DimensionId::Overworld => true,
        DimensionId::Nether | DimensionId::End => eval.category == MobCategory::Monster,
    };
    if !dimension_ok {
        return Err(SpawnDeny::Dimension);
    }
    let effective = eval.light.effective(eval.daytime);
    let light_ok = match eval.category {
        MobCategory::Monster => effective == 0,
        MobCategory::Creature => effective >= 9,
        MobCategory::Ambient => eval.light.block == 0,
        MobCategory::WaterCreature => true,
    };
    if !light_ok {
        return Err(SpawnDeny::Light);
    }
    if eval.category_count >= eval.category.cap() || eval.total_count >= eval.total_cap {
        return Err(SpawnDeny::Cap);
    }
    Ok(())
}

/// Legacy-shaped wrapper kept for existing callers (`net/tick.rs`).
/// `block_light` is treated as both channels of the stored sample with
/// daytime sky counting; prefer [`evaluate_natural_spawn`] with a real
/// stored-light sample.
#[must_use]
pub fn can_natural_spawn(
    cat: MobCategory,
    count: usize,
    nearest_player_dist: f64,
    block_light: u8,
) -> bool {
    evaluate_natural_spawn(&SpawnEvaluation {
        category: cat,
        dimension: DimensionId::Overworld,
        light: SpawnLightSample {
            sky: block_light,
            block: block_light,
        },
        daytime: true,
        category_count: count,
        total_count: count,
        total_cap: cat.cap(),
        nearest_player_dist,
    })
    .is_ok()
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

/// Despawn-exemption reasons for a mob (spec §4.4 persistence rules).
/// Any one reason makes the mob permanent: natural despawn never
/// removes it, at any distance.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MobPersistence {
    /// Has a custom name.
    pub named: bool,
    /// Is tamed.
    pub tamed: bool,
    /// Is ridden/inside a vehicle.
    pub in_vehicle: bool,
    /// Was spawned by a structure (spawner/village/etc.).
    pub from_structure: bool,
    /// Explicitly marked permanent (`PersistenceRequired` in NBT).
    pub permanent: bool,
}

impl MobPersistence {
    /// Whether any exemption reason applies.
    #[must_use]
    pub const fn is_persistent(self) -> bool {
        self.named || self.tamed || self.in_vehicle || self.from_structure || self.permanent
    }
}

/// [`evaluate_despawn`] with the full persistence-exemption set.
#[must_use]
pub fn evaluate_despawn_for(
    nearest_player_dist: f64,
    inactive_ticks: u32,
    persistence: MobPersistence,
) -> DespawnDecision {
    evaluate_despawn(
        nearest_player_dist,
        inactive_ticks,
        persistence.is_persistent(),
    )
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
        // Canonical A* lives in gameplay::pathfinding (see module doc).
        use crate::gameplay::pathfinding::{GridPos, find_mob_path};
        let path = find_mob_path(
            GridPos::new(0, 64, 0),
            GridPos::new(3, 64, 0),
            256,
            8.0,
            |x, y, _z| y < 64 || (x == 1 && y == 64),
            |_, _, _| false,
        )
        .expect("path over 1-block ledge");
        assert!(path.contains(&GridPos::new(1, 65, 0)));
        assert_eq!(path.last().copied(), Some(GridPos::new(3, 64, 0)));
    }

    fn eval(
        category: MobCategory,
        dimension: DimensionId,
        sky: u8,
        block: u8,
        daytime: bool,
    ) -> SpawnEvaluation {
        SpawnEvaluation {
            category,
            dimension,
            light: SpawnLightSample { sky, block },
            daytime,
            category_count: 0,
            total_count: 0,
            total_cap: 70,
            nearest_player_dist: 32.0,
        }
    }

    #[test]
    fn spawn_light_gating_uses_stored_light() {
        // Night, open surface: stored sky nibble is still 15 but does not
        // count at night; block 0 -> monster may spawn.
        assert_eq!(
            evaluate_natural_spawn(&eval(
                MobCategory::Monster,
                DimensionId::Overworld,
                15,
                0,
                false
            )),
            Ok(())
        );
        // Night, torch-lit pad: stored block light forbids monster spawns.
        assert_eq!(
            evaluate_natural_spawn(&eval(
                MobCategory::Monster,
                DimensionId::Overworld,
                0,
                14,
                false
            )),
            Err(SpawnDeny::Light)
        );
        // Daytime, open surface: sky 15 forbids monster spawns.
        assert_eq!(
            evaluate_natural_spawn(&eval(
                MobCategory::Monster,
                DimensionId::Overworld,
                15,
                0,
                true
            )),
            Err(SpawnDeny::Light)
        );
        // A single block-light point next to the cell still forbids it.
        assert_eq!(
            evaluate_natural_spawn(&eval(
                MobCategory::Monster,
                DimensionId::Overworld,
                15,
                1,
                false
            )),
            Err(SpawnDeny::Light)
        );
        // Passives need bright effective light.
        assert_eq!(
            evaluate_natural_spawn(&eval(
                MobCategory::Creature,
                DimensionId::Overworld,
                15,
                0,
                true
            )),
            Ok(())
        );
        assert_eq!(
            evaluate_natural_spawn(&eval(
                MobCategory::Creature,
                DimensionId::Overworld,
                15,
                0,
                false
            )),
            Err(SpawnDeny::Light)
        );
        assert_eq!(
            evaluate_natural_spawn(&eval(
                MobCategory::Creature,
                DimensionId::Overworld,
                0,
                9,
                false
            )),
            Ok(())
        );
    }

    #[test]
    fn spawn_dimension_and_cap_gates() {
        // Passives never spawn outside the Overworld; monsters may.
        assert_eq!(
            evaluate_natural_spawn(&eval(
                MobCategory::Creature,
                DimensionId::Nether,
                0,
                0,
                false
            )),
            Err(SpawnDeny::Dimension)
        );
        assert_eq!(
            evaluate_natural_spawn(&eval(
                MobCategory::Monster,
                DimensionId::Nether,
                0,
                0,
                false
            )),
            Ok(())
        );
        assert_eq!(
            evaluate_natural_spawn(&eval(MobCategory::Monster, DimensionId::End, 15, 0, false)),
            Ok(())
        );
        // Per-category cap and overall cap both gate.
        let mut capped = eval(MobCategory::Monster, DimensionId::Overworld, 0, 0, false);
        capped.category_count = MobCategory::Monster.cap();
        assert_eq!(evaluate_natural_spawn(&capped), Err(SpawnDeny::Cap));
        let mut total_capped = eval(MobCategory::Creature, DimensionId::Overworld, 15, 0, true);
        total_capped.total_count = total_capped.total_cap;
        assert_eq!(evaluate_natural_spawn(&total_capped), Err(SpawnDeny::Cap));
        // Outside the spawn sphere.
        let mut far = eval(MobCategory::Monster, DimensionId::Overworld, 0, 0, false);
        far.nearest_player_dist = 140.0;
        assert_eq!(evaluate_natural_spawn(&far), Err(SpawnDeny::Distance));
        let mut close = eval(MobCategory::Monster, DimensionId::Overworld, 0, 0, false);
        close.nearest_player_dist = 10.0;
        assert_eq!(evaluate_natural_spawn(&close), Err(SpawnDeny::Distance));
    }

    #[test]
    fn despawn_persistence_exemptions_keep_mobs() {
        for persistence in [
            MobPersistence {
                named: true,
                ..Default::default()
            },
            MobPersistence {
                tamed: true,
                ..Default::default()
            },
            MobPersistence {
                in_vehicle: true,
                ..Default::default()
            },
            MobPersistence {
                from_structure: true,
                ..Default::default()
            },
            MobPersistence {
                permanent: true,
                ..Default::default()
            },
        ] {
            assert_eq!(
                evaluate_despawn_for(1_000.0, 100_000, persistence),
                DespawnDecision::Keep
            );
        }
        assert_eq!(
            evaluate_despawn_for(1_000.0, 0, MobPersistence::default()),
            DespawnDecision::HardDespawn
        );
        assert_eq!(
            evaluate_despawn_for(40.0, 600, MobPersistence::default()),
            DespawnDecision::SoftDespawn
        );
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

/// Distinct mob AI archetype profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MobArchetype {
    Zombie,
    Skeleton,
    Creeper,
    Spider,
    Enderman,
    Phantom,
    Passive,
}

impl MobArchetype {
    /// Maps an entity type identifier to its AI archetype.
    #[must_use]
    pub fn from_entity_type(entity_type: &str) -> Self {
        let lower = entity_type.to_ascii_lowercase();
        if lower.contains("zombie") || lower.contains("husk") || lower.contains("drowned") {
            Self::Zombie
        } else if lower.contains("skeleton") || lower.contains("stray") {
            Self::Skeleton
        } else if lower.contains("creeper") {
            Self::Creeper
        } else if lower.contains("spider") {
            Self::Spider
        } else if lower.contains("enderman") {
            Self::Enderman
        } else if lower.contains("phantom") {
            Self::Phantom
        } else {
            Self::Passive
        }
    }

    /// Returns vanilla-like base movement speed in blocks/tick.
    #[must_use]
    pub const fn base_speed(self) -> f64 {
        match self {
            Self::Zombie => 0.23,
            Self::Skeleton | Self::Creeper => 0.25,
            Self::Spider | Self::Enderman => 0.30,
            Self::Phantom => 0.40,
            Self::Passive => 0.20,
        }
    }
}

impl GoalSelector {
    /// Builds a distinct priority goal pipeline for the given mob archetype.
    #[must_use]
    pub fn for_archetype(archetype: MobArchetype) -> Self {
        let mut selector = Self::default();
        selector.add_goal(AiGoal::Float);
        match archetype {
            MobArchetype::Zombie | MobArchetype::Enderman | MobArchetype::Phantom => {
                selector.add_goal(AiGoal::MeleeAttack);
            }
            MobArchetype::Skeleton => {
                selector.add_goal(AiGoal::RangedBowAttack);
            }
            MobArchetype::Creeper => {
                selector.add_goal(AiGoal::CreeperSwell);
            }
            MobArchetype::Spider => {
                selector.add_goal(AiGoal::LeapAtTarget);
                selector.add_goal(AiGoal::MeleeAttack);
            }
            MobArchetype::Passive => {
                selector.add_goal(AiGoal::Panic);
                selector.add_goal(AiGoal::Tempt);
            }
        }
        selector.add_goal(AiGoal::WaterAvoidingRandomStroll);
        selector.add_goal(AiGoal::LookAtPlayer);
        selector
    }
}

/// Smooth sub-block 3D physics body for 20 TPS mob movement.
#[derive(Debug, Clone)]
pub struct SmoothMobBody {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub vx: f64,
    pub vy: f64,
    pub vz: f64,
    pub yaw: f32,
    pub pitch: f32,
    pub head_yaw: f32,
    pub on_ground: bool,
    pub in_water: bool,
    pub idle_ticks: u16,
    pub panic_ticks: u16,
    pub attack_cooldown: u8,
    pub bow_charge_ticks: u8,
    pub strafe_dir: f64,
}

impl SmoothMobBody {
    #[must_use]
    pub fn new(x: f64, y: f64, z: f64) -> Self {
        Self {
            x,
            y,
            z,
            vx: 0.0,
            vy: 0.0,
            vz: 0.0,
            yaw: 0.0,
            pitch: 0.0,
            head_yaw: 0.0,
            on_ground: true,
            in_water: false,
            idle_ticks: 0,
            panic_ticks: 0,
            attack_cooldown: 0,
            bow_charge_ticks: 0,
            strafe_dir: 1.0,
        }
    }

    /// Integrates one 20 TPS tick of smooth sub-block velocity, gravity, jump/climb, and rotation.
    pub fn step_toward_waypoint(
        &mut self,
        target: Option<(f64, f64, f64)>,
        speed: f64,
        step_up_1_block: bool,
        wall_climb: bool,
    ) {
        if let Some((tx, _ty, tz)) = target {
            let dx = tx - self.x;
            let dz = tz - self.z;
            let horiz_dist = (dx * dx + dz * dz).sqrt();
            if horiz_dist > 0.05 {
                let nx = dx / horiz_dist;
                let nz = dz / horiz_dist;
                self.vx = nx * speed;
                self.vz = nz * speed;
                let target_yaw = (-nx).atan2(nz).to_degrees() as f32;
                self.yaw = step_yaw_limited(self.yaw, target_yaw, 12.0);
                self.head_yaw = step_yaw_limited(self.head_yaw, target_yaw, 18.0);
            } else {
                self.vx *= 0.5;
                self.vz *= 0.5;
            }
        } else {
            self.vx *= 0.6;
            self.vz *= 0.6;
        }

        if self.in_water {
            self.vy += 0.04;
        } else if wall_climb {
            self.vy = 0.2;
            self.on_ground = false;
        } else if step_up_1_block && self.on_ground {
            self.vy = 0.42;
            self.on_ground = false;
        } else if !self.on_ground {
            self.vy = (self.vy - 0.08) * 0.98;
        }

        self.x += self.vx;
        self.y += self.vy;
        self.z += self.vz;

        if self.y <= 0.0 && !self.in_water {
            self.y = 0.0;
            self.vy = 0.0;
            self.on_ground = true;
        }
    }

    /// Encodes a relative `MoveEntityPosRot` delta in `1/4096` block units,
    /// returning `None` if accumulated drift exceeds 8 blocks (`TeleportEntity` fallback).
    #[must_use]
    pub fn encode_relative_delta(&self, prev: (f64, f64, f64)) -> Option<(i16, i16, i16)> {
        let dx = self.x - prev.0;
        let dy = self.y - prev.1;
        let dz = self.z - prev.2;
        if dx.abs() >= 8.0 || dy.abs() >= 8.0 || dz.abs() >= 8.0 {
            return None;
        }
        Some((
            (dx * 4096.0).round() as i16,
            (dy * 4096.0).round() as i16,
            (dz * 4096.0).round() as i16,
        ))
    }
}

/// Staggers A* path recalculations across 10 ticks (`entity_id % 10 == current_tick % 10`)
/// unless `target_changed` is true.
#[must_use]
pub const fn should_recalc_path(entity_id: i32, current_tick: u64, target_changed: bool) -> bool {
    target_changed || (entity_id.unsigned_abs() as u64 % 10) == (current_tick % 10)
}

#[cfg(test)]
mod smooth_ai_tests {
    use super::*;

    #[test]
    fn smooth_mob_body_moves_sub_block_and_encodes_relative_deltas() {
        let mut body = SmoothMobBody::new(0.0, 0.0, 0.0);
        let prev = (body.x, body.y, body.z);
        body.step_toward_waypoint(
            Some((10.0, 0.0, 0.0)),
            MobArchetype::Zombie.base_speed(),
            false,
            false,
        );
        assert!(body.x > 0.20 && body.x < 0.25);
        let delta = body.encode_relative_delta(prev).expect("relative delta");
        assert!(delta.0 > 900 && delta.0 < 1000);
    }

    #[test]
    fn archetype_goal_selectors_are_distinct_and_staggered() {
        let z = GoalSelector::for_archetype(MobArchetype::Zombie);
        let s = GoalSelector::for_archetype(MobArchetype::Skeleton);
        let c = GoalSelector::for_archetype(MobArchetype::Creeper);
        let p = GoalSelector::for_archetype(MobArchetype::Passive);
        assert_eq!(
            z.select_best(|g| g == AiGoal::MeleeAttack),
            Some(AiGoal::MeleeAttack)
        );
        assert_eq!(
            s.select_best(|g| g == AiGoal::RangedBowAttack),
            Some(AiGoal::RangedBowAttack)
        );
        assert_eq!(
            c.select_best(|g| g == AiGoal::CreeperSwell),
            Some(AiGoal::CreeperSwell)
        );
        assert_eq!(p.select_best(|g| g == AiGoal::Panic), Some(AiGoal::Panic));
        assert!(should_recalc_path(13, 23, false));
        assert!(!should_recalc_path(13, 24, false));
        assert!(should_recalc_path(13, 24, true));
    }
}

/// Per-entity seeded xorshift64 PRNG so mobs never share lockstep timers.
#[derive(Debug, Clone)]
pub struct MobRng {
    state: u64,
}

impl MobRng {
    /// Seeds a per-mob PRNG from `entity_id`, `world_seed`, and `spawn_tick`.
    #[must_use]
    pub fn new(entity_id: i32, world_seed: u64, spawn_tick: u64) -> Self {
        let mut s = (entity_id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ world_seed
            ^ spawn_tick.rotate_left(17);
        if s == 0 {
            s = 0xDEAD_BEEF_CAFE_BABE;
        }
        Self { state: s }
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    pub fn gen_range_u16(&mut self, min: u16, max: u16) -> u16 {
        if max <= min {
            return min;
        }
        let span = u64::from(max - min) + 1;
        min + (self.next_u64() % span) as u16
    }
}

/// Staggered per-mob initial cooldowns to eliminate lockstep movement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DesyncTimers {
    pub wander_cooldown: u16,
    pub look_cooldown: u16,
    pub idle_pause_ticks: u16,
}

impl DesyncTimers {
    #[must_use]
    pub fn new(rng: &mut MobRng) -> Self {
        Self {
            wander_cooldown: rng.gen_range_u16(0, 160),
            look_cooldown: rng.gen_range_u16(0, 80),
            idle_pause_ticks: rng.gen_range_u16(30, 140),
        }
    }
}

/// Limits yaw rotation per tick to `max_step_deg` so mobs steer smoothly.
#[must_use]
pub fn step_yaw_limited(current: f32, target: f32, max_step_deg: f32) -> f32 {
    let mut diff = (target - current) % 360.0;
    if diff > 180.0 {
        diff -= 360.0;
    } else if diff < -180.0 {
        diff += 360.0;
    }
    current + diff.clamp(-max_step_deg, max_step_deg)
}

/// Computes a soft horizontal separation impulse away from nearby entities.
#[must_use]
pub fn compute_separation_impulse(
    pos: (f64, f64),
    others: &[(f64, f64)],
    min_dist: f64,
) -> (f64, f64) {
    let min_sq = min_dist * min_dist;
    let mut ix = 0.0;
    let mut iz = 0.0;
    for &(ox, oz) in others {
        let dx = pos.0 - ox;
        let dz = pos.1 - oz;
        let d_sq = dx * dx + dz * dz;
        if d_sq > 1e-6 && d_sq < min_sq {
            let d = d_sq.sqrt();
            let push = (min_dist - d) / min_dist * 0.05;
            ix += (dx / d) * push;
            iz += (dz / d) * push;
        }
    }
    (ix, iz)
}

#[cfg(test)]
mod desync_tests {
    use super::*;

    #[test]
    fn mob_rng_and_timers_diverge_across_entities() {
        let t0 = DesyncTimers::new(&mut MobRng::new(1, 42, 0));
        let t1 = DesyncTimers::new(&mut MobRng::new(2, 42, 0));
        assert_ne!(
            (t0.wander_cooldown, t0.look_cooldown, t0.idle_pause_ticks),
            (t1.wander_cooldown, t1.look_cooldown, t1.idle_pause_ticks)
        );
    }

    #[test]
    fn yaw_steering_and_separation_work() {
        let stepped = step_yaw_limited(0.0, 90.0, 12.0);
        assert!((stepped - 12.0).abs() < 1e-4);
        let (ix, iz) = compute_separation_impulse((0.0, 0.0), &[(0.5, 0.0)], 1.0);
        assert!(ix < 0.0);
        assert!(iz.abs() < 1e-6);
    }
}

/// Strict vanilla mob cap limits for loaded areas and per-chunk spawning.
/// The global limits are the canonical [`MobCategory`] caps (the former
/// passive `15` here conflated the ambient cap with the creature cap).
pub struct MobCapLimits;

impl MobCapLimits {
    pub const MAX_HOSTILE: usize = MobCategory::Monster.cap();
    pub const MAX_PASSIVE: usize = MobCategory::Creature.cap();
    pub const MAX_PER_CHUNK: usize = 4;
    pub const PASSIVE_SPAWN_COOLDOWN_TICKS: u64 = 400;
}

/// Returns `true` when spawning a mob of `is_hostile` in a chunk with `chunk_count` mobs
/// respects both the global (`70` hostile / `15` passive) and per-chunk (`4`) caps.
#[must_use]
pub const fn can_spawn_under_cap(
    is_hostile: bool,
    global_count: usize,
    chunk_count: usize,
) -> bool {
    let max_global = if is_hostile {
        MobCapLimits::MAX_HOSTILE
    } else {
        MobCapLimits::MAX_PASSIVE
    };
    global_count < max_global && chunk_count < MobCapLimits::MAX_PER_CHUNK
}
