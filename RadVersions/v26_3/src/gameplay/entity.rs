//! Entity & basic mob AI simulation with chunk-bucket spatial indexing for `RadServer`.

use std::collections::VecDeque;

use rustc_hash::{FxHashMap, FxHashSet};

use rad_core::nbt::NbtTag;
use rad_core::packet::play::{ItemStack, MetadataEntry, MetadataValue, SetEntityData, SpawnEntity};
use rad_core::types::{LpVec3, VarInt};
use uuid::Uuid;

use crate::gameplay::pathfinding::{
    GridPos, MAX_EXPANSIONS_PER_PATH, MAX_EXPANSIONS_PER_TICK, NavigationMode, PathQuery,
    PathScratch, find_path_with_scratch, smooth_path,
};
use crate::registries::EntityIds;
use crate::world::WorldState;
use crate::world::ai::{
    AiGoal, GoalSelector, MobArchetype, MobCategory, SmoothMobBody, SpawnEvaluation,
    SpawnLightSample, evaluate_natural_spawn, should_recalc_path,
};
use crate::world::physics::{Aabb, WorldAabbExt};
use crate::world::sim::SimulationArea;
use crate::world::worldgen::DimensionId;

#[derive(Debug)]
struct MobPath {
    goal: GridPos,
    /// Remaining waypoints, front-first. `VecDeque` so consuming reached
    /// points (`pop_front`) is O(1) instead of an O(n) `Vec::remove(0)` shift.
    /// Never persisted (paths are recomputed on demand), so no save-format
    /// conversion is needed at any boundary.
    points: VecDeque<GridPos>,
}

/// Supported mob archetypes in `RadServer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MobKind {
    /// Hostile melee undead mob.
    Zombie,
    /// Hostile undead variant that shares zombie sun-avoidance behavior.
    Husk,
    /// Hostile aquatic undead variant that shares zombie melee behavior.
    Drowned,
    /// Passive farm mob.
    Pig,
    /// Hostile ranged/melee skeleton mob.
    Skeleton,
    /// Hostile creeper mob.
    Creeper,
    /// Hostile spider mob.
    Spider,
    /// Neutral enderman mob.
    Enderman,
    /// Hostile flying undead mob that burns in sunlight.
    Phantom,
    /// Passive cow mob.
    Cow,
    /// Passive sheep mob.
    Sheep,
    /// Passive chicken mob.
    Chicken,
    /// Passive rabbit mob.
    Rabbit,
    /// Passive wolf mob.
    Wolf,
    /// Passive cat mob.
    Cat,
    /// Passive villager mob.
    Villager,
    /// Neutral iron golem mob.
    IronGolem,
}

impl MobKind {
    const fn archetype(self) -> MobArchetype {
        match self {
            Self::Zombie | Self::Husk | Self::Drowned => MobArchetype::Zombie,
            Self::Skeleton => MobArchetype::Skeleton,
            Self::Creeper => MobArchetype::Creeper,
            Self::Spider => MobArchetype::Spider,
            Self::Enderman => MobArchetype::Enderman,
            Self::Phantom => MobArchetype::Phantom,
            _ => MobArchetype::Passive,
        }
    }
    /// Parses a mob name from `/summon`.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::from_resource_name(name)
    }

    /// Minecraft 26.3 entity type registry ID from `entities`.
    #[must_use]
    pub const fn entity_type_id_with(self, entities: &EntityIds) -> i32 {
        match self {
            Self::Zombie => entities.zombie,
            Self::Husk => entities.husk,
            Self::Drowned => entities.drowned,
            Self::Pig => entities.pig,
            Self::Skeleton => entities.skeleton,
            Self::Creeper => entities.creeper,
            Self::Spider => entities.spider,
            Self::Enderman => entities.enderman,
            Self::Cow => entities.cow,
            Self::Sheep => entities.sheep,
            Self::Chicken => entities.chicken,
            Self::Rabbit => entities.rabbit,
            Self::Wolf => entities.wolf,
            Self::Cat => entities.cat,
            Self::Villager => entities.villager,
            Self::IronGolem => entities.iron_golem,
            Self::Phantom => entities.phantom,
        }
    }

    /// Bounding box `(half_width, height)`.
    #[must_use]
    pub const fn dimensions(self) -> (f64, f64) {
        match self {
            Self::Zombie
            | Self::Husk
            | Self::Drowned
            | Self::Skeleton
            | Self::Villager
            | Self::Phantom => (0.3, 1.95),
            Self::Creeper => (0.3, 1.7),
            Self::Spider => (0.7, 0.9),
            Self::Enderman => (0.3, 2.9),
            Self::Pig => (0.45, 0.9),
            Self::Cow => (0.45, 1.4),
            Self::Sheep => (0.45, 1.3),
            Self::Chicken => (0.2, 0.7),
            Self::Rabbit => (0.25, 0.5),
            Self::Wolf | Self::Cat => (0.3, 0.85),
            Self::IronGolem => (0.7, 2.7),
        }
    }

    /// Maximum health points.
    #[must_use]
    pub const fn max_hp(self) -> f32 {
        match self {
            Self::Zombie
            | Self::Husk
            | Self::Drowned
            | Self::Skeleton
            | Self::Creeper
            | Self::Villager
            | Self::Phantom => 20.0,
            Self::Spider => 16.0,
            Self::Enderman => 40.0,
            Self::Pig | Self::Cow => 10.0,
            Self::Sheep => 8.0,
            Self::Chicken => 4.0,
            Self::Rabbit | Self::Cat => 10.0,
            Self::Wolf => 8.0,
            Self::IronGolem => 100.0,
        }
    }

    /// Movement speed in blocks per tick.
    #[must_use]
    pub const fn speed_per_tick(self) -> f64 {
        match self {
            Self::Zombie | Self::Husk | Self::Drowned | Self::Creeper | Self::Phantom => 0.11,
            Self::Skeleton => 0.12,
            Self::Spider => 0.13,
            Self::Enderman => 0.14,
            Self::Villager | Self::IronGolem => 0.09,
            Self::Pig
            | Self::Cow
            | Self::Sheep
            | Self::Chicken
            | Self::Rabbit
            | Self::Wolf
            | Self::Cat => 0.08,
        }
    }

    /// Melee attack damage in half-hearts (audit table replacing the old
    /// hardcoded `3.0` for every mob in the tick melee branch). Ranged
    /// and explosive kinds deal `0` here; their damage comes from
    /// arrows/explosions.
    #[must_use]
    pub const fn attack_damage(self) -> f32 {
        match self {
            Self::Zombie | Self::Husk | Self::Drowned => 3.0,
            Self::Skeleton => 2.0,
            Self::Spider => 2.0,
            Self::Enderman => 7.0,
            Self::Phantom => 1.0,
            Self::IronGolem => 7.0,
            Self::Creeper
            | Self::Pig
            | Self::Cow
            | Self::Sheep
            | Self::Chicken
            | Self::Rabbit
            | Self::Wolf
            | Self::Cat
            | Self::Villager => 0.0,
        }
    }

    /// Knockback resistance (`0..=1`): resistant kinds ignore knockback
    /// (and the upward pop) in [`EntityManager::damage_mob`].
    #[must_use]
    pub const fn knockback_resistance(self) -> f64 {
        match self {
            Self::Enderman | Self::IronGolem => 1.0,
            _ => 0.0,
        }
    }

    /// Natural-spawn category for the canonical spawn rules in
    /// `crate::world::ai::evaluate_natural_spawn`.
    #[must_use]
    pub fn spawn_category(self) -> MobCategory {
        if self.is_hostile() {
            MobCategory::Monster
        } else if matches!(self, Self::Drowned) {
            MobCategory::WaterCreature
        } else if self.is_passive() {
            MobCategory::Creature
        } else {
            MobCategory::Ambient
        }
    }

    /// Grid navigation mode for pathfinding (walk/swim/fly by kind).
    #[must_use]
    pub const fn navigation_mode(self) -> NavigationMode {
        match self {
            Self::Phantom => NavigationMode::Fly,
            Self::Drowned => NavigationMode::Swim,
            _ => NavigationMode::Walk,
        }
    }

    /// Whether this mob actively targets survival players.
    #[must_use]
    pub const fn is_hostile(self) -> bool {
        matches!(
            self,
            Self::Zombie
                | Self::Husk
                | Self::Drowned
                | Self::Skeleton
                | Self::Creeper
                | Self::Spider
                | Self::Phantom
        )
    }

    /// Vanilla namespaced entity ID.
    #[must_use]
    pub const fn resource_name(self) -> &'static str {
        match self {
            Self::Zombie => "minecraft:zombie",
            Self::Husk => "minecraft:husk",
            Self::Drowned => "minecraft:drowned",
            Self::Pig => "minecraft:pig",
            Self::Skeleton => "minecraft:skeleton",
            Self::Creeper => "minecraft:creeper",
            Self::Spider => "minecraft:spider",
            Self::Enderman => "minecraft:enderman",
            Self::Cow => "minecraft:cow",
            Self::Sheep => "minecraft:sheep",
            Self::Chicken => "minecraft:chicken",
            Self::Rabbit => "minecraft:rabbit",
            Self::Wolf => "minecraft:wolf",
            Self::Cat => "minecraft:cat",
            Self::Villager => "minecraft:villager",
            Self::IronGolem => "minecraft:iron_golem",
            Self::Phantom => "minecraft:phantom",
        }
    }

    /// Parses a Vanilla namespaced entity ID into [`MobKind`].
    #[must_use]
    pub fn from_resource_name(name: &str) -> Option<Self> {
        let trimmed = name.trim().to_ascii_lowercase();
        match trimmed.strip_prefix("minecraft:").unwrap_or(&trimmed) {
            "zombie" => Some(Self::Zombie),
            "husk" => Some(Self::Husk),
            "drowned" => Some(Self::Drowned),
            "pig" => Some(Self::Pig),
            "skeleton" => Some(Self::Skeleton),
            "creeper" => Some(Self::Creeper),
            "spider" => Some(Self::Spider),
            "enderman" => Some(Self::Enderman),
            "cow" => Some(Self::Cow),
            "sheep" => Some(Self::Sheep),
            "chicken" => Some(Self::Chicken),
            "rabbit" => Some(Self::Rabbit),
            "wolf" => Some(Self::Wolf),
            "cat" => Some(Self::Cat),
            "villager" => Some(Self::Villager),
            "iron_golem" => Some(Self::IronGolem),
            "phantom" => Some(Self::Phantom),
            _ => None,
        }
    }
}

impl MobKind {
    /// Returns `true` when `item_name` puts this mob species into breeding love mode.
    #[must_use]
    pub fn accepts_breeding_item(self, item_name: &str) -> bool {
        match self {
            Self::Pig => matches!(
                item_name,
                "minecraft:carrot" | "minecraft:potato" | "minecraft:beetroot"
            ),
            Self::Cow | Self::Sheep => item_name == "minecraft:wheat",
            Self::Rabbit => matches!(
                item_name,
                "minecraft:carrot" | "minecraft:golden_carrot" | "minecraft:dandelion"
            ),
            Self::Wolf => matches!(
                item_name,
                "minecraft:beef"
                    | "minecraft:chicken"
                    | "minecraft:porkchop"
                    | "minecraft:mutton"
                    | "minecraft:rabbit"
                    | "minecraft:rotten_flesh"
            ),
            Self::Cat => matches!(item_name, "minecraft:cod" | "minecraft:salmon"),
            Self::Chicken => matches!(
                item_name,
                "minecraft:wheat_seeds"
                    | "minecraft:pumpkin_seeds"
                    | "minecraft:melon_seeds"
                    | "minecraft:beetroot_seeds"
                    | "minecraft:torchflower_seeds"
                    | "minecraft:pitcher_pod"
            ),
            _ => false,
        }
    }

    fn is_passive(self) -> bool {
        matches!(
            self,
            Self::Pig
                | Self::Cow
                | Self::Sheep
                | Self::Chicken
                | Self::Rabbit
                | Self::Wolf
                | Self::Cat
                | Self::Villager
        )
    }

    /// Deterministic simplified death loot `(item resource name, count)` pairs.
    ///
    /// Vanilla rolls randomized counts; the server fixes the minimum drop so
    /// survival behaviour stays deterministic and testable. Names that the
    /// active registry provider cannot resolve are skipped by callers.
    #[must_use]
    pub const fn death_loot(self) -> &'static [(&'static str, i32)] {
        match self {
            Self::Zombie | Self::Husk | Self::Drowned => &[("minecraft:rotten_flesh", 1)],
            Self::Skeleton => &[("minecraft:bone", 1), ("minecraft:arrow", 1)],
            Self::Spider => &[("minecraft:string", 1)],
            Self::Creeper => &[("minecraft:gunpowder", 1)],
            Self::Enderman => &[("minecraft:ender_pearl", 1)],
            Self::Phantom => &[("minecraft:phantom_membrane", 1)],
            Self::Pig => &[("minecraft:porkchop", 2)],
            Self::Cow => &[("minecraft:beef", 2), ("minecraft:leather", 1)],
            Self::Sheep => &[("minecraft:mutton", 1), ("minecraft:white_wool", 1)],
            Self::Chicken => &[("minecraft:chicken", 1), ("minecraft:feather", 1)],
            Self::Rabbit => &[("minecraft:rabbit", 1), ("minecraft:rabbit_hide", 1)],
            Self::Wolf | Self::Cat | Self::Villager => &[],
            Self::IronGolem => &[("minecraft:iron_ingot", 2), ("minecraft:poppy", 1)],
        }
    }
}

/// Vanilla despawn distance: mobs farther than this from every player in
/// their dimension are removed by [`EntityManager::despawn_far_mobs`].
pub const MOB_DESPAWN_RADIUS: f64 = 128.0;

/// Vanilla hurt-immunity window (ticks) after a landed hit: further hits
/// are absorbed unless they exceed the last hit's damage, which replaces
/// it (full stronger hit lands and restarts the window).
pub const HURT_IMMUNITY_TICKS: u16 = 10;

/// Active mob instance in the world.
#[derive(Debug, Clone)]
pub struct MobEntity {
    /// Server-assigned entity ID.
    pub entity_id: i32,
    /// Unique entity UUID.
    pub uuid: Uuid,
    /// Mob archetype.
    pub kind: MobKind,
    /// Dimension containing this mob.
    pub dimension: DimensionId,
    /// Persistent position, velocity, and orientation.
    pub body: SmoothMobBody,
    /// Priority goals for this mob's archetype.
    goals: GoalSelector,
    /// Current health points.
    pub hp: f32,
    /// Internal wander direction timer.
    pub wander_ticks: u16,
    /// Current wander yaw in radians.
    pub wander_angle: f64,
    /// Remaining panic-flee ticks after taking damage (for passive mobs).
    pub flee_ticks: u16,
    /// Remaining breeding love-mode ticks (`> 0` when fed).
    pub love_ticks: u16,
    /// Remaining cooldown ticks before this mob can breed again.
    pub breed_cooldown: u16,
    /// Whether this mob is currently a baby.
    pub baby: bool,
    /// Age counter in ticks (`-24000..0` while growing up).
    pub age_ticks: i32,
    /// Remaining creeper fuse ticks, clamped to 30.
    pub creeper_fuse: u8,
    /// Remaining Enderman anger ticks.
    pub anger_ticks: u16,
    /// Consecutive chase ticks without meaningful movement.
    pub stuck_ticks: u16,
    /// Idle standing/grazing ticks for passive mobs.
    pub idle_pause_ticks: u16,
    /// Deferred Enderman escape teleport (for projectile hits).
    pub teleport_pending: bool,
    /// Remaining fire ticks.
    pub fire_ticks: u16,
    /// Remaining vanilla hurt-immunity ticks (`10` after a landed hit;
    /// hits not exceeding `last_damage` are absorbed while this runs).
    pub hurt_immunity_ticks: u16,
    /// Damage of the last landed hit, for the immunity comparison.
    pub last_damage: f32,
    /// Explicitly permanent mob (`PersistenceRequired`); never despawns.
    pub persistent: bool,
    /// Has a custom name; never despawns.
    pub named: bool,
    /// Is tamed; never despawns.
    pub tamed: bool,
}

impl MobEntity {
    /// Whether natural despawn must never remove this mob: explicit
    /// persistence flags (`named`/`tamed`/`persistent`) or villager
    /// kind (villagers are permanent residents, not natural spawns).
    #[must_use]
    pub const fn despawn_exempt(&self) -> bool {
        self.persistent || self.named || self.tamed || matches!(self.kind, MobKind::Villager)
    }
}

/// Player information used by live mob targeting and temptation goals.
#[derive(Debug, Clone)]
#[allow(missing_docs)]
pub struct MobPlayerTarget {
    pub entity_id: i32,
    pub dimension: DimensionId,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub can_be_targeted: bool,
    pub yaw: f32,
    pub pitch: f32,
    /// Resolved once per tick by the caller (item-name lookup + food
    /// classification), so no per-tick name String is allocated.
    pub held_item_is_breeding_food: bool,
}

/// Supported projectile archetypes.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectileKind {
    /// Fired arrow (`entity_type = 4`, base damage `6.0`).
    Arrow,
    /// Thrown snowball (`entity_type = 123`, base damage `1.0`).
    Snowball,
}

#[cfg_attr(not(test), allow(dead_code))]
impl ProjectileKind {
    /// Minecraft 26.3 entity type registry ID from `entities`.
    #[must_use]
    pub const fn entity_type_id_with(self, entities: &EntityIds) -> i32 {
        match self {
            Self::Arrow => entities.arrow,
            Self::Snowball => entities.snowball,
        }
    }

    /// Damage dealt on direct hit.
    #[must_use]
    pub const fn damage(self) -> f32 {
        match self {
            Self::Arrow => 6.0,
            Self::Snowball => 1.0,
        }
    }

    /// Gravity per tick, matching
    /// `crate::gameplay::effects_and_projectiles::ProjectileKind` for the
    /// kinds both enums share (arrows fall faster than snowballs).
    #[must_use]
    pub const fn gravity(self) -> f64 {
        match self {
            Self::Arrow => 0.05,
            Self::Snowball => 0.03,
        }
    }

    /// Air-drag multiplier applied per tick (all axes).
    #[must_use]
    pub const fn drag(self) -> f64 {
        match self {
            Self::Arrow | Self::Snowball => 0.99,
        }
    }
}

/// Active projectile entity in flight.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone)]
pub struct ProjectileEntity {
    /// Server-assigned entity ID.
    pub entity_id: i32,
    /// Unique entity UUID.
    pub uuid: Uuid,
    /// Projectile archetype.
    pub kind: ProjectileKind,
    /// Shooter entity ID (excluded from self-hit).
    pub shooter_entity_id: i32,
    /// Dimension containing this projectile.
    pub dimension: DimensionId,
    /// World X coordinate.
    pub x: f64,
    /// World Y coordinate.
    pub y: f64,
    /// World Z coordinate.
    pub z: f64,
    /// Velocity X (blocks/tick).
    pub vx: f64,
    /// Velocity Y (blocks/tick).
    pub vy: f64,
    /// Velocity Z (blocks/tick).
    pub vz: f64,
    /// Ticks alive.
    pub age_ticks: u16,
}

#[cfg_attr(not(test), allow(dead_code))]
impl ProjectileEntity {
    /// Builds a [`SpawnEntity`] packet for this projectile using `entities`.
    #[must_use]
    pub fn to_spawn_packet_with(&self, entities: &EntityIds) -> SpawnEntity {
        SpawnEntity {
            entity_id: VarInt(self.entity_id),
            uuid: self.uuid,
            entity_type: VarInt(self.kind.entity_type_id_with(entities)),
            x: self.x,
            y: self.y,
            z: self.z,
            velocity: rad_core::types::LpVec3::new(self.vx, self.vy, self.vz),
            pitch: 0,
            yaw: 0,
            head_yaw: 0,
            data: VarInt(self.shooter_entity_id),
        }
    }
}

impl std::ops::Deref for MobEntity {
    type Target = SmoothMobBody;

    fn deref(&self) -> &Self::Target {
        &self.body
    }
}

impl std::ops::DerefMut for MobEntity {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.body
    }
}

impl MobEntity {
    /// Builds a [`SpawnEntity`] packet for this mob using `entities`.
    #[must_use]
    pub fn to_spawn_packet_with(&self, entities: &EntityIds) -> SpawnEntity {
        SpawnEntity {
            entity_id: VarInt(self.entity_id),
            uuid: self.uuid,
            entity_type: VarInt(self.kind.entity_type_id_with(entities)),
            x: self.x,
            y: self.y,
            z: self.z,
            velocity: rad_core::types::LpVec3::new(self.vx, self.vy, self.vz),
            pitch: degrees_to_angle_byte(self.pitch),
            yaw: degrees_to_angle_byte(self.yaw),
            head_yaw: degrees_to_angle_byte(self.yaw),
            data: VarInt(0),
        }
    }

    fn chunk_coords(&self) -> (DimensionId, i32, i32) {
        (
            self.dimension,
            (self.x.floor() as i32).div_euclid(16),
            (self.z.floor() as i32).div_euclid(16),
        )
    }
}

/// Outcome of damaging a mob.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MobDamageOutcome {
    /// Remaining HP after damage.
    pub remaining_hp: f32,
    /// Whether the mob died from this hit.
    pub killed: bool,
    /// Knockback velocity X in `1/8000` units.
    pub knockback_vx: i16,
    /// Knockback velocity Y in `1/8000` units.
    pub knockback_vy: i16,
    /// Knockback velocity Z in `1/8000` units.
    pub knockback_vz: i16,
}

/// Events emitted by [`EntityManager::tick`] for network broadcast.
#[derive(Debug, Clone, PartialEq)]
#[allow(missing_docs)]
pub enum MobTickEvent {
    /// Mob moved and rotated.
    Moved {
        /// Dimension of the mob.
        dimension: DimensionId,
        /// Mob entity ID.
        entity_id: i32,
        /// Delta X in `1/4096` block units.
        dx: i16,
        /// Delta Y in `1/4096` block units.
        dy: i16,
        /// Delta Z in `1/4096` block units.
        dz: i16,
        /// Quantized yaw byte.
        yaw: i8,
        /// Quantized pitch byte.
        pitch: i8,
        /// Whether mob is on ground.
        on_ground: bool,
    },
    /// Hostile mob or projectile attacked a survival player.
    AttackedPlayer {
        /// Dimension of the attack.
        dimension: DimensionId,
        /// Target player entity ID.
        player_entity_id: i32,
        /// Damage dealt in half-hearts.
        damage: f32,
        /// Knockback X in blocks/tick.
        knockback_x: f64,
        /// Knockback Z in blocks/tick.
        knockback_z: f64,
        /// Attack yaw for hurt animation.
        yaw: f32,
    },
    /// A skeleton released an arrow.
    ShotArrow {
        /// Dimension containing the shooter.
        dimension: DimensionId,
        /// Entity that fired the arrow.
        shooter: i32,
        /// Initial arrow coordinates.
        position: [f64; 3],
        /// Initial arrow velocity.
        velocity: [f64; 3],
    },
    /// Projectile moved along its trajectory.
    ProjectileMoved {
        /// Dimension of the projectile.
        dimension: DimensionId,
        /// Projectile entity ID.
        entity_id: i32,
        /// Delta X in `1/4096` block units.
        dx: i16,
        /// Delta Y in `1/4096` block units.
        dy: i16,
        /// Delta Z in `1/4096` block units.
        dz: i16,
    },
    /// Projectile impacted or expired and was removed.
    ProjectileDespawned {
        /// Dimension of the projectile.
        dimension: DimensionId,
        /// Projectile entity ID.
        entity_id: i32,
    },
    /// Mob took damage (e.g. from a projectile).
    MobDamaged {
        /// Dimension of the mob.
        dimension: DimensionId,
        /// Mob entity ID.
        entity_id: i32,
        /// Knockback velocity X in `1/8000` units.
        knockback_vx: i16,
        /// Knockback velocity Y in `1/8000` units.
        knockback_vy: i16,
        /// Knockback velocity Z in `1/8000` units.
        knockback_vz: i16,
    },
    /// Mob died and was removed. Carries the death context so the network
    /// layer can spawn [`MobKind::death_loot`] drops at the corpse.
    MobKilled {
        /// Dimension of the mob.
        dimension: DimensionId,
        /// Mob entity ID.
        entity_id: i32,
        /// Species of the dead mob (loot table key).
        kind: MobKind,
        /// World X coordinate at death.
        x: f64,
        /// World Y coordinate at death.
        y: f64,
        /// World Z coordinate at death.
        z: f64,
    },
    /// Creeper fuse metadata changed.
    CreeperSwell {
        dimension: DimensionId,
        entity_id: i32,
        swell: bool,
    },
    /// Creeper detonated and was removed from the world.
    CreeperDetonated {
        dimension: DimensionId,
        entity_id: i32,
        x: f64,
        y: f64,
        z: f64,
        mob_griefing: bool,
    },
    /// Enderman teleported to a safe destination.
    Teleported {
        dimension: DimensionId,
        entity_id: i32,
        x: f64,
        y: f64,
        z: f64,
    },
    /// Updates entity metadata (e.g. fire state).
    SetEntityMetadata {
        dimension: DimensionId,
        entity_id: i32,
        entries: Vec<MetadataEntry>,
    },
    /// Dropped item moved during physics simulation.
    ItemMoved {
        /// Dimension of the dropped item.
        dimension: DimensionId,
        /// Dropped item entity ID.
        entity_id: i32,
        /// Absolute X coordinate after movement.
        x: f64,
        /// Absolute Y coordinate after movement.
        y: f64,
        /// Absolute Z coordinate after movement.
        z: f64,
        /// Delta X in `1/4096` blocks.
        dx: i16,
        /// Delta Y in `1/4096` blocks.
        dy: i16,
        /// Delta Z in `1/4096` blocks.
        dz: i16,
        /// Whether the item is resting on ground.
        on_ground: bool,
    },
    /// Two compatible dropped item stacks merged into one entity.
    ItemMerged {
        /// Dimension of both items.
        dimension: DimensionId,
        /// Surviving entity ID whose stack count increased.
        kept_entity_id: i32,
        /// Removed entity ID that was absorbed.
        removed_entity_id: i32,
        /// Updated stack of the surviving entity.
        stack: ItemStack,
    },
    /// Dropped item expired (`age_ticks >= 6000`) and despawned.
    ItemDespawned {
        /// Dimension of the dropped item.
        dimension: DimensionId,
        /// Despawned entity ID.
        entity_id: i32,
    },
}

/// Active dropped item entity (`minecraft:item`, type ID `72`).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DroppedItemEntity {
    /// Server-assigned entity ID.
    pub entity_id: i32,
    /// Unique entity UUID.
    pub uuid: Uuid,
    /// Dimension containing this dropped item.
    pub dimension: DimensionId,
    /// World X coordinate.
    pub x: f64,
    /// World Y coordinate.
    pub y: f64,
    /// World Z coordinate.
    pub z: f64,
    /// Velocity X in blocks/tick.
    pub vx: f64,
    /// Velocity Y in blocks/tick.
    pub vy: f64,
    /// Velocity Z in blocks/tick.
    pub vz: f64,
    /// Item stack (ID, count, and component patches).
    pub stack: ItemStack,
    /// Remaining ticks before any player can pick up this item (`40` on player throw, `10` on block/mob drop).
    pub pickup_delay_ticks: u16,
    /// Ticks lived in loaded simulation chunks (despawns at `6000`).
    pub age_ticks: u16,
    /// Whether this item is currently resting on a solid surface.
    pub on_ground: bool,
}

impl DroppedItemEntity {
    /// Chunk coordinates `(cx, cz)` containing this item.
    #[must_use]
    pub fn chunk_coords(&self) -> (DimensionId, i32, i32) {
        (
            self.dimension,
            (self.x.floor() as i32).div_euclid(16),
            (self.z.floor() as i32).div_euclid(16),
        )
    }

    /// Builds a clientbound `SpawnEntity` packet for `minecraft:item` using `entities`.
    #[must_use]
    pub fn to_spawn_packet_with(&self, entities: &EntityIds) -> SpawnEntity {
        SpawnEntity {
            entity_id: VarInt(self.entity_id),
            uuid: self.uuid,
            entity_type: VarInt(entities.item),
            x: self.x,
            y: self.y,
            z: self.z,
            velocity: LpVec3::new(self.vx, self.vy, self.vz),
            pitch: 0,
            yaw: 0,
            head_yaw: 0,
            data: VarInt(0),
        }
    }

    /// Builds a clientbound `SetEntityData` packet carrying `ItemEntity.DATA_ITEM` (index `8`).
    #[must_use]
    pub fn to_metadata_packet(&self) -> SetEntityData {
        SetEntityData {
            entity_id: VarInt(self.entity_id),
            entries: vec![MetadataEntry {
                index: 8,
                value: MetadataValue::ItemStack(self.stack.clone()),
            }],
        }
    }
}

/// Solid-cell predicate for mob pathfinding/smoothing, matching the
/// closures the tick previously built inline (outside the simulation
/// area counts as solid; water counts as solid for ground walkers).
fn mob_solid_predicate<'a>(
    world: &'a WorldState,
    area: &'a SimulationArea,
    dim: DimensionId,
) -> impl FnMut(i32, i32, i32) -> bool + 'a {
    let regs = std::sync::Arc::clone(world.registries());
    move |x, y, z| {
        if !area.contains_block(dim, x, z) {
            return true;
        }
        world
            .cached_block_in(dim, x, y, z)
            .and_then(|state| {
                if crate::registries::state_in_entry(&regs.blocks.water, state) {
                    Some(true)
                } else {
                    crate::world::physics::is_solid_block_with(state, regs.provider().as_ref())
                }
            })
            .unwrap_or(true)
    }
}

/// Water-cell predicate for mob pathfinding/smoothing.
fn mob_water_predicate<'a>(
    world: &'a WorldState,
    dim: DimensionId,
) -> impl FnMut(i32, i32, i32) -> bool + 'a {
    let regs = std::sync::Arc::clone(world.registries());
    move |x, y, z| {
        world
            .cached_block_in(dim, x, y, z)
            .is_some_and(|state| crate::registries::state_in_entry(&regs.blocks.water, state))
    }
}

/// Spatial-indexed mob, projectile, and dropped item manager.
#[derive(Debug, Default)]
pub struct EntityManager {
    tick_number: u64,
    mobs: FxHashMap<i32, MobEntity>,
    mob_paths: FxHashMap<i32, MobPath>,
    chunk_buckets: FxHashMap<(DimensionId, i32, i32), Vec<i32>>,
    projectiles: FxHashMap<i32, ProjectileEntity>,
    dropped_items: FxHashMap<i32, DroppedItemEntity>,
    /// Spatial mirror of `dropped_items`, keyed like `chunk_buckets`.
    /// Invariant: every live dropped item appears in exactly the bucket for
    /// its current chunk (maintained at spawn/insert/remove/merge/physics
    /// chunk-crossing sites, mirroring the mob buckets).
    dropped_chunk_buckets: FxHashMap<(DimensionId, i32, i32), Vec<i32>>,
    /// Chunks that held entities at some point during this process. Saves use it to
    /// distinguish "entities were removed" from "chunk was never loaded".
    session_chunks: FxHashSet<(DimensionId, i32, i32)>,
    /// One-shot loot sites whose item was already removed (picked up or
    /// despawned), so they must never materialise again. Persisted in the
    /// entities manifest (see [`LootSiteKey`]); the End Ship elytra is the
    /// first consumer.
    loot_taken: std::collections::BTreeSet<LootSiteKey>,
    /// Live dropped items tagged as one-shot loot: entity ID → site. When the
    /// item leaves the world (pickup/despawn/merge) its site is moved into
    /// [`Self::loot_taken`].
    one_shot_items: FxHashMap<i32, LootSiteKey>,
    /// Reusable A* working memory for mob path searches (no per-call
    /// allocation once warmed up). Taken out for the duration of a tick so
    /// the search does not borrow the manager while mobs are borrowed.
    path_scratch: PathScratch,
}

/// Pushes `entity_id` into `chunk`'s bucket unless already present (duplicate
/// spawns/inserts of the same ID must not duplicate bucket entries).
fn bucket_push(
    buckets: &mut FxHashMap<(DimensionId, i32, i32), Vec<i32>>,
    chunk: (DimensionId, i32, i32),
    entity_id: i32,
) {
    let bucket = buckets.entry(chunk).or_default();
    if !bucket.contains(&entity_id) {
        bucket.push(entity_id);
    }
}

/// Removes `entity_id` from `chunk`'s bucket. Returns `true` if it was there.
fn bucket_remove(
    buckets: &mut FxHashMap<(DimensionId, i32, i32), Vec<i32>>,
    chunk: (DimensionId, i32, i32),
    entity_id: i32,
) -> bool {
    let Some(bucket) = buckets.get_mut(&chunk) else {
        return false;
    };
    let before = bucket.len();
    bucket.retain(|&id| id != entity_id);
    let removed = bucket.len() != before;
    if bucket.is_empty() {
        buckets.remove(&chunk);
    }
    removed
}

/// Removes `entity_id` from whichever bucket holds it (fallback when the
/// caller's chunk snapshot disagrees with the indexed chunk, e.g. a mob that
/// crossed a chunk boundary in the same tick it died).
fn bucket_remove_anywhere(
    buckets: &mut FxHashMap<(DimensionId, i32, i32), Vec<i32>>,
    entity_id: i32,
) -> bool {
    let mut removed = false;
    buckets.retain(|_, ids| {
        let before = ids.len();
        ids.retain(|&id| id != entity_id);
        removed |= ids.len() != before;
        !ids.is_empty()
    });
    removed
}

/// Sorted, de-duplicated entity IDs indexed in buckets whose chunk lies in
/// `area`. Sorting makes tick order deterministic (lowest ID first); the
/// previous `HashMap::values_mut` order was already nondeterministic, so no
/// observable ordering contract changes.
fn bucket_candidate_ids(
    buckets: &FxHashMap<(DimensionId, i32, i32), Vec<i32>>,
    area: &SimulationArea,
) -> Vec<i32> {
    let mut ids: Vec<i32> = buckets
        .iter()
        .filter(|(chunk, _)| area.contains_chunk(chunk.0, chunk.1, chunk.2))
        .flat_map(|(_, ids)| ids.iter().copied())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

impl EntityManager {
    /// Creates an empty [`EntityManager`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Removes a mob's bucket entry (from `chunk`, falling back to any
    /// bucket) and its cached path. Pair with removing the `mobs` record.
    fn remove_mob_from_index(&mut self, entity_id: i32, chunk: (DimensionId, i32, i32)) {
        if !bucket_remove(&mut self.chunk_buckets, chunk, entity_id) {
            bucket_remove_anywhere(&mut self.chunk_buckets, entity_id);
        }
        self.mob_paths.remove(&entity_id);
    }

    /// Removes a dropped item's bucket entry (from `chunk`, falling back to
    /// any bucket). Pair with removing the `dropped_items` record.
    fn remove_dropped_from_index(&mut self, entity_id: i32, chunk: (DimensionId, i32, i32)) {
        if !bucket_remove(&mut self.dropped_chunk_buckets, chunk, entity_id) {
            bucket_remove_anywhere(&mut self.dropped_chunk_buckets, entity_id);
        }
    }

    /// If `entity_id` is being re-spawned/re-inserted over a live mob record,
    /// drop the old record's bucket entry and path first, so the index never
    /// holds the ID under its previous chunk.
    fn detach_existing_mob(&mut self, entity_id: i32) {
        if let Some(old) = self.mobs.get(&entity_id) {
            let old_chunk = old.chunk_coords();
            self.remove_mob_from_index(entity_id, old_chunk);
        }
    }

    /// Dropped-item counterpart of [`Self::detach_existing_mob`].
    ///
    /// A re-spawned ID starts a new item, so any one-shot loot tag of the old
    /// record is dropped (the old item is not "taken" by being replaced).
    fn detach_existing_dropped(&mut self, entity_id: i32) {
        if let Some(old) = self.dropped_items.get(&entity_id) {
            let old_chunk = old.chunk_coords();
            self.remove_dropped_from_index(entity_id, old_chunk);
        }
        self.one_shot_items.remove(&entity_id);
    }

    /// Number of active mobs.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn len(&self) -> usize {
        self.mobs.len()
    }

    /// Returns `true` if there are no active mobs.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.mobs.is_empty()
    }

    /// Spawns a mob with the given `entity_id` at `(x, y, z)` in `dimension`.
    pub fn spawn_mob_in(
        &mut self,
        dimension: DimensionId,
        entity_id: i32,
        kind: MobKind,
        x: f64,
        y: f64,
        z: f64,
    ) -> &MobEntity {
        let mob = MobEntity {
            entity_id,
            uuid: Uuid::new_v3(&Uuid::NAMESPACE_OID, &entity_id.to_be_bytes()),
            kind,
            dimension,
            body: SmoothMobBody::new(x, y, z),
            goals: GoalSelector::for_archetype(kind.archetype()),
            hp: kind.max_hp(),
            wander_ticks: if kind.is_hostile() {
                0
            } else {
                let mut rng = crate::world::ai::MobRng::new(entity_id, 0, self.tick_number);
                crate::world::ai::DesyncTimers::new(&mut rng).wander_cooldown
            },
            wander_angle: if kind.is_hostile() {
                0.0
            } else {
                f64::from(entity_id.unsigned_abs() % 360).to_radians()
            },
            flee_ticks: 0,
            love_ticks: 0,
            breed_cooldown: 0,
            baby: false,
            age_ticks: 0,
            creeper_fuse: 0,
            anger_ticks: 0,
            stuck_ticks: 0,
            idle_pause_ticks: if kind.is_hostile() {
                0
            } else {
                let mut rng = crate::world::ai::MobRng::new(entity_id, 0, self.tick_number);
                crate::world::ai::DesyncTimers::new(&mut rng).idle_pause_ticks
            },
            teleport_pending: false,
            fire_ticks: 0,
            hurt_immunity_ticks: 0,
            last_damage: 0.0,
            persistent: false,
            named: false,
            tamed: false,
        };
        let chunk = mob.chunk_coords();
        self.session_chunks.insert(chunk);
        self.detach_existing_mob(entity_id);
        bucket_push(&mut self.chunk_buckets, chunk, entity_id);
        self.mobs.insert(entity_id, mob);
        &self.mobs[&entity_id]
    }

    /// Spawns a mob in Overworld (convenience wrapper).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn spawn_mob(
        &mut self,
        entity_id: i32,
        kind: MobKind,
        x: f64,
        y: f64,
        z: f64,
    ) -> &MobEntity {
        self.spawn_mob_in(DimensionId::Overworld, entity_id, kind, x, y, z)
    }

    /// Feeds a passive mob with `item_name`, entering love mode if eligible. Returns `true` if consumed.
    pub fn try_feed_mob(&mut self, entity_id: i32, item_name: &str) -> bool {
        let Some(mob) = self.mobs.get_mut(&entity_id) else {
            return false;
        };
        if mob.baby
            || mob.breed_cooldown > 0
            || mob.love_ticks > 0
            || !mob.kind.accepts_breeding_item(item_name)
        {
            return false;
        }
        mob.love_ticks = 600;
        true
    }

    /// Pairs nearby in-love mobs of the same species and spawns baby mobs, returning spawned metadata.
    #[allow(clippy::type_complexity)]
    pub fn step_breeding(
        &mut self,
        mut alloc_entity_id: impl FnMut() -> i32,
    ) -> Vec<(DimensionId, i32, Uuid, MobKind, f64, f64, f64)> {
        let candidates: Vec<(i32, DimensionId, MobKind, f64, f64, f64)> = self
            .mobs
            .values()
            .filter(|m| !m.baby && m.love_ticks > 0 && m.breed_cooldown == 0)
            .map(|m| (m.entity_id, m.dimension, m.kind, m.x, m.y, m.z))
            .collect();
        if candidates.len() < 2 {
            return Vec::new();
        }
        let mut paired = std::collections::HashSet::new();
        let mut spawned = Vec::new();
        for i in 0..candidates.len() {
            let (id_a, dim_a, kind_a, ax, ay, az) = candidates[i];
            if paired.contains(&id_a) {
                continue;
            }
            for &(id_b, dim_b, kind_b, bx, by, bz) in &candidates[i + 1..] {
                if paired.contains(&id_b) || dim_a != dim_b || kind_a != kind_b {
                    continue;
                }
                let dx = ax - bx;
                let dy = ay - by;
                let dz = az - bz;
                if dx * dx + dy * dy + dz * dz <= 3.5 * 3.5 {
                    paired.insert(id_a);
                    paired.insert(id_b);
                    if let Some(a) = self.mobs.get_mut(&id_a) {
                        a.love_ticks = 0;
                        a.breed_cooldown = 6000;
                    }
                    if let Some(b) = self.mobs.get_mut(&id_b) {
                        b.love_ticks = 0;
                        b.breed_cooldown = 6000;
                    }
                    let cx = (ax + bx) * 0.5;
                    let cy = (ay + by) * 0.5;
                    let cz = (az + bz) * 0.5;
                    let child_id = alloc_entity_id();
                    let child = self.spawn_mob_in(dim_a, child_id, kind_a, cx, cy, cz);
                    let child_uuid = child.uuid;
                    if let Some(cm) = self.mobs.get_mut(&child_id) {
                        cm.baby = true;
                        cm.age_ticks = -24_000;
                    }
                    spawned.push((dim_a, child_id, child_uuid, kind_a, cx, cy, cz));
                    break;
                }
            }
        }
        spawned
    }

    /// Attempts a single natural mob spawn `24..=34` blocks from `(px, pz)`
    /// in `dim`, using the single canonical rule set in
    /// `crate::world::ai::evaluate_natural_spawn` (spec §4.4):
    ///
    /// - the candidate cell is picked deterministically from `tick_num`
    ///   (ring distance unified onto the vanilla `24..=128` sphere; the
    ///   old `18..=28` ring conflicted with the sphere),
    /// - light comes from **stored** chunk light (`ChunkLightStorage`
    ///   via `WorldState::stored_light`, populating it first when absent
    ///   or stale); the fabricated packet-time sample (night `0` / day
    ///   sky `15`, block `0`) is used only when no stored light can be
    ///   obtained for the cell. Previously this fabricated light for
    ///   every attempt, so torches never actually gated spawns,
    /// - dimension/category/cap gates come from the canonical evaluation
    ///   (per-category caps plus the overall `max_mobs` config cap),
    ///   replacing the old local `16`-in-48-blocks heuristic,
    /// - peaceful difficulty never rolls monsters; at night with no
    ///   block light a monster is rolled, in bright stored light a
    ///   passive is rolled, and in dim light (effective `1..=8`) neither
    ///   category spawns.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    pub fn try_natural_spawn(
        &mut self,
        world: &mut WorldState,
        provider: &dyn rad_core::registry_provider::RegistryProvider,
        dim: DimensionId,
        px: f64,
        pz: f64,
        tick_num: u64,
        is_night: bool,
        difficulty: u8,
        max_mobs: usize,
        mut alloc_entity_id: impl FnMut() -> i32,
    ) -> Option<(DimensionId, i32, Uuid, MobKind, f64, f64, f64)> {
        if self.mobs.len() >= max_mobs {
            return None;
        }

        let hash = tick_num.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(17);
        let angle = ((hash & 0xFFFF) as f64 / 65535.0) * std::f64::consts::TAU;
        let dist = 24.0 + (((hash >> 16) & 0xFF) as f64 / 255.0) * 10.0;
        let sx = (px + angle.cos() * dist).floor() + 0.5;
        let sz = (pz + angle.sin() * dist).floor() + 0.5;
        let bx = sx.floor() as i32;
        let bz = sz.floor() as i32;

        // Find highest solid block with 2 air blocks above it.
        let mut spawn_y = None;
        for y in ((dim.min_y() + 1)..=160).rev() {
            let ground = world.get_block_in(dim, bx, y, bz);
            let above1 = world.get_block_in(dim, bx, y + 1, bz);
            let above2 = world.get_block_in(dim, bx, y + 2, bz);
            if ground != 0
                && provider.block_by_state(ground).is_some_and(|b| {
                    !matches!(
                        b.name.as_str(),
                        "minecraft:air" | "minecraft:water" | "minecraft:lava"
                    )
                })
                && above1 == 0
                && above2 == 0
            {
                spawn_y = Some(f64::from(y + 1));
                break;
            }
        }
        let sy = spawn_y?;
        let feet_y = sy.floor() as i32;

        // Stored light at the feet cell. `ensure_chunk_light` populates
        // storage (seeded from preserved vanilla light or computed) when
        // absent/stale; only if that still yields nothing do we fall back
        // to the fabricated packet-time sample.
        let light = {
            let cx = bx.div_euclid(16);
            let cz = bz.div_euclid(16);
            let sample = |storage: &crate::world::sim::lighting_and_growth::ChunkLightStorage| {
                SpawnLightSample {
                    sky: storage.get_sky(
                        bx.rem_euclid(16) as usize,
                        feet_y,
                        bz.rem_euclid(16) as usize,
                    ),
                    block: storage.get_block_light(
                        bx.rem_euclid(16) as usize,
                        feet_y,
                        bz.rem_euclid(16) as usize,
                    ),
                }
            };
            match world.stored_light(dim, cx, cz) {
                Some(storage) => sample(storage),
                None => {
                    let storage = world.ensure_chunk_light(dim, cx, cz);
                    if storage.is_valid() {
                        sample(storage)
                    } else if is_night {
                        SpawnLightSample { sky: 0, block: 0 }
                    } else {
                        SpawnLightSample { sky: 15, block: 0 }
                    }
                }
            }
        };

        let total_count = self.mobs.len();
        let count_category = |category: MobCategory| {
            self.mobs
                .values()
                .filter(|m| m.dimension == dim && m.kind.spawn_category() == category)
                .count()
        };
        let evaluation = |category: MobCategory| SpawnEvaluation {
            category,
            dimension: dim,
            light,
            daytime: !is_night,
            category_count: count_category(category),
            total_count,
            total_cap: max_mobs,
            nearest_player_dist: dist,
        };

        let kind = if difficulty > 0
            && evaluate_natural_spawn(&evaluation(MobCategory::Monster)).is_ok()
        {
            match (hash >> 24) % 4 {
                0 => MobKind::Zombie,
                1 => MobKind::Skeleton,
                2 => MobKind::Spider,
                _ => MobKind::Creeper,
            }
        } else if evaluate_natural_spawn(&evaluation(MobCategory::Creature)).is_ok() {
            match (hash >> 24) % 4 {
                0 => MobKind::Pig,
                1 => MobKind::Cow,
                2 => MobKind::Sheep,
                _ => MobKind::Chicken,
            }
        } else {
            return None;
        };
        let eid = alloc_entity_id();
        let mob = self.spawn_mob_in(dim, eid, kind, sx, sy, sz);
        Some((dim, eid, mob.uuid, kind, sx, sy, sz))
    }

    /// Spawns a projectile with `entity_id` in `dimension` at `pos` and velocity `vel`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn spawn_projectile_in(
        &mut self,
        dimension: DimensionId,
        entity_id: i32,
        kind: ProjectileKind,
        shooter_entity_id: i32,
        pos: [f64; 3],
        vel: [f64; 3],
    ) -> &ProjectileEntity {
        let proj = ProjectileEntity {
            entity_id,
            uuid: Uuid::new_v3(&Uuid::NAMESPACE_OID, &entity_id.to_be_bytes()),
            kind,
            shooter_entity_id,
            dimension,
            x: pos[0],
            y: pos[1],
            z: pos[2],
            vx: vel[0],
            vy: vel[1],
            vz: vel[2],
            age_ticks: 0,
        };
        self.projectiles.insert(entity_id, proj);
        &self.projectiles[&entity_id]
    }

    /// Spawns a projectile in Overworld (convenience wrapper).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn spawn_projectile(
        &mut self,
        entity_id: i32,
        kind: ProjectileKind,
        shooter_entity_id: i32,
        pos: [f64; 3],
        vel: [f64; 3],
    ) -> &ProjectileEntity {
        self.spawn_projectile_in(
            DimensionId::Overworld,
            entity_id,
            kind,
            shooter_entity_id,
            pos,
            vel,
        )
    }

    /// Number of active projectiles.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn projectile_count(&self) -> usize {
        self.projectiles.len()
    }

    /// Spawns a dropped item entity in `dimension` at `pos` with velocity `vel`.
    /// Returns `None` if `stack` is empty or invalid.
    pub fn spawn_dropped_item_in(
        &mut self,
        dimension: DimensionId,
        entity_id: i32,
        pos: [f64; 3],
        vel: [f64; 3],
        stack: ItemStack,
        pickup_delay_ticks: u16,
    ) -> Option<&DroppedItemEntity> {
        if stack.item_id <= 0 || stack.count <= 0 {
            return None;
        }
        let item = DroppedItemEntity {
            entity_id,
            uuid: Uuid::new_v3(&Uuid::NAMESPACE_OID, &entity_id.to_be_bytes()),
            dimension,
            x: pos[0],
            y: pos[1],
            z: pos[2],
            vx: vel[0],
            vy: vel[1],
            vz: vel[2],
            stack,
            pickup_delay_ticks,
            age_ticks: 0,
            on_ground: false,
        };
        let chunk = (
            dimension,
            (pos[0].floor() as i32).div_euclid(16),
            (pos[2].floor() as i32).div_euclid(16),
        );
        self.detach_existing_dropped(entity_id);
        bucket_push(&mut self.dropped_chunk_buckets, chunk, entity_id);
        self.dropped_items.insert(entity_id, item);
        self.session_chunks.insert(chunk);
        self.dropped_items.get(&entity_id)
    }

    /// Inserts a pre-built/restored [`DroppedItemEntity`] (used on world load).
    pub fn insert_dropped_item(&mut self, item: DroppedItemEntity) {
        if item.stack.item_id > 0 && item.stack.count > 0 {
            let chunk = item.chunk_coords();
            self.session_chunks.insert(chunk);
            self.detach_existing_dropped(item.entity_id);
            bucket_push(&mut self.dropped_chunk_buckets, chunk, item.entity_id);
            self.dropped_items.insert(item.entity_id, item);
        }
    }

    /// Inserts a pre-built/restored [`MobEntity`] (used on world load).
    pub fn insert_mob(&mut self, mob: MobEntity) {
        if mob.hp > 0.0 {
            let chunk = (
                mob.dimension,
                (mob.x.floor() as i32).div_euclid(16),
                (mob.z.floor() as i32).div_euclid(16),
            );
            self.session_chunks.insert(chunk);
            self.detach_existing_mob(mob.entity_id);
            bucket_push(&mut self.chunk_buckets, chunk, mob.entity_id);
            self.mobs.insert(mob.entity_id, mob);
        }
    }

    /// Number of active dropped item entities.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn dropped_item_count(&self) -> usize {
        self.dropped_items.len()
    }

    /// Iterates over all active dropped items.
    pub fn all_dropped_items(&self) -> impl Iterator<Item = &DroppedItemEntity> {
        self.dropped_items.values()
    }

    /// Iterates over active dropped items in `dimension`.
    pub fn dropped_items_in_dimension(
        &self,
        dimension: DimensionId,
    ) -> impl Iterator<Item = &DroppedItemEntity> {
        self.dropped_items
            .values()
            .filter(move |item| item.dimension == dimension)
    }

    /// Mutable reference to a dropped item by entity ID.
    ///
    /// Callers must not relocate the item or change its dimension through
    /// this reference: the spatial bucket index cannot observe such a move,
    /// so an item moved this way would stay indexed under its old chunk
    /// until a bucket-maintaining path (spawn/tick/remove) re-registers it.
    /// In-tree callers only mutate the stack (pickup).
    pub fn get_dropped_item_mut(&mut self, entity_id: i32) -> Option<&mut DroppedItemEntity> {
        self.dropped_items.get_mut(&entity_id)
    }

    /// Removes and returns a dropped item by entity ID, also dropping its
    /// spatial bucket entry.
    ///
    /// A tagged one-shot loot item (see [`Self::tag_one_shot_loot_item`])
    /// records its site as taken on removal, so the next session never
    /// materialises it again (this is the End Ship elytra once-only guard).
    pub fn remove_dropped_item(&mut self, entity_id: i32) -> Option<DroppedItemEntity> {
        let item = self.dropped_items.remove(&entity_id)?;
        if let Some(site) = self.one_shot_items.remove(&entity_id) {
            self.loot_taken.insert(site);
        }
        let chunk = item.chunk_coords();
        self.remove_dropped_from_index(entity_id, chunk);
        Some(item)
    }

    /// Tags live dropped item `entity_id` as the one-shot loot of `site`.
    ///
    /// Returns `false` (and records nothing) when the item does not exist.
    /// A later [`Self::remove_dropped_item`] of this ID marks `site` taken.
    pub fn tag_one_shot_loot_item(&mut self, entity_id: i32, site: LootSiteKey) -> bool {
        if !self.dropped_items.contains_key(&entity_id) {
            return false;
        }
        self.one_shot_items.insert(entity_id, site);
        true
    }

    /// Returns `true` when `site`'s one-shot loot was already consumed
    /// (this session or a previous one, via [`Self::adopt_loot_taken`]).
    #[must_use]
    pub fn is_loot_site_taken(&self, site: &LootSiteKey) -> bool {
        self.loot_taken.contains(site)
    }

    /// Marks `site` taken without a live item (e.g. item despawned off-screen
    /// before being tagged). Returns `true` if it was newly inserted.
    pub fn mark_loot_site_taken(&mut self, site: LootSiteKey) -> bool {
        self.loot_taken.insert(site)
    }

    /// Snapshot of taken one-shot loot sites, sorted for deterministic saves.
    #[must_use]
    pub fn loot_taken_sites(&self) -> Vec<LootSiteKey> {
        self.loot_taken.iter().cloned().collect()
    }

    /// Adopts taken one-shot loot sites persisted by an earlier session.
    pub fn adopt_loot_taken(&mut self, sites: impl IntoIterator<Item = LootSiteKey>) {
        self.loot_taken.extend(sites);
    }

    /// Loads taken one-shot loot sites from the world's entities manifest.
    ///
    /// Call once at startup so [`Self::is_loot_site_taken`] knows about
    /// sites consumed in earlier sessions.
    pub fn adopt_loot_taken_from_world(&mut self, world_dir: &std::path::Path) {
        let sites = read_persisted_loot_taken(world_dir);
        self.adopt_loot_taken(sites);
    }

    /// Returns all active mobs.
    pub fn all_mobs(&self) -> impl Iterator<Item = &MobEntity> {
        self.mobs.values()
    }

    /// Returns the chunks that held entities during this process. Saves use this to
    /// clean up records of removed entities without touching chunks never loaded.
    #[must_use]
    pub fn session_chunks(&self) -> Vec<(DimensionId, i32, i32)> {
        self.session_chunks.iter().copied().collect()
    }

    /// Chunks that currently hold at least one live mob or dropped item.
    /// Derived from the bucket indexes alone (both invariants are maintained
    /// at every insert/remove/move site).
    #[must_use]
    pub fn live_entity_chunks(&self) -> FxHashSet<(DimensionId, i32, i32)> {
        let mut live: FxHashSet<(DimensionId, i32, i32)> = self
            .chunk_buckets
            .iter()
            .filter(|(_, ids)| !ids.is_empty())
            .map(|(chunk, _)| *chunk)
            .collect();
        live.extend(
            self.dropped_chunk_buckets
                .iter()
                .filter(|(_, ids)| !ids.is_empty())
                .map(|(chunk, _)| *chunk),
        );
        live
    }

    /// Drops `session_chunks` entries for chunks that are neither loaded
    /// in the world cache (`loaded`) nor holding live entities (plan 7.1).
    ///
    /// Tradeoff: stale on-disk entity records of removed entities in an
    /// evicted, now-empty chunk are no longer cleared by the next save;
    /// they are left untouched until the chunk is loaded again (at which
    /// point inserts re-add it to `session_chunks`).
    pub fn prune_session_chunks(&mut self, loaded: &FxHashSet<(DimensionId, i32, i32)>) {
        let live = self.live_entity_chunks();
        self.session_chunks
            .retain(|chunk| loaded.contains(chunk) || live.contains(chunk));
    }

    /// Returns all active mobs in `dimension`.
    pub fn mobs_in_dimension(&self, dimension: DimensionId) -> impl Iterator<Item = &MobEntity> {
        self.mobs.values().filter(move |m| m.dimension == dimension)
    }

    /// Returns mob IDs currently tracked inside `(cx, cz)` in Overworld.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn mobs_in_chunk(&self, cx: i32, cz: i32) -> &[i32] {
        self.chunk_buckets
            .get(&(DimensionId::Overworld, cx, cz))
            .map_or(&[], Vec::as_slice)
    }

    /// Looks up a mob by `entity_id`.
    #[must_use]
    pub fn get(&self, entity_id: i32) -> Option<&MobEntity> {
        self.mobs.get(&entity_id)
    }

    /// Mutable mob lookup (server-side staging/admin paths).
    pub fn get_mut(&mut self, entity_id: i32) -> Option<&mut MobEntity> {
        self.mobs.get_mut(&entity_id)
    }

    /// Ticks elapsed in this manager (the entity-tick clock the net
    /// player attack cooldown paces against; advances with the world
    /// tick in production and with manual `step_world_tick` in tests).
    #[must_use]
    pub const fn tick_number(&self) -> u64 {
        self.tick_number
    }

    /// Applies melee damage and knockback to a mob, removing it if `hp <= 0`.
    ///
    /// Audit fixes over the previous version: non-positive/non-finite
    /// amounts are rejected, and knockback (including the upward pop)
    /// is scaled by `1 - knockback_resistance` for the mob kind.
    ///
    /// Vanilla hurt immunity: for [`HURT_IMMUNITY_TICKS`] after a landed
    /// hit, further hits are absorbed (`None`, no knockback) unless they
    /// exceed the last hit's damage — a stronger hit replaces it (full
    /// amount lands, window and `last_damage` restart). The net player
    /// attack path enforces its own attack cooldown (see
    /// `net::play`) so live combat paces hits by cooldown expiry instead
    /// of relying on same-tick packet spam landing every hit.
    pub fn damage_mob(
        &mut self,
        entity_id: i32,
        amount: f32,
        dir_x: f64,
        dir_z: f64,
    ) -> Option<MobDamageOutcome> {
        if !amount.is_finite() || amount <= 0.0 {
            return None;
        }
        let mob = self.mobs.get_mut(&entity_id)?;
        if mob.hurt_immunity_ticks > 0 && amount <= mob.last_damage {
            return None;
        }
        mob.hurt_immunity_ticks = HURT_IMMUNITY_TICKS;
        mob.last_damage = amount;
        mob.hp = (mob.hp - amount).max(0.0);
        if mob.kind == MobKind::Enderman {
            mob.anger_ticks = 1200;
        }

        let len = (dir_x * dir_x + dir_z * dir_z).sqrt().max(0.001);
        let nx = dir_x / len;
        let nz = dir_z / len;
        let kb_scale = 1.0 - mob.kind.knockback_resistance();
        mob.vx += nx * 0.35 * kb_scale;
        if kb_scale > 0.0 {
            mob.vy = 0.32 * kb_scale;
        }
        mob.vz += nz * 0.35 * kb_scale;
        if !mob.kind.is_hostile() {
            mob.flee_ticks = 60;
            mob.wander_angle = nz.atan2(nx);
        }

        let outcome = MobDamageOutcome {
            remaining_hp: mob.hp,
            killed: mob.hp <= 0.0,
            knockback_vx: (mob.vx * 8000.0).clamp(-32000.0, 32000.0) as i16,
            knockback_vy: (mob.vy * 8000.0).clamp(-32000.0, 32000.0) as i16,
            knockback_vz: (mob.vz * 8000.0).clamp(-32000.0, 32000.0) as i16,
        };

        if outcome.killed {
            let chunk = mob.chunk_coords();
            self.mobs.remove(&entity_id);
            self.remove_mob_from_index(entity_id, chunk);
        }

        Some(outcome)
    }

    /// Marks a mob explicitly permanent (or clears the mark), e.g. for
    /// structure-spawned or vehicle-carried mobs. Returns `false` if no
    /// such mob exists.
    pub fn set_mob_persistent(&mut self, entity_id: i32, persistent: bool) -> bool {
        match self.mobs.get_mut(&entity_id) {
            Some(mob) => {
                mob.persistent = persistent;
                true
            }
            None => false,
        }
    }

    /// Removes every mob farther than `radius` (3D distance) from all players
    /// in its dimension, returning `(dimension, entity_id)` of each removal
    /// sorted by entity ID for deterministic broadcasting.
    ///
    /// A mob survives if at least one player in the same dimension is within
    /// `radius`. With no players at all nothing is removed (there is no
    /// reference point to measure distance from). Bucket entries and cached
    /// paths are dropped with the mob record; `session_chunks` keeps the
    /// chunk marked so the next entity save clears its stale on-disk records.
    pub fn despawn_far_mobs(
        &mut self,
        players: &[(DimensionId, f64, f64, f64)],
        radius: f64,
    ) -> Vec<(DimensionId, i32)> {
        if players.is_empty() || radius <= 0.0 {
            return Vec::new();
        }
        let radius_sq = radius * radius;
        let mut doomed: Vec<(DimensionId, i32)> = self
            .mobs
            .values()
            .filter(|mob| {
                // Permanent mobs (named, tamed, explicitly persistent,
                // villagers) are exempt at any distance.
                !mob.despawn_exempt()
                    && !players.iter().any(|&(dim, px, py, pz)| {
                        dim == mob.dimension
                            && (mob.x - px).powi(2) + (mob.y - py).powi(2) + (mob.z - pz).powi(2)
                                <= radius_sq
                    })
            })
            .map(|mob| (mob.dimension, mob.entity_id, mob.chunk_coords()))
            .collect::<Vec<_>>()
            .into_iter()
            .map(|(dim, eid, chunk)| {
                self.mobs.remove(&eid);
                self.remove_mob_from_index(eid, chunk);
                (dim, eid)
            })
            .collect();
        doomed.sort_by_key(|&(_, eid)| eid);
        doomed
    }

    /// Advances mob AI, gravity, voxel collision, and melee attacks by one tick (`50 ms`)
    /// (treating all chunks as active).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn tick(
        &mut self,
        world: &mut WorldState,
        players: &[(i32, DimensionId, f64, f64, f64, bool)],
    ) -> Vec<MobTickEvent> {
        self.tick_in_area(world, players, &SimulationArea::all_active())
    }

    /// Advances mob AI, gravity, voxel collision, and projectiles within `area` by one tick (`50 ms`),
    /// pausing mobs and projectiles outside `area` without loading inactive chunks.
    ///
    /// `players` contains `(entity_id, dimension, x, y, z, can_be_targeted)`.
    pub fn tick_in_area(
        &mut self,
        world: &mut WorldState,
        players: &[(i32, DimensionId, f64, f64, f64, bool)],
        area: &SimulationArea,
    ) -> Vec<MobTickEvent> {
        let targets: Vec<_> = players
            .iter()
            .map(
                |&(entity_id, dimension, x, y, z, can_be_targeted)| MobPlayerTarget {
                    entity_id,
                    dimension,
                    x,
                    y,
                    z,
                    can_be_targeted,
                    yaw: 0.0,
                    pitch: 0.0,
                    held_item_is_breeding_food: false,
                },
            )
            .collect();
        self.tick_in_area_with_context(world, &targets, area, 13_000, true)
    }

    /// Advances the live mob simulation with player look/held-item state and world environment.
    /// Returns the `(x, z)` coordinates of `entity_id` if present.
    #[must_use]
    pub fn mob_pos(&self, entity_id: i32) -> Option<(f64, f64)> {
        self.mobs.get(&entity_id).map(|m| (m.x, m.z))
    }

    /// Advances all entities in `area` for one 20 TPS tick.
    pub fn tick_in_area_with_context(
        &mut self,
        world: &mut WorldState,
        players: &[MobPlayerTarget],
        area: &SimulationArea,
        day_time: i64,
        mob_griefing: bool,
    ) -> Vec<MobTickEvent> {
        type ChunkMove = (i32, (DimensionId, i32, i32), (DimensionId, i32, i32));
        let mut events = Vec::new();
        let mut chunk_moves: Vec<ChunkMove> = Vec::new();
        let mut exploded_mobs = Vec::new();
        let mut sunburned_mobs = Vec::new();
        let mut sky_cache = FxHashMap::default();
        // Snapshot candidate mob IDs from the spatial buckets of chunks
        // intersecting `area` at tick start, instead of scanning every mob.
        // Mobs spawned during this tick are bucketed immediately but are not
        // in the snapshot, so they first tick next tick (the old
        // `values_mut` scan had no such guarantee for spawns racing the
        // iteration; nothing in-tree spawns mobs mid-tick, and events are
        // only emitted, never applied, inside the loop). Mobs that die or
        // are removed before their turn are skipped by the `get_mut` below.
        let candidate_ids = bucket_candidate_ids(&self.chunk_buckets, area);
        // Path cleanup is candidate-scoped: only candidates can have died
        // since the last tick through in-tick/projectile paths that did not
        // already clear their path (exploded mobs and `damage_mob` kills do).
        // Paths of mobs outside `area` are intentionally kept, so a mob
        // re-entering the sim area resumes its cached path.
        for &candidate_id in &candidate_ids {
            if !self.mobs.contains_key(&candidate_id) {
                self.mob_paths.remove(&candidate_id);
            }
        }
        // Profile-independent per-tick pathfinding budget, charged in
        // actual A* expansions (canonical pathfinding module).
        let mut path_expansions_left = MAX_EXPANSIONS_PER_TICK;
        self.tick_number = self.tick_number.wrapping_add(1);
        // Take the reusable A* scratch out of `self` for the mob loop: the
        // loop holds a mutable borrow of `self.mobs`, so the search cannot
        // borrow another field through `self`. Restored after the loop.
        let mut path_scratch = std::mem::take(&mut self.path_scratch);

        for mob_id in &candidate_ids {
            let Some(mob) = self.mobs.get_mut(mob_id) else {
                continue;
            };
            if !area.contains_pos(mob.dimension, mob.x, mob.z) {
                continue;
            }
            if mob.attack_cooldown > 0 {
                mob.attack_cooldown -= 1;
            }
            if mob.hurt_immunity_ticks > 0 {
                mob.hurt_immunity_ticks -= 1;
            }
            if mob.love_ticks > 0 {
                mob.love_ticks -= 1;
            }
            if mob.breed_cooldown > 0 {
                mob.breed_cooldown -= 1;
            }
            if mob.baby {
                mob.age_ticks += 1;
                if mob.age_ticks >= 0 {
                    mob.baby = false;
                }
            }

            let old_x = mob.x;
            let old_y = mob.y;
            let old_z = mob.z;
            let old_yaw = degrees_to_angle_byte(mob.yaw);
            let old_pitch = degrees_to_angle_byte(mob.pitch);
            let old_chunk = mob.chunk_coords();
            let mut teleported_this_tick = false;

            if mob.anger_ticks > 0 {
                mob.anger_ticks -= 1;
            }
            if mob.fire_ticks > 0 {
                mob.fire_ticks -= 1;
                if mob.fire_ticks == 0 {
                    events.push(MobTickEvent::SetEntityMetadata {
                        dimension: mob.dimension,
                        entity_id: mob.entity_id,
                        entries: vec![MetadataEntry {
                            index: 0,
                            value: MetadataValue::Byte(0x00),
                        }],
                    });
                }
            }
            if mob.idle_pause_ticks > 0 {
                mob.idle_pause_ticks -= 1;
            }
            if mob.teleport_pending
                && let Some((x, y, z)) = random_safe_teleport(world, mob, self.tick_number)
            {
                mob.x = x;
                mob.y = y;
                mob.z = z;
                mob.vx = 0.0;
                mob.vy = 0.0;
                mob.vz = 0.0;
                mob.teleport_pending = false;
                teleported_this_tick = true;
                events.push(MobTickEvent::Teleported {
                    dimension: mob.dimension,
                    entity_id: mob.entity_id,
                    x,
                    y,
                    z,
                });
            }

            // AI steering (only target players in the same dimension)
            let mut target_player: Option<(i32, f64, f64, f64, f64)> = None;
            let mut sun_avoidance = None;
            if mob.kind.is_hostile() || mob.kind == MobKind::Enderman {
                let max_dist_sq = if mob.kind == MobKind::Enderman {
                    64.0 * 64.0
                } else {
                    16.0 * 16.0
                };
                let mut best_dist_sq = max_dist_sq;
                for player in players {
                    if !player.can_be_targeted || player.dimension != mob.dimension {
                        continue;
                    }
                    let dx = player.x - mob.x;
                    let dy = player.y - mob.y;
                    let dz = player.z - mob.z;
                    let d2 = dx * dx + dy * dy + dz * dz;
                    let enderman_aggro = mob.kind == MobKind::Enderman
                        && (mob.anger_ticks > 0 || player_looks_at_mob(player, mob, d2));
                    if d2 < best_dist_sq && (mob.kind != MobKind::Enderman || enderman_aggro) {
                        best_dist_sq = d2;
                        target_player = Some((player.entity_id, player.x, player.y, player.z, d2));
                    }
                }
            }

            let temptation_target = if mob.kind.is_passive() {
                players
                    .iter()
                    .filter(|p| p.can_be_targeted && p.dimension == mob.dimension)
                    .filter(|p| p.held_item_is_breeding_food)
                    .map(|p| {
                        let d2 =
                            (p.x - mob.x).powi(2) + (p.y - mob.y).powi(2) + (p.z - mob.z).powi(2);
                        (p, d2)
                    })
                    .filter(|(_, d2)| *d2 < 100.0)
                    .min_by(|a, b| a.1.total_cmp(&b.1))
                    .map(|(p, _)| (p.x, p.z))
            } else {
                None
            };

            if mob.kind == MobKind::Creeper {
                let close = target_player.is_some_and(|(_, x, y, z, _)| {
                    (x - mob.x).powi(2) + (y - mob.y).powi(2) + (z - mob.z).powi(2) < 9.0
                });
                let far = target_player.is_none_or(|(_, x, y, z, _)| {
                    (x - mob.x).powi(2) + (y - mob.y).powi(2) + (z - mob.z).powi(2) > 49.0
                });
                let previous = mob.creeper_fuse;
                if close {
                    mob.creeper_fuse = mob.creeper_fuse.saturating_add(1).min(30);
                } else if far {
                    mob.creeper_fuse = mob.creeper_fuse.saturating_sub(1);
                }
                if (previous == 0) != (mob.creeper_fuse == 0) {
                    events.push(MobTickEvent::CreeperSwell {
                        dimension: mob.dimension,
                        entity_id: mob.entity_id,
                        swell: mob.creeper_fuse > 0,
                    });
                }
                if mob.creeper_fuse == 30 {
                    exploded_mobs.push((mob.dimension, mob.entity_id, mob.x, mob.y, mob.z));
                    mob.hp = 0.0;
                    events.push(MobTickEvent::CreeperDetonated {
                        dimension: mob.dimension,
                        entity_id: mob.entity_id,
                        x: mob.x,
                        y: mob.y,
                        z: mob.z,
                        mob_griefing,
                    });
                    continue;
                }
            }

            if matches!(
                mob.kind,
                MobKind::Zombie
                    | MobKind::Husk
                    | MobKind::Drowned
                    | MobKind::Skeleton
                    | MobKind::Phantom
            ) && (0..12_000).contains(&day_time.rem_euclid(24_000))
                && !mob.in_water
                && self.tick_number.is_multiple_of(20)
                && is_sky_exposed(
                    world,
                    mob.dimension,
                    mob.x.floor() as i32,
                    mob.y.floor() as i32,
                    mob.z.floor() as i32,
                    &mut sky_cache,
                )
            {
                mob.hp = (mob.hp - 1.0).max(0.0);
                if mob.fire_ticks == 0 {
                    events.push(MobTickEvent::SetEntityMetadata {
                        dimension: mob.dimension,
                        entity_id: mob.entity_id,
                        entries: vec![MetadataEntry {
                            index: 0,
                            value: MetadataValue::Byte(0x01),
                        }],
                    });
                }
                mob.fire_ticks = 160;
                sunburned_mobs.push((mob.dimension, mob.entity_id, mob.hp <= 0.0));
                events.push(MobTickEvent::MobDamaged {
                    dimension: mob.dimension,
                    entity_id: mob.entity_id,
                    knockback_vx: (mob.vx * 8000.0).clamp(-32000.0, 32000.0) as i16,
                    knockback_vy: (mob.vy * 8000.0).clamp(-32000.0, 32000.0) as i16,
                    knockback_vz: (mob.vz * 8000.0).clamp(-32000.0, 32000.0) as i16,
                });
                sun_avoidance = nearest_shade_or_water(world, mob);
            }

            let speed = mob.kind.speed_per_tick();
            let goal = mob.goals.select_best(|goal| match goal {
                AiGoal::LeapAtTarget => {
                    mob.on_ground
                        && mob.body.attack_cooldown == 0
                        && target_player
                            .is_some_and(|(_, _, _, _, distance)| (4.0..=16.0).contains(&distance))
                }
                AiGoal::Panic => mob.flee_ticks > 0,
                _ => false,
            });
            if goal == Some(AiGoal::LeapAtTarget) {
                mob.vy = 0.42;
                mob.on_ground = false;
            }
            if mob.kind == MobKind::Skeleton
                && let Some((_, px, py, pz, _)) = target_player
            {
                let (dx, dz) = (px - mob.x, pz - mob.z);
                let range = dx.hypot(dz);
                if range > 0.001 {
                    let (nx, nz) = (dx / range, dz / range);
                    let radial = if range < 8.0 {
                        -speed
                    } else if range > 14.0 {
                        speed
                    } else {
                        0.0
                    };
                    let strafe = speed * 0.55 * mob.strafe_dir;
                    mob.vx = nx * radial - nz * strafe;
                    mob.vz = nz * radial + nx * strafe;
                    mob.yaw = (-dx).atan2(dz).to_degrees() as f32;
                }
                mob.bow_charge_ticks = mob.bow_charge_ticks.saturating_add(1);
                if mob.bow_charge_ticks >= 30 {
                    mob.bow_charge_ticks = 0;
                    mob.strafe_dir = -mob.strafe_dir;
                    let y = mob.y + 1.5;
                    let dy = py + 1.0 - y + range * 0.08;
                    let speed = 1.6 / range.hypot(dy).max(0.001);
                    events.push(MobTickEvent::ShotArrow {
                        dimension: mob.dimension,
                        shooter: mob.entity_id,
                        position: [mob.x, y, mob.z],
                        velocity: [dx * speed, dy * speed, dz * speed],
                    });
                }
            } else if let Some((pid, px, py, pz, dist_sq)) = target_player {
                let dx = px - mob.x;
                let dz = pz - mob.z;
                let dist = dist_sq.sqrt().max(0.001);
                mob.yaw = (-dx).atan2(dz).to_degrees() as f32;
                if dist > 1.3 {
                    let goal =
                        GridPos::new(px.floor() as i32, py.floor() as i32, pz.floor() as i32);
                    let start = GridPos::new(
                        mob.x.floor() as i32,
                        mob.y.floor() as i32,
                        mob.z.floor() as i32,
                    );
                    let new_path = !self.mob_paths.contains_key(&mob.entity_id);
                    let entry = self
                        .mob_paths
                        .entry(mob.entity_id)
                        .or_insert_with(|| MobPath {
                            goal,
                            points: VecDeque::new(),
                        });
                    if should_recalc_path(
                        mob.entity_id,
                        self.tick_number,
                        new_path || entry.goal != goal,
                    ) && path_expansions_left > 0
                    {
                        entry.goal = goal;
                        let mode = mob.kind.navigation_mode();
                        let mob_dim = mob.dimension;
                        let budget = path_expansions_left.min(MAX_EXPANSIONS_PER_PATH);
                        let search = find_path_with_scratch(
                            &mut path_scratch,
                            PathQuery::new(
                                mode,
                                start,
                                goal,
                                budget,
                                if mode == NavigationMode::Walk {
                                    8.0
                                } else {
                                    0.0
                                },
                            ),
                            mob_solid_predicate(world, area, mob_dim),
                            mob_water_predicate(world, mob_dim),
                        );
                        path_expansions_left =
                            path_expansions_left.saturating_sub(search.expansions);
                        // Partial paths are kept so a mob blocked from the
                        // exact goal still walks toward it (Vanilla).
                        entry.points = if search.path.is_empty() {
                            VecDeque::new()
                        } else {
                            smooth_path(
                                &search.path,
                                mode,
                                mob_solid_predicate(world, area, mob_dim),
                                mob_water_predicate(world, mob_dim),
                            )
                            .into()
                        };
                    }
                    while entry.points.front().is_some_and(|point| {
                        ((f64::from(point.x) + 0.5 - mob.x).powi(2)
                            + (f64::from(point.z) + 0.5 - mob.z).powi(2))
                            < 0.09
                            && (f64::from(point.y) - mob.y).abs() < 0.6
                    }) {
                        entry.points.pop_front();
                    }
                    let (steer_x, steer_z) = entry.points.front().map_or((dx, dz), |point| {
                        (
                            f64::from(point.x) + 0.5 - mob.x,
                            f64::from(point.z) + 0.5 - mob.z,
                        )
                    });
                    let steer_len = (steer_x * steer_x + steer_z * steer_z).sqrt().max(0.001);
                    mob.vx = mob.vx * 0.5 + (steer_x / steer_len) * speed * 0.5;
                    mob.vz = mob.vz * 0.5 + (steer_z / steer_len) * speed * 0.5;
                    if entry
                        .points
                        .front()
                        .is_some_and(|point| f64::from(point.y) > mob.y + 0.5)
                        && mob.vy.abs() < 0.001
                    {
                        mob.vy = 0.42;
                    }
                }
                if dist <= 1.8 && mob.attack_cooldown == 0 && mob.kind.attack_damage() > 0.0 {
                    mob.attack_cooldown = 20;
                    events.push(MobTickEvent::AttackedPlayer {
                        dimension: mob.dimension,
                        player_entity_id: pid,
                        damage: mob.kind.attack_damage(),
                        knockback_x: (dx / dist) * 0.35,
                        knockback_z: (dz / dist) * 0.35,
                        yaw: mob.yaw,
                    });
                }
            } else if goal == Some(AiGoal::Panic) {
                mob.flee_ticks -= 1;
                let dx = mob.wander_angle.cos();
                let dz = mob.wander_angle.sin();
                mob.vx = mob.vx * 0.5 + dx * speed * 1.6 * 0.5;
                mob.vz = mob.vz * 0.5 + dz * speed * 1.6 * 0.5;
                mob.yaw = (-dx).atan2(dz).to_degrees() as f32;
            } else if let Some((px, pz)) = temptation_target {
                let dx = px - mob.x;
                let dz = pz - mob.z;
                let len = dx.hypot(dz).max(0.001);
                mob.vx = mob.vx * 0.5 + dx / len * speed * 0.5;
                mob.vz = mob.vz * 0.5 + dz / len * speed * 0.5;
                mob.yaw = (-dx).atan2(dz).to_degrees() as f32;
            } else {
                mob.bow_charge_ticks = 0;
                // Gentle passive wander
                if mob.wander_ticks == 0 {
                    mob.wander_ticks = 60;
                    mob.wander_angle = (mob.wander_angle + 1.1) % std::f64::consts::TAU;
                    if mob.idle_pause_ticks == 0
                        && (mob.entity_id as u64 ^ self.tick_number).is_multiple_of(3)
                    {
                        mob.idle_pause_ticks = 40
                            + ((mob.entity_id.unsigned_abs() as u64 + self.tick_number * 17) % 61)
                                as u16;
                    }
                } else {
                    mob.wander_ticks -= 1;
                }
                if mob.idle_pause_ticks > 0 {
                    mob.vx *= 0.4;
                    mob.vz *= 0.4;
                } else if mob.wander_ticks > 35 {
                    let dx = mob.wander_angle.cos();
                    let dz = mob.wander_angle.sin();
                    mob.vx = mob.vx * 0.6 + dx * speed * 0.4;
                    mob.vz = mob.vz * 0.6 + dz * speed * 0.4;
                    mob.yaw = (-dx).atan2(dz).to_degrees() as f32;
                } else {
                    mob.vx *= 0.6;
                    mob.vz *= 0.6;
                }
            }

            if let Some((sx, sz)) = sun_avoidance {
                let dx = sx - mob.x;
                let dz = sz - mob.z;
                let len = dx.hypot(dz).max(0.001);
                mob.vx = dx / len * speed;
                mob.vz = dz / len * speed;
            }

            // Gravity + axis-separated AABB resolution
            let (hw, h) = mob.kind.dimensions();
            let regs = std::sync::Arc::clone(world.registries());
            let provider = regs.provider();
            let in_water = world
                .cached_block_in(
                    mob.dimension,
                    mob.x.floor() as i32,
                    mob.y.floor() as i32,
                    mob.z.floor() as i32,
                )
                .is_some_and(|state| crate::registries::state_in_entry(&regs.blocks.water, state));
            mob.in_water = in_water;
            if in_water
                && mob.kind == MobKind::Enderman
                && let Some((x, y, z)) = random_safe_teleport(world, mob, self.tick_number ^ 0x51ed)
            {
                mob.x = x;
                mob.y = y;
                mob.z = z;
                mob.vx = 0.0;
                mob.vy = 0.0;
                mob.vz = 0.0;
                teleported_this_tick = true;
                events.push(MobTickEvent::Teleported {
                    dimension: mob.dimension,
                    entity_id: mob.entity_id,
                    x,
                    y,
                    z,
                });
            }
            // Buoyancy for submerged mobs
            mob.vy = if in_water {
                (mob.vy * 0.8 + 0.04).min(0.3)
            } else {
                (mob.vy - 0.08).max(-1.5)
            };
            let mut hit_wall = false;

            if mob.vx.abs() > 1e-4 {
                let nx = mob.x + mob.vx;
                if !Aabb::from_entity(nx, mob.y, mob.z, hw, h).intersects_solid_in_with(
                    world,
                    mob.dimension,
                    provider.as_ref(),
                ) {
                    mob.x = nx;
                } else {
                    hit_wall = true;
                    mob.vx = 0.0;
                }
            }
            if mob.vz.abs() > 1e-4 {
                let nz = mob.z + mob.vz;
                if !Aabb::from_entity(mob.x, mob.y, nz, hw, h).intersects_solid_in_with(
                    world,
                    mob.dimension,
                    provider.as_ref(),
                ) {
                    mob.z = nz;
                } else {
                    hit_wall = true;
                    mob.vz = 0.0;
                }
            }

            if hit_wall && mob.kind == MobKind::Spider && target_player.is_some() && !in_water {
                mob.vy = 0.2;
            }
            let mut on_ground = false;
            let ny = mob.y + mob.vy;
            if !Aabb::from_entity(mob.x, ny, mob.z, hw, h).intersects_solid_in_with(
                world,
                mob.dimension,
                provider.as_ref(),
            ) {
                mob.y = ny;
            } else {
                if mob.vy < 0.0 {
                    on_ground = true;
                }
                mob.vy = 0.0;
            }

            mob.on_ground = on_ground;
            mob.head_yaw = mob.yaw;
            if mob.kind == MobKind::Enderman && target_player.is_some() {
                if (mob.x - old_x).hypot(mob.z - old_z) < 0.02 {
                    mob.stuck_ticks = mob.stuck_ticks.saturating_add(1);
                } else {
                    mob.stuck_ticks = 0;
                }
                if mob.stuck_ticks >= 20
                    && let Some((x, y, z)) =
                        random_safe_teleport(world, mob, self.tick_number ^ 0xa71)
                {
                    mob.x = x;
                    mob.y = y;
                    mob.z = z;
                    mob.stuck_ticks = 0;
                    teleported_this_tick = true;
                    events.push(MobTickEvent::Teleported {
                        dimension: mob.dimension,
                        entity_id: mob.entity_id,
                        x,
                        y,
                        z,
                    });
                }
            }
            let new_chunk = mob.chunk_coords();
            if new_chunk != old_chunk {
                chunk_moves.push((mob.entity_id, old_chunk, new_chunk));
            }

            let yaw = degrees_to_angle_byte(mob.yaw);
            let pitch = degrees_to_angle_byte(mob.pitch);
            if !teleported_this_tick
                && let Some((dx, dy, dz)) = mob.body.encode_relative_delta((old_x, old_y, old_z))
                && (dx != 0 || dy != 0 || dz != 0 || yaw != old_yaw || pitch != old_pitch)
            {
                events.push(MobTickEvent::Moved {
                    dimension: mob.dimension,
                    entity_id: mob.entity_id,
                    dx,
                    dy,
                    dz,
                    yaw,
                    pitch,
                    on_ground,
                });
            }
        }
        self.path_scratch = path_scratch;

        for (dimension, entity_id, x, y, z) in exploded_mobs {
            if let Some(mob) = self.mobs.remove(&entity_id) {
                // `chunk_coords()` is post-move; the bucket still holds the
                // pre-move chunk, so fall back to an anywhere-removal.
                let chunk = mob.chunk_coords();
                self.remove_mob_from_index(entity_id, chunk);
                let _ = (dimension, x, y, z);
            }
        }
        for (dimension, entity_id, killed) in sunburned_mobs {
            if killed && let Some(mob) = self.mobs.remove(&entity_id) {
                let chunk = mob.chunk_coords();
                self.remove_mob_from_index(entity_id, chunk);
                events.push(MobTickEvent::MobKilled {
                    dimension,
                    entity_id,
                    kind: mob.kind,
                    x: mob.x,
                    y: mob.y,
                    z: mob.z,
                });
            }
        }
        // Post-phase path cleanup for candidates removed above by exotic
        // paths that did not clear their own entry.
        for &candidate_id in &candidate_ids {
            if !self.mobs.contains_key(&candidate_id) {
                self.mob_paths.remove(&candidate_id);
            }
        }

        for (eid, old_c, new_c) in chunk_moves {
            if !self.mobs.contains_key(&eid) {
                continue;
            }
            self.session_chunks.insert(old_c);
            self.session_chunks.insert(new_c);
            if !bucket_remove(&mut self.chunk_buckets, old_c, eid) {
                bucket_remove_anywhere(&mut self.chunk_buckets, eid);
            }
            bucket_push(&mut self.chunk_buckets, new_c, eid);
        }

        // Advance active projectiles and resolve block/mob/player impacts.
        let proj_ids: Vec<i32> = self.projectiles.keys().copied().collect();
        for pid in proj_ids {
            if let Some(proj) = self.projectiles.get(&pid)
                && !area.contains_pos(proj.dimension, proj.x, proj.z)
            {
                continue;
            }
            let Some(mut proj) = self.projectiles.remove(&pid) else {
                continue;
            };
            proj.age_ticks = proj.age_ticks.saturating_add(1);
            if proj.age_ticks > 100 {
                events.push(MobTickEvent::ProjectileDespawned {
                    dimension: proj.dimension,
                    entity_id: pid,
                });
                continue;
            }
            // Per-kind physics (arrow vs snowball gravity capture),
            // drag on all axes, then move.
            let drag = proj.kind.drag();
            proj.vx *= drag;
            proj.vz *= drag;
            proj.vy = (proj.vy * drag - proj.kind.gravity()).max(-2.0);

            // Substep the flight segment (<= 0.5 block per sample) so a
            // fast projectile cannot tunnel through a mob, player, or
            // thin wall between tick endpoints.
            let speed = (proj.vx * proj.vx + proj.vy * proj.vy + proj.vz * proj.vz).sqrt();
            let steps = ((speed / 0.5).ceil() as usize).clamp(1, 8);
            let start = (proj.x, proj.y, proj.z);
            let regs = std::sync::Arc::clone(world.registries());
            let provider = regs.provider();
            let mut end = start;
            let mut destroyed = false;
            for step in 1..=steps {
                let f = f64::from(step as u32) / f64::from(steps as u32);
                let nx = start.0 + proj.vx * f;
                let ny = start.1 + proj.vy * f;
                let nz = start.2 + proj.vz * f;

                if Aabb::from_entity(nx, ny, nz, 0.125, 0.25).intersects_solid_in_with(
                    world,
                    proj.dimension,
                    provider.as_ref(),
                ) {
                    events.push(MobTickEvent::ProjectileDespawned {
                        dimension: proj.dimension,
                        entity_id: pid,
                    });
                    destroyed = true;
                    break;
                }

                // Target lookup via the mob buckets of the projectile's
                // chunk and its 8 neighbors: a hit requires
                // |dx|, |dz| <= hw + 0.25 (< 1 block), so any hittable
                // mob is in one of those chunks. Bucket keys are
                // dimension-scoped, so no dimension check needed.
                let proj_cx = (nx.floor() as i32).div_euclid(16);
                let proj_cz = (nz.floor() as i32).div_euclid(16);
                let mut hit_mob: Option<i32> = None;
                'hit_search: for dcx in -1..=1 {
                    for dcz in -1..=1 {
                        let chunk = (
                            proj.dimension,
                            proj_cx.wrapping_add(dcx),
                            proj_cz.wrapping_add(dcz),
                        );
                        let Some(ids) = self.chunk_buckets.get(&chunk) else {
                            continue;
                        };
                        for &mid in ids {
                            if mid == proj.shooter_entity_id {
                                continue;
                            }
                            let Some(mob) = self.mobs.get(&mid) else {
                                continue;
                            };
                            let (hw, h) = mob.kind.dimensions();
                            let dx = (mob.x - nx).abs();
                            let dz = (mob.z - nz).abs();
                            let in_y = ny >= mob.y && ny <= mob.y + h;
                            if dx <= hw + 0.25 && dz <= hw + 0.25 && in_y {
                                hit_mob = Some(mid);
                                break 'hit_search;
                            }
                        }
                    }
                }

                if let Some(mid) = hit_mob {
                    // `damage_mob` removes a killed mob, so capture the
                    // death context (species/position for loot) first.
                    let victim = self.mobs.get(&mid).map(|m| (m.kind, m.x, m.y, m.z));
                    if let Some(outcome) =
                        self.damage_mob(mid, proj.kind.damage(), proj.vx, proj.vz)
                    {
                        if let Some(mob) = self.mobs.get_mut(&mid)
                            && mob.kind == MobKind::Enderman
                        {
                            mob.teleport_pending = true;
                            mob.anger_ticks = 1200;
                        }
                        if outcome.killed {
                            let (kind, x, y, z) = victim.unwrap_or((MobKind::Zombie, nx, ny, nz));
                            events.push(MobTickEvent::MobKilled {
                                dimension: proj.dimension,
                                entity_id: mid,
                                kind,
                                x,
                                y,
                                z,
                            });
                        } else {
                            events.push(MobTickEvent::MobDamaged {
                                dimension: proj.dimension,
                                entity_id: mid,
                                knockback_vx: outcome.knockback_vx,
                                knockback_vy: outcome.knockback_vy,
                                knockback_vz: outcome.knockback_vz,
                            });
                        }
                    }
                    events.push(MobTickEvent::ProjectileDespawned {
                        dimension: proj.dimension,
                        entity_id: pid,
                    });
                    destroyed = true;
                    break;
                }

                let hit_player = players.iter().find_map(|player| {
                    if !player.can_be_targeted
                        || player.entity_id == proj.shooter_entity_id
                        || player.dimension != proj.dimension
                    {
                        return None;
                    }
                    let dx = (player.x - nx).abs();
                    let dz = (player.z - nz).abs();
                    if dx <= 0.45 && dz <= 0.45 && ny >= player.y && ny <= player.y + 1.8 {
                        Some(player.entity_id)
                    } else {
                        None
                    }
                });
                if let Some(target_eid) = hit_player {
                    let len = (proj.vx * proj.vx + proj.vz * proj.vz).sqrt().max(0.001);
                    let yaw = (-proj.vx).atan2(proj.vz).to_degrees() as f32;
                    events.push(MobTickEvent::AttackedPlayer {
                        dimension: proj.dimension,
                        player_entity_id: target_eid,
                        damage: proj.kind.damage(),
                        knockback_x: (proj.vx / len) * 0.35,
                        knockback_z: (proj.vz / len) * 0.35,
                        yaw,
                    });
                    events.push(MobTickEvent::ProjectileDespawned {
                        dimension: proj.dimension,
                        entity_id: pid,
                    });
                    destroyed = true;
                    break;
                }

                end = (nx, ny, nz);
            }
            if destroyed {
                continue;
            }

            let dx = ((end.0 - start.0) * 4096.0).round() as i16;
            let dy = ((end.1 - start.1) * 4096.0).round() as i16;
            let dz = ((end.2 - start.2) * 4096.0).round() as i16;
            proj.x = end.0;
            proj.y = end.1;
            proj.z = end.2;
            self.projectiles.insert(pid, proj.clone());
            if dx != 0 || dy != 0 || dz != 0 {
                events.push(MobTickEvent::ProjectileMoved {
                    dimension: proj.dimension,
                    entity_id: pid,
                    dx,
                    dy,
                    dz,
                });
            }
        }

        // Advance dropped item physics, pickup delay, despawn timer, and stack merging.
        // Candidates come from the dropped-item buckets intersecting `area`
        // (snapshot at phase start, like mobs); items outside `area` are
        // not ticked at all, including their age/pickup-delay timers.
        let item_ids = bucket_candidate_ids(&self.dropped_chunk_buckets, area);
        let mut expired_items = Vec::new();
        let mut merge_candidates: Vec<i32> = Vec::new();
        type ItemChunkMove = (i32, (DimensionId, i32, i32), (DimensionId, i32, i32));
        let mut item_chunk_moves: Vec<ItemChunkMove> = Vec::new();
        for &iid in &item_ids {
            let Some(item) = self.dropped_items.get_mut(&iid) else {
                continue;
            };
            if !area.contains_pos(item.dimension, item.x, item.z) {
                continue;
            }
            if item.pickup_delay_ticks > 0 && item.pickup_delay_ticks < u16::MAX {
                item.pickup_delay_ticks -= 1;
            }
            item.age_ticks = item.age_ticks.saturating_add(1);
            if item.age_ticks >= 6000 {
                expired_items.push((item.dimension, iid));
                continue;
            }

            let old_x = item.x;
            let old_y = item.y;
            let old_z = item.z;

            let feet_block = world.get_block_in(
                item.dimension,
                item.x.floor() as i32,
                (item.y + 0.05).floor() as i32,
                item.z.floor() as i32,
            );
            let water = &world.registries().blocks.water;
            let in_water = (water.min_state..=water.max_state).contains(&feet_block);

            if in_water {
                item.vy = (item.vy + 0.035).clamp(-0.2, 0.15);
                item.vx *= 0.85;
                item.vz *= 0.85;
            } else {
                item.vy = (item.vy - 0.04).max(-3.92);
            }

            let hw = 0.125;
            let h = 0.25;
            let regs = std::sync::Arc::clone(world.registries());
            let provider = regs.provider();

            let nx = item.x + item.vx;
            if !Aabb::from_entity(nx, item.y, item.z, hw, h).intersects_solid_in_with(
                world,
                item.dimension,
                provider.as_ref(),
            ) {
                item.x = nx;
            } else {
                item.vx = 0.0;
            }

            let nz = item.z + item.vz;
            if !Aabb::from_entity(item.x, item.y, nz, hw, h).intersects_solid_in_with(
                world,
                item.dimension,
                provider.as_ref(),
            ) {
                item.z = nz;
            } else {
                item.vz = 0.0;
            }

            let mut on_ground = false;
            let ny = item.y + item.vy;
            if !Aabb::from_entity(item.x, ny, item.z, hw, h).intersects_solid_in_with(
                world,
                item.dimension,
                provider.as_ref(),
            ) {
                item.y = ny;
            } else {
                if item.vy < 0.0 {
                    on_ground = true;
                }
                item.vy = 0.0;
            }
            item.on_ground = on_ground;

            let drag = if on_ground { 0.6 } else { 0.98 };
            item.vx *= drag;
            item.vz *= drag;
            if item.vx.abs() < 1e-4 {
                item.vx = 0.0;
            }
            if item.vz.abs() < 1e-4 {
                item.vz = 0.0;
            }

            let dx = ((item.x - old_x) * 4096.0).round() as i16;
            let dy = ((item.y - old_y) * 4096.0).round() as i16;
            let dz = ((item.z - old_z) * 4096.0).round() as i16;
            let old_chunk = (
                item.dimension,
                (old_x.floor() as i32).div_euclid(16),
                (old_z.floor() as i32).div_euclid(16),
            );
            let new_chunk = item.chunk_coords();
            if old_chunk != new_chunk {
                item_chunk_moves.push((iid, old_chunk, new_chunk));
            }
            if dx != 0 || dy != 0 || dz != 0 {
                events.push(MobTickEvent::ItemMoved {
                    dimension: item.dimension,
                    entity_id: iid,
                    x: item.x,
                    y: item.y,
                    z: item.z,
                    dx,
                    dy,
                    dz,
                    on_ground,
                });
            }

            if item.age_ticks % 10 == 0 && item.pickup_delay_ticks < u16::MAX {
                merge_candidates.push(iid);
            }
        }

        for (iid, old_chunk, new_chunk) in item_chunk_moves {
            self.session_chunks.insert(old_chunk);
            self.session_chunks.insert(new_chunk);
            if self.dropped_items.contains_key(&iid) {
                if !bucket_remove(&mut self.dropped_chunk_buckets, old_chunk, iid) {
                    bucket_remove_anywhere(&mut self.dropped_chunk_buckets, iid);
                }
                bucket_push(&mut self.dropped_chunk_buckets, new_chunk, iid);
            }
        }

        for (dim, iid) in expired_items {
            self.remove_dropped_item(iid);
            events.push(MobTickEvent::ItemDespawned {
                dimension: dim,
                entity_id: iid,
            });
        }

        // Merge nearby compatible dropped items (bounded per-tick check on age % 10 == 0).
        merge_candidates.sort_unstable();
        for &keeper_id in &merge_candidates {
            let Some(keeper) = self.dropped_items.get(&keeper_id).cloned() else {
                continue;
            };
            let max_stack = if keeper.stack.components.damage.is_some() {
                1
            } else {
                64
            };
            if keeper.stack.count >= max_stack {
                continue;
            }
            // Candidates restricted to the keeper's chunk + 8 neighbors via
            // the dropped-item buckets: merge requires <= 0.5 blocks on each
            // axis, so any mergeable item is necessarily in one of those
            // chunks. (Dimension is in the bucket key; the per-item checks
            // below re-validate the remaining original filters.)
            let (_, keeper_cx, keeper_cz) = keeper.chunk_coords();
            let mut other_ids: Vec<i32> = Vec::new();
            for dcx in -1..=1 {
                for dcz in -1..=1 {
                    let chunk = (
                        keeper.dimension,
                        keeper_cx.wrapping_add(dcx),
                        keeper_cz.wrapping_add(dcz),
                    );
                    if let Some(ids) = self.dropped_chunk_buckets.get(&chunk) {
                        other_ids.extend(ids.iter().copied());
                    }
                }
            }
            other_ids.sort_unstable();
            other_ids.dedup();
            other_ids.retain(|&oid| {
                oid > keeper_id
                    && self.dropped_items.get(&oid).is_some_and(|other| {
                        other.dimension == keeper.dimension
                            && other.pickup_delay_ticks < u16::MAX
                            && other.stack.item_id == keeper.stack.item_id
                            && other.stack.components == keeper.stack.components
                            && other.stack.count < max_stack
                            && (other.x - keeper.x).abs() <= 0.5
                            && (other.y - keeper.y).abs() <= 0.5
                            && (other.z - keeper.z).abs() <= 0.5
                    })
            });

            for oid in other_ids {
                let Some(keeper_mut) = self.dropped_items.get(&keeper_id) else {
                    break;
                };
                if keeper_mut.stack.count >= max_stack {
                    break;
                }
                let Some(other) = self.dropped_items.get(&oid).cloned() else {
                    continue;
                };
                let space = max_stack - keeper_mut.stack.count;
                if other.stack.count <= space {
                    let keeper_mut = self.dropped_items.get_mut(&keeper_id).unwrap();
                    keeper_mut.stack.count += other.stack.count;
                    keeper_mut.age_ticks = keeper_mut.age_ticks.min(other.age_ticks);
                    let updated_stack = keeper_mut.stack.clone();
                    let dim = keeper_mut.dimension;
                    self.remove_dropped_item(oid);
                    events.push(MobTickEvent::ItemMerged {
                        dimension: dim,
                        kept_entity_id: keeper_id,
                        removed_entity_id: oid,
                        stack: updated_stack,
                    });
                }
            }
        }

        events
    }
}

pub(crate) fn is_breeding_food(item: &str) -> bool {
    matches!(
        item,
        "minecraft:wheat"
            | "minecraft:carrot"
            | "minecraft:golden_carrot"
            | "minecraft:potato"
            | "minecraft:beetroot"
            | "minecraft:wheat_seeds"
            | "minecraft:pumpkin_seeds"
            | "minecraft:melon_seeds"
            | "minecraft:beetroot_seeds"
            | "minecraft:torchflower_seeds"
            | "minecraft:pitcher_pod"
    )
}

fn player_looks_at_mob(player: &MobPlayerTarget, mob: &MobEntity, dist_sq: f64) -> bool {
    if dist_sq <= f64::EPSILON || dist_sq > 64.0 * 64.0 {
        return false;
    }
    let yaw = f64::from(player.yaw).to_radians();
    let pitch = f64::from(player.pitch).to_radians();
    let look = [
        -yaw.sin() * pitch.cos(),
        -pitch.sin(),
        yaw.cos() * pitch.cos(),
    ];
    let toward = [
        mob.x - player.x,
        mob.y + 1.2 - (player.y + 1.62),
        mob.z - player.z,
    ];
    let len = (toward[0].powi(2) + toward[1].powi(2) + toward[2].powi(2)).sqrt();
    len > 0.0 && (look[0] * toward[0] + look[1] * toward[1] + look[2] * toward[2]) / len > 0.995
}

fn is_sky_exposed(
    world: &WorldState,
    dimension: DimensionId,
    x: i32,
    y: i32,
    z: i32,
    cache: &mut FxHashMap<(DimensionId, i32, i32), bool>,
) -> bool {
    if let Some(exposed) = cache.get(&(dimension, x, z)) {
        return *exposed;
    }
    let regs = world.registries();
    let provider = regs.provider();
    let mut exposed = true;
    for above in ((y + 1).max(0)..320).rev() {
        let Some(block) = world.cached_block_in(dimension, x, above, z) else {
            exposed = false;
            break;
        };
        if crate::world::physics::is_solid_block_with(block, provider.as_ref()).unwrap_or(true) {
            exposed = false;
            break;
        }
    }
    cache.insert((dimension, x, z), exposed);
    exposed
}

fn nearest_shade_or_water(world: &WorldState, mob: &MobEntity) -> Option<(f64, f64)> {
    let regs = world.registries();
    let provider = regs.provider();
    let mut best: Option<(f64, f64, f64)> = None;
    for radius in 1..=8 {
        for (dx, dz) in [(radius, 0), (-radius, 0), (0, radius), (0, -radius)] {
            let x = mob.x.floor() as i32 + dx;
            let z = mob.z.floor() as i32 + dz;
            let y = mob.y.floor() as i32;
            let water = world
                .cached_block_in(mob.dimension, x, y, z)
                .is_some_and(|block| crate::registries::state_in_entry(&regs.blocks.water, block));
            let covered = (y + 1..320).rev().any(|above| {
                world
                    .cached_block_in(mob.dimension, x, above, z)
                    .and_then(|block| {
                        crate::world::physics::is_solid_block_with(block, provider.as_ref())
                    })
                    .unwrap_or(false)
            });
            if water || covered {
                let dist = f64::from(dx * dx + dz * dz);
                if best.is_none_or(|(_, _, best_dist)| dist < best_dist) {
                    best = Some((f64::from(x) + 0.5, f64::from(z) + 0.5, dist));
                }
            }
        }
        if best.is_some() {
            break;
        }
    }
    best.map(|(x, z, _)| (x, z))
}

fn random_safe_teleport(world: &WorldState, mob: &MobEntity, seed: u64) -> Option<(f64, f64, f64)> {
    let regs = world.registries();
    let provider = regs.provider();
    let seed = seed ^ (mob.entity_id as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for attempt in 0..16u64 {
        let mut value = seed.wrapping_add(attempt.wrapping_mul(0x517c_c1b7_2722_0a95));
        value ^= value >> 30;
        value = value.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value ^= value >> 27;
        let dx = (value % 33) as i32 - 16;
        value = value.rotate_left(21).wrapping_mul(0x94d0_49bb_1331_11eb);
        let dz = (value % 33) as i32 - 16;
        if dx * dx + dz * dz > 16 * 16 {
            continue;
        }
        let x = mob.x.floor() as i32 + dx;
        let z = mob.z.floor() as i32 + dz;
        let y = mob.y.floor() as i32;
        let Some(feet) = world.cached_block_in(mob.dimension, x, y, z) else {
            continue;
        };
        let Some(head) = world.cached_block_in(mob.dimension, x, y + 1, z) else {
            continue;
        };
        let Some(ground) = world.cached_block_in(mob.dimension, x, y - 1, z) else {
            continue;
        };
        let clear = !crate::world::physics::is_solid_block_with(feet, provider.as_ref())
            .unwrap_or(true)
            && !crate::world::physics::is_solid_block_with(head, provider.as_ref()).unwrap_or(true)
            && crate::world::physics::is_solid_block_with(ground, provider.as_ref())
                .unwrap_or(false)
            && !crate::registries::state_in_entry(&regs.blocks.water, feet);
        if clear {
            return Some((f64::from(x) + 0.5, f64::from(y), f64::from(z) + 0.5));
        }
    }
    None
}

/// Converts degrees into Minecraft's signed angle byte (`1/256` turn).
#[must_use]
pub fn degrees_to_angle_byte(deg: f32) -> i8 {
    (((deg.rem_euclid(360.0) / 360.0) * 256.0).round() as u8) as i8
}

/// Loads persisted dropped items from `<world_dir>/dropped_items.json`.
#[must_use]
pub fn load_dropped_items_from_dir(world_dir: &std::path::Path) -> Vec<DroppedItemEntity> {
    let path = world_dir.join("dropped_items.json");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<DroppedItemEntity>>(&text).unwrap_or_default()
}

/// Atomically writes `items` to `<world_dir>/dropped_items.json` using `.tmp` + rename,
/// or removes the file if `items` is empty.
pub fn write_dropped_items_atomic(
    world_dir: &std::path::Path,
    items: &[DroppedItemEntity],
) -> std::io::Result<()> {
    let path = world_dir.join("dropped_items.json");
    if items.is_empty() {
        if path.exists() {
            let _ = std::fs::remove_file(&path);
        }
        return Ok(());
    }
    std::fs::create_dir_all(world_dir)?;
    let tmp = world_dir.join("dropped_items.json.tmp");
    let json = serde_json::to_string_pretty(items)
        .map_err(|e| std::io::Error::other(format!("serialize dropped_items: {e}")))?;
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// Loads dropped items from Vanilla Anvil `entities/*.mca` across all dimensions,
/// falling back to legacy `<world_dir>/dropped_items.json` if present.
#[cfg_attr(not(test), allow(dead_code))]
#[must_use]
pub fn load_dropped_items_from_world_mca(
    world_dir: &std::path::Path,
    registries: &crate::registries::Version26_3Registries,
) -> Vec<DroppedItemEntity> {
    load_entities_from_world_mca(world_dir, registries).0
}

/// Loads dropped items and mobs from Vanilla Anvil `entities/*.mca` for a single chunk `(dim, cx, cz)`.
#[must_use]
pub fn load_entities_in_chunk_from_mca(
    world_dir: &std::path::Path,
    dim: DimensionId,
    cx: i32,
    cz: i32,
    next_eid: &mut i32,
    registries: &crate::registries::Version26_3Registries,
) -> (Vec<DroppedItemEntity>, Vec<MobEntity>) {
    let mut items = Vec::new();
    let mut mobs = Vec::new();
    let dim_dir = crate::world::dimension_dir_for(world_dir, dim);
    if let Ok(Some(compressed)) =
        crate::world::anvil::AnvilRegion::read_subdir_chunk_payload_checked(
            &dim_dir, "entities", cx, cz,
        )
    {
        decode_entities_chunk_payload(
            &compressed,
            dim,
            registries,
            next_eid,
            &mut items,
            &mut mobs,
        );
    }
    (items, mobs)
}

/// Loads dropped items and mobs from Vanilla Anvil `entities/*.mca` across all dimensions,
/// falling back to legacy `<world_dir>/dropped_items.json` for items if present.
#[must_use]
pub fn load_entities_from_world_mca(
    world_dir: &std::path::Path,
    registries: &crate::registries::Version26_3Registries,
) -> (Vec<DroppedItemEntity>, Vec<MobEntity>) {
    let mut items = Vec::new();
    let mut mobs = Vec::new();
    let mut next_eid = 10_000_i32;

    for dim in [
        DimensionId::Overworld,
        DimensionId::Nether,
        DimensionId::End,
    ] {
        let dim_dir = crate::world::dimension_dir_for(world_dir, dim);
        let entities_dir = dim_dir.join("entities");
        let Ok(entries) = std::fs::read_dir(&entities_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name_str) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !name_str.starts_with("r.") || !name_str.ends_with(".mca") {
                continue;
            }
            for compressed in crate::world::anvil::AnvilRegion::read_all_payloads_from_file(&path) {
                decode_entities_chunk_payload(
                    &compressed,
                    dim,
                    registries,
                    &mut next_eid,
                    &mut items,
                    &mut mobs,
                );
            }
        }
    }

    if items.is_empty() {
        items = load_dropped_items_from_dir(world_dir);
    }
    (items, mobs)
}

fn decode_entities_chunk_payload(
    compressed: &[u8],
    dim: DimensionId,
    registries: &crate::registries::Version26_3Registries,
    next_eid: &mut i32,
    items: &mut Vec<DroppedItemEntity>,
    mobs: &mut Vec<MobEntity>,
) {
    use flate2::read::ZlibDecoder;
    use rad_core::nbt::decode_named_nbt;
    use std::io::Read;

    let mut dec = ZlibDecoder::new(compressed).take(1024 * 1024);
    let mut raw = Vec::new();
    if dec.read_to_end(&mut raw).is_err() {
        return;
    }
    let mut cursor = raw.as_slice();
    let Ok((_, NbtTag::Compound(root))) = decode_named_nbt(&mut cursor) else {
        return;
    };
    let Some(NbtTag::List(entity_list)) = root.get("Entities") else {
        return;
    };
    for ent in entity_list {
        let NbtTag::Compound(map) = ent else {
            continue;
        };
        let Some(NbtTag::String(ent_id)) = map.get("id") else {
            continue;
        };
        let Some(NbtTag::List(pos)) = map.get("Pos") else {
            continue;
        };
        if pos.len() != 3 {
            continue;
        }
        let (NbtTag::Double(x), NbtTag::Double(y), NbtTag::Double(z)) = (&pos[0], &pos[1], &pos[2])
        else {
            continue;
        };
        let (vx, vy, vz) = match map.get("Motion") {
            Some(NbtTag::List(m)) if m.len() == 3 => match (&m[0], &m[1], &m[2]) {
                (NbtTag::Double(vx), NbtTag::Double(vy), NbtTag::Double(vz)) => (*vx, *vy, *vz),
                _ => (0.0, 0.0, 0.0),
            },
            _ => (0.0, 0.0, 0.0),
        };

        if ent_id == "minecraft:item" {
            let pickup_delay_ticks = match map.get("PickupDelay") {
                Some(NbtTag::Short(v)) => (*v).max(0) as u16,
                _ => 0,
            };
            let age_ticks = match map.get("Age") {
                Some(NbtTag::Short(v)) => (*v).max(0) as u16,
                _ => 0,
            };
            let Some(NbtTag::Compound(item_map)) = map.get("Item") else {
                continue;
            };
            let Some(NbtTag::String(item_name)) = item_map.get("id") else {
                continue;
            };
            let Some(item_id) = registries.item_by_name(item_name) else {
                continue;
            };
            let count = match item_map.get("count").or_else(|| item_map.get("Count")) {
                Some(NbtTag::Int(c)) => *c,
                Some(NbtTag::Byte(c)) => i32::from(*c),
                _ => 1,
            };
            let components = crate::net::decode_item_components_nbt(item_map);
            let eid = *next_eid;
            *next_eid += 1;
            items.push(DroppedItemEntity {
                entity_id: eid,
                uuid: Uuid::new_v3(&Uuid::NAMESPACE_OID, &eid.to_be_bytes()),
                dimension: dim,
                x: *x,
                y: *y,
                z: *z,
                vx,
                vy,
                vz,
                stack: ItemStack {
                    count,
                    item_id,
                    components,
                },
                pickup_delay_ticks,
                age_ticks,
                on_ground: false,
            });
        } else if let Some(kind) = MobKind::from_resource_name(ent_id) {
            let (yaw, pitch) = match map.get("Rotation") {
                Some(NbtTag::List(r)) if r.len() == 2 => match (&r[0], &r[1]) {
                    (NbtTag::Float(yaw), NbtTag::Float(pitch)) => (*yaw, *pitch),
                    _ => (0.0, 0.0),
                },
                _ => (0.0, 0.0),
            };
            let hp = match map.get("Health") {
                Some(NbtTag::Float(v)) => (*v).max(0.1),
                _ => kind.max_hp(),
            };
            let persistent = matches!(map.get("PersistenceRequired"), Some(NbtTag::Byte(1)));
            let named = map.contains_key("CustomName");
            let tamed = map.contains_key("Owner");
            let eid = *next_eid;
            *next_eid += 1;
            let uuid = match map.get("UUID") {
                Some(NbtTag::IntArray(arr)) if arr.len() == 4 => {
                    let mut bytes = [0u8; 16];
                    for (idx, word) in arr.iter().enumerate() {
                        bytes[idx * 4..(idx + 1) * 4].copy_from_slice(&word.to_be_bytes());
                    }
                    Uuid::from_bytes(bytes)
                }
                _ => Uuid::new_v3(&Uuid::NAMESPACE_OID, &eid.to_be_bytes()),
            };
            mobs.push(MobEntity {
                entity_id: eid,
                uuid,
                kind,
                goals: GoalSelector::for_archetype(kind.archetype()),
                dimension: dim,
                body: SmoothMobBody {
                    yaw,
                    pitch,
                    vx,
                    vy,
                    vz,
                    ..SmoothMobBody::new(*x, *y, *z)
                },
                hp,
                wander_ticks: 0,
                wander_angle: 0.0,
                flee_ticks: 0,
                love_ticks: 0,
                breed_cooldown: 0,
                baby: false,
                age_ticks: 0,
                creeper_fuse: 0,
                anger_ticks: 0,
                stuck_ticks: 0,
                idle_pause_ticks: 0,
                teleport_pending: false,
                fire_ticks: 0,
                hurt_immunity_ticks: 0,
                last_damage: 0.0,
                persistent,
                named,
                tamed,
            });
        }
    }
}

/// Persists dropped items to Vanilla Anvil `entities/*.mca` per dimension.
#[cfg_attr(not(test), allow(dead_code))]
pub fn write_dropped_items_to_world_mca(
    world_dir: &std::path::Path,
    items: &[DroppedItemEntity],
    registries: &crate::registries::Version26_3Registries,
) -> std::io::Result<()> {
    write_entities_to_world_mca(world_dir, items, &[], &[], registries)
}

/// Manifest file tracking which `entities/*.mca` chunk records `RadServer` wrote.
const ENTITIES_MANIFEST_FILE: &str = "entities_manifest.json";
/// Size of an Anvil region header (location + timestamp tables).
const ANVIL_REGION_HEADER_BYTES: usize = 8192;
/// `DataVersion` stamped into entity chunk records.
const ENTITIES_DATA_VERSION: i32 = 5023;

/// Identifies one entity chunk record across dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct EntityChunkKey {
    dimension: DimensionId,
    x: i32,
    z: i32,
}

impl EntityChunkKey {
    const fn new(dimension: DimensionId, x: i32, z: i32) -> Self {
        Self { dimension, x, z }
    }

    /// `DimensionId` only derives `PartialEq`/`Eq`, so order by its discriminant.
    const fn sort_key(self) -> (u8, i32, i32) {
        (self.dimension as u8, self.x, self.z)
    }
}

impl PartialOrd for EntityChunkKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for EntityChunkKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.sort_key().cmp(&other.sort_key())
    }
}

/// Stable identity of a one-shot world loot site, persisted across
/// sessions so consumed loot never materialises twice.
///
/// Keyed by dimension + chunk + a loot kind string (e.g. `"end_ship_elytra"`)
/// rather than by entity ID, which is session-local.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct LootSiteKey {
    /// Dimension containing the site.
    pub dimension: DimensionId,
    /// Chunk X of the site.
    pub chunk_x: i32,
    /// Chunk Z of the site.
    pub chunk_z: i32,
    /// Loot kind identifier (stable, namespaced by convention).
    pub loot: String,
}

impl LootSiteKey {
    /// Creates a loot-site key.
    #[must_use]
    pub fn new(
        dimension: DimensionId,
        chunk_x: i32,
        chunk_z: i32,
        loot: impl Into<String>,
    ) -> Self {
        Self {
            dimension,
            chunk_x,
            chunk_z,
            loot: loot.into(),
        }
    }

    /// `DimensionId` only derives `PartialEq`/`Eq`, so order by discriminant.
    const fn sort_key(&self) -> (u8, i32, i32, &str) {
        (
            self.dimension as u8,
            self.chunk_x,
            self.chunk_z,
            self.loot.as_str(),
        )
    }
}

impl PartialOrd for LootSiteKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for LootSiteKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.sort_key().cmp(&other.sort_key())
    }
}

/// Persisted set of chunks whose `entities/*.mca` records were written by `RadServer`,
/// plus one-shot loot sites already consumed.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct EntitiesManifest {
    #[serde(default)]
    chunks: Vec<EntityChunkKey>,
    #[serde(default)]
    taken_loot: Vec<LootSiteKey>,
}

fn read_persisted_manifest(world_dir: &std::path::Path) -> Option<EntitiesManifest> {
    let text = std::fs::read_to_string(world_dir.join(ENTITIES_MANIFEST_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Reads the one-shot loot sites recorded as taken in the entities manifest.
#[must_use]
pub fn read_persisted_loot_taken(
    world_dir: &std::path::Path,
) -> std::collections::BTreeSet<LootSiteKey> {
    read_persisted_manifest(world_dir)
        .map(|manifest| manifest.taken_loot.into_iter().collect())
        .unwrap_or_default()
}

fn write_entities_manifest_atomic(
    world_dir: &std::path::Path,
    chunks: &std::collections::BTreeSet<EntityChunkKey>,
    taken_loot: &std::collections::BTreeSet<LootSiteKey>,
) -> std::io::Result<()> {
    let manifest = EntitiesManifest {
        chunks: chunks.iter().copied().collect(),
        taken_loot: taken_loot.iter().cloned().collect(),
    };
    let json = serde_json::to_string_pretty(&manifest)
        .map_err(|e| std::io::Error::other(format!("serialize entities manifest: {e}")))?;
    std::fs::create_dir_all(world_dir)?;
    let tmp = world_dir.join(format!("{ENTITIES_MANIFEST_FILE}.tmp"));
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, world_dir.join(ENTITIES_MANIFEST_FILE))
}

/// Enumerates chunks that already have an entity record in `entities/*.mca`.
///
/// Used once for worlds saved before the manifest existed, so their records are
/// adopted instead of being forgotten.
fn persisted_entity_chunks(
    world_dir: &std::path::Path,
) -> std::collections::BTreeSet<EntityChunkKey> {
    use std::collections::BTreeSet;
    use std::io::Read;

    let mut chunks = BTreeSet::new();
    for dim in [
        DimensionId::Overworld,
        DimensionId::Nether,
        DimensionId::End,
    ] {
        let entities_dir = crate::world::dimension_dir_for(world_dir, dim).join("entities");
        let Ok(entries) = std::fs::read_dir(&entities_dir) else {
            continue;
        };
        for path in entries.flatten().map(|entry| entry.path()) {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Some(stem) = name
                .strip_prefix("r.")
                .and_then(|name| name.strip_suffix(".mca"))
            else {
                continue;
            };
            let mut parts = stem.split('.');
            let (Some(rx), Some(rz), None) = (parts.next(), parts.next(), parts.next()) else {
                continue;
            };
            let (Ok(rx), Ok(rz)) = (rx.parse::<i32>(), rz.parse::<i32>()) else {
                continue;
            };
            let Ok(mut file) = std::fs::File::open(&path) else {
                continue;
            };
            let mut header = [0u8; ANVIL_REGION_HEADER_BYTES];
            if file.read_exact(&mut header).is_err() {
                continue;
            }
            for slot in 0..1024 {
                let idx = slot * 4;
                let offset = (u32::from(header[idx]) << 16)
                    | (u32::from(header[idx + 1]) << 8)
                    | u32::from(header[idx + 2]);
                if offset < 2 || header[idx + 3] == 0 {
                    continue;
                }
                let lx = (slot % 32) as i32;
                let lz = (slot / 32) as i32;
                chunks.insert(EntityChunkKey::new(dim, rx * 32 + lx, rz * 32 + lz));
            }
        }
    }
    chunks
}

/// Encodes a vanilla-compatible `entities` chunk record (zlib NBT) for `(cx, cz)`.
fn encode_entities_chunk_payload(
    cx: i32,
    cz: i32,
    nbt_entities: Vec<NbtTag>,
) -> std::io::Result<Vec<u8>> {
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use rad_core::nbt::encode_named_nbt;
    use std::collections::BTreeMap;
    use std::io::Write;

    let mut root = BTreeMap::new();
    root.insert("DataVersion".to_owned(), NbtTag::Int(ENTITIES_DATA_VERSION));
    root.insert("Position".to_owned(), NbtTag::IntArray(vec![cx, cz]));
    root.insert("Entities".to_owned(), NbtTag::List(nbt_entities));

    let mut nbt_bytes = bytes::BytesMut::new();
    encode_named_nbt("", &NbtTag::Compound(root), &mut nbt_bytes)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;

    let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(&nbt_bytes)?;
    enc.finish()
}

/// Persists dropped items and mobs to Vanilla Anvil `entities/*.mca` per dimension,
/// clears records of entities removed from already-loaded chunks, and removes legacy
/// `<world_dir>/dropped_items.json` if present.
///
/// `loaded_chunks` are the chunks that held entities during this process (see
/// [`EntityManager::session_chunks`]). Records for chunks outside that set are left
/// untouched, because their entities may simply not have been loaded yet.
pub fn write_entities_to_world_mca(
    world_dir: &std::path::Path,
    items: &[DroppedItemEntity],
    mobs: &[MobEntity],
    loaded_chunks: &[(DimensionId, i32, i32)],
    registries: &crate::registries::Version26_3Registries,
) -> std::io::Result<()> {
    // Preserve the on-disk taken-loot set: this overload has no
    // `EntityManager` to source it from.
    write_entities_to_world_mca_with_loot(world_dir, items, mobs, loaded_chunks, None, registries)
}

/// [`write_entities_to_world_mca`] variant that also persists consumed
/// one-shot loot sites (pass [`EntityManager::loot_taken_sites`]).
///
/// `taken_loot: None` keeps the manifest's existing set; `Some(sites)` is
/// merged into it (the set only grows: a site is never un-consumed).
pub fn write_entities_to_world_mca_with_loot(
    world_dir: &std::path::Path,
    items: &[DroppedItemEntity],
    mobs: &[MobEntity],
    loaded_chunks: &[(DimensionId, i32, i32)],
    taken_loot: Option<&[LootSiteKey]>,
    registries: &crate::registries::Version26_3Registries,
) -> std::io::Result<()> {
    use std::collections::BTreeMap;

    let legacy = world_dir.join("dropped_items.json");
    if legacy.exists() {
        let _ = std::fs::remove_file(&legacy);
    }

    let mut by_chunk: FxHashMap<(DimensionId, i32, i32), Vec<NbtTag>> = FxHashMap::default();
    for item in items {
        let Some(item_name) = registries.item_name_by_id(item.stack.item_id) else {
            continue;
        };
        let mut item_tag = BTreeMap::new();
        item_tag.insert("id".to_owned(), NbtTag::String(item_name.to_owned()));
        item_tag.insert("count".to_owned(), NbtTag::Int(item.stack.count));
        if let Some(comp_tag) = crate::net::encode_item_components_nbt(&item.stack.components) {
            item_tag.insert("components".to_owned(), comp_tag);
        }

        let mut ent = BTreeMap::new();
        ent.insert("id".to_owned(), NbtTag::String("minecraft:item".to_owned()));
        ent.insert(
            "Pos".to_owned(),
            NbtTag::List(vec![
                NbtTag::Double(item.x),
                NbtTag::Double(item.y),
                NbtTag::Double(item.z),
            ]),
        );
        ent.insert(
            "Motion".to_owned(),
            NbtTag::List(vec![
                NbtTag::Double(item.vx),
                NbtTag::Double(item.vy),
                NbtTag::Double(item.vz),
            ]),
        );
        ent.insert(
            "PickupDelay".to_owned(),
            NbtTag::Short(item.pickup_delay_ticks.min(i16::MAX as u16) as i16),
        );
        ent.insert(
            "Age".to_owned(),
            NbtTag::Short(item.age_ticks.min(i16::MAX as u16) as i16),
        );
        ent.insert("Item".to_owned(), NbtTag::Compound(item_tag));
        let cx = (item.x.floor() as i32).div_euclid(16);
        let cz = (item.z.floor() as i32).div_euclid(16);
        by_chunk
            .entry((item.dimension, cx, cz))
            .or_default()
            .push(NbtTag::Compound(ent));
    }

    for mob in mobs {
        if mob.hp <= 0.0 {
            continue;
        }
        let b = mob.uuid.as_bytes();
        let uuid_ints = vec![
            i32::from_be_bytes([b[0], b[1], b[2], b[3]]),
            i32::from_be_bytes([b[4], b[5], b[6], b[7]]),
            i32::from_be_bytes([b[8], b[9], b[10], b[11]]),
            i32::from_be_bytes([b[12], b[13], b[14], b[15]]),
        ];
        let mut ent = BTreeMap::new();
        ent.insert(
            "id".to_owned(),
            NbtTag::String(mob.kind.resource_name().to_owned()),
        );
        ent.insert("UUID".to_owned(), NbtTag::IntArray(uuid_ints));
        ent.insert(
            "Pos".to_owned(),
            NbtTag::List(vec![
                NbtTag::Double(mob.x),
                NbtTag::Double(mob.y),
                NbtTag::Double(mob.z),
            ]),
        );
        ent.insert(
            "Motion".to_owned(),
            NbtTag::List(vec![
                NbtTag::Double(mob.vx),
                NbtTag::Double(mob.vy),
                NbtTag::Double(mob.vz),
            ]),
        );
        ent.insert(
            "Rotation".to_owned(),
            NbtTag::List(vec![NbtTag::Float(mob.yaw), NbtTag::Float(mob.pitch)]),
        );
        ent.insert("Health".to_owned(), NbtTag::Float(mob.hp));
        if mob.despawn_exempt() {
            ent.insert("PersistenceRequired".to_owned(), NbtTag::Byte(1));
        }
        let cx = (mob.x.floor() as i32).div_euclid(16);
        let cz = (mob.z.floor() as i32).div_euclid(16);
        by_chunk
            .entry((mob.dimension, cx, cz))
            .or_default()
            .push(NbtTag::Compound(ent));
    }

    let current: std::collections::BTreeSet<EntityChunkKey> = by_chunk
        .keys()
        .map(|&(dimension, x, z)| EntityChunkKey::new(dimension, x, z))
        .collect();
    let loaded: std::collections::BTreeSet<EntityChunkKey> = loaded_chunks
        .iter()
        .map(|&(dimension, x, z)| EntityChunkKey::new(dimension, x, z))
        .chain(current.iter().copied())
        .collect();

    // Adopt the previous manifest, or discover records written before it existed.
    // Then clear every tracked chunk that was loaded this session but is now empty:
    // leaving its old record would resurrect removed entities after a restart.
    let persisted = read_persisted_manifest(world_dir);
    let mut tracked = persisted
        .as_ref()
        .map(|manifest| manifest.chunks.iter().copied().collect())
        .unwrap_or_else(|| persisted_entity_chunks(world_dir));
    let mut merged_loot: std::collections::BTreeSet<LootSiteKey> = persisted
        .map(|manifest| manifest.taken_loot.into_iter().collect())
        .unwrap_or_default();
    if let Some(sites) = taken_loot {
        merged_loot.extend(sites.iter().cloned());
    }
    let stale: Vec<EntityChunkKey> = tracked
        .iter()
        .copied()
        .filter(|key| loaded.contains(key) && !current.contains(key))
        .collect();
    for key in stale {
        let dim_dir = crate::world::dimension_dir_for(world_dir, key.dimension);
        let payload = encode_entities_chunk_payload(key.x, key.z, Vec::new())?;
        crate::world::anvil::AnvilRegion::write_subdir_chunk_payload(
            &dim_dir, "entities", key.x, key.z, &payload,
        )?;
        tracked.remove(&key);
    }

    for ((dim, cx, cz), nbt_entities) in by_chunk {
        let zlib = encode_entities_chunk_payload(cx, cz, nbt_entities)?;
        let dim_dir = crate::world::dimension_dir_for(world_dir, dim);
        crate::world::anvil::AnvilRegion::write_subdir_chunk_payload(
            &dim_dir, "entities", cx, cz, &zlib,
        )?;
    }

    tracked.extend(current);
    if !tracked.is_empty()
        || !merged_loot.is_empty()
        || world_dir.join(ENTITIES_MANIFEST_FILE).exists()
    {
        write_entities_manifest_atomic(world_dir, &tracked, &merged_loot)?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_world() -> WorldState {
        let provider: std::sync::Arc<dyn rad_core::registry_provider::RegistryProvider> =
            std::sync::Arc::new(crate::registries::synthetic_26_3_test_provider());
        let regs = std::sync::Arc::new(
            crate::registries::Version26_3Registries::from_provider(provider, true).unwrap(),
        );
        WorldState::new_with_registries(None, regs)
    }

    #[test]
    fn mob_spatial_buckets_ai_and_combat_work() {
        let mut world = test_world();
        let mut mgr = EntityManager::new();

        mgr.spawn_mob(100, MobKind::Zombie, 5.5, 64.0, 0.5);
        assert_eq!(mgr.mobs_in_chunk(0, 0), &[100]);

        // Survival player at (2.0, 64.0, 0.5) should attract the zombie closer over ticks.
        let players = vec![(1, DimensionId::Overworld, 2.0, 64.0, 0.5, true)];
        let start_x = mgr.get(100).unwrap().x;
        for _ in 0..10 {
            let _ = mgr.tick(&mut world, &players);
        }
        let end_x = mgr.get(100).unwrap().x;
        assert!(end_x < start_x, "zombie should chase player toward X=2.0");

        // Damage & kill the zombie.
        let hit1 = mgr.damage_mob(100, 10.0, 1.0, 0.0).unwrap();
        assert!(!hit1.killed);
        assert_eq!(hit1.remaining_hp, 10.0);

        let hit2 = mgr.damage_mob(100, 12.0, 1.0, 0.0).unwrap();
        assert!(hit2.killed);
        assert_eq!(mgr.len(), 0);
        assert!(mgr.mobs_in_chunk(0, 0).is_empty());
    }

    #[test]
    fn hostile_mob_routes_around_wall_without_loading_extra_chunks() {
        let mut world = test_world();
        let stone = world.registries().blocks.bedrock.default_state;
        for z in -1..=1 {
            world.set_block(3, 64, z, stone);
            world.set_block(3, 65, z, stone);
        }
        // Warm up the adjacent chunk so pathfinding can inspect it without I/O.
        let _ = world.get_block(0, 64, -1);
        let before = world.loaded_chunk_count();
        let mut mgr = EntityManager::new();
        mgr.spawn_mob(100, MobKind::Zombie, 1.5, 64.0, 0.5);
        let players = [(1, DimensionId::Overworld, 5.5, 64.0, 0.5, true)];
        for _ in 0..150 {
            mgr.tick(&mut world, &players);
        }
        let mob = mgr.get(100).unwrap();
        assert!(
            mob.x > 3.5,
            "mob should navigate around the wall: ({}, {})",
            mob.x,
            mob.z
        );
        assert_eq!(world.loaded_chunk_count(), before);
    }

    #[test]
    fn passive_mob_flees_when_damaged_and_projectile_hits_mob() {
        let mut world = test_world();
        let mut mgr = EntityManager::new();

        // Pig takes damage and flees along +X.
        mgr.spawn_mob(200, MobKind::Pig, 0.5, 64.0, 0.5);
        let hit = mgr.damage_mob(200, 2.0, 1.0, 0.0).unwrap();
        assert!(!hit.killed);
        assert!(mgr.get(200).unwrap().flee_ticks > 0);
        let before_x = mgr.get(200).unwrap().x;
        for _ in 0..5 {
            let _ = mgr.tick(&mut world, &[]);
        }
        assert!(mgr.get(200).unwrap().x > before_x);

        // Arrow fired at a zombie hits and damages it, despawning the projectile.
        mgr.spawn_mob(201, MobKind::Zombie, 5.5, 64.0, 0.5);
        let entities = &world.registries().entities;
        let pkt = mgr
            .spawn_projectile(
                300,
                ProjectileKind::Arrow,
                1,
                [2.5, 65.0, 0.5],
                [1.0, 0.05, 0.0],
            )
            .to_spawn_packet_with(entities);
        assert_eq!(pkt.entity_id.0, 300);
        assert_eq!(mgr.projectile_count(), 1);

        for _ in 0..10 {
            let _ = mgr.tick(&mut world, &[]);
        }
        assert_eq!(mgr.projectile_count(), 0);
        assert!(mgr.get(201).unwrap().hp < MobKind::Zombie.max_hp());
    }

    #[test]
    fn mob_and_projectile_pause_outside_simulation_area_and_resume_inside() {
        let mut world = test_world();
        let mut mgr = EntityManager::new();

        // Spawn mob and projectile in chunk (3, 0) at x=50.5 (y=70 in air so gravity would move them)
        mgr.spawn_mob(400, MobKind::Zombie, 50.5, 70.0, 0.5);
        mgr.spawn_projectile(
            401,
            ProjectileKind::Arrow,
            1,
            [50.5, 70.0, 0.5],
            [0.5, 0.0, 0.0],
        );

        // Player at (0.5, 0.5) with simulation_distance=1 covers chunks -1..=1 (chunk (3, 0) is inactive)
        let far_area = SimulationArea::new(1, [(DimensionId::Overworld, 0.5, 0.5)]);
        for _ in 0..20 {
            let events = mgr.tick_in_area(&mut world, &[], &far_area);
            assert!(events.is_empty());
        }
        assert_eq!(mgr.get(400).unwrap().y, 70.0);
        assert_eq!(mgr.projectile_count(), 1);

        // Player moves to chunk (3, 0): mob falls and projectile advances
        let near_area = SimulationArea::new(1, [(DimensionId::Overworld, 50.5, 0.5)]);
        let events = mgr.tick_in_area(&mut world, &[], &near_area);
        assert!(!events.is_empty());
        assert!(mgr.get(400).unwrap().y < 70.0);
    }

    #[test]
    fn bucket_snapshot_excludes_far_mobs_and_preserves_inactive_paths() {
        let mut world = test_world();
        let mut mgr = EntityManager::new();

        // Near mob in chunk (0, 0), far mob in chunk (10, 0); both airborne.
        mgr.spawn_mob(500, MobKind::Zombie, 0.5, 70.0, 0.5);
        mgr.spawn_mob(501, MobKind::Zombie, 160.5, 70.0, 0.5);
        assert_eq!(mgr.mobs_in_chunk(10, 0), &[501]);
        assert!(
            mgr.live_entity_chunks()
                .contains(&(DimensionId::Overworld, 10, 0))
        );

        // A cached path for the far mob must survive ticks of a distant area.
        mgr.mob_paths.insert(
            501,
            MobPath {
                goal: GridPos::new(164, 70, 0),
                points: VecDeque::from([GridPos::new(161, 70, 0), GridPos::new(162, 70, 0)]),
            },
        );

        let far_area = SimulationArea::new(1, [(DimensionId::Overworld, 0.5, 0.5)]);
        for _ in 0..5 {
            let events = mgr.tick_in_area(&mut world, &[], &far_area);
            assert!(
                events
                    .iter()
                    .all(|ev| !matches!(ev, MobTickEvent::Moved { entity_id: 501, .. })),
                "far mob must not tick under a distant area: {events:?}"
            );
        }
        assert!(mgr.get(500).unwrap().y < 70.0, "near mob should fall");
        assert_eq!(mgr.get(501).unwrap().y, 70.0, "far mob must be untouched");

        // VecDeque path consumed from the front in O(1).
        let path = mgr.mob_paths.get_mut(&501).unwrap();
        assert_eq!(path.points.front(), Some(&GridPos::new(161, 70, 0)));
        assert_eq!(path.points.pop_front(), Some(GridPos::new(161, 70, 0)));
        assert_eq!(path.points.len(), 1);

        // Killing the far mob clears both its bucket entry and its path.
        let hit = mgr.damage_mob(501, 999.0, 1.0, 0.0).unwrap();
        assert!(hit.killed);
        assert!(mgr.mobs_in_chunk(10, 0).is_empty());
        assert!(!mgr.mob_paths.contains_key(&501));
    }

    #[test]
    fn projectile_hits_mob_in_neighbor_chunk_via_buckets() {
        let mut world = test_world();
        let mut mgr = EntityManager::new();

        // Zombie sits in chunk (1, 0); the arrow starts in chunk (0, 0) and
        // must still hit it through the neighbor-chunk bucket lookup.
        mgr.spawn_mob(600, MobKind::Zombie, 16.5, 64.0, 0.5);
        assert_eq!(mgr.mobs_in_chunk(1, 0), &[600]);
        assert!(mgr.mobs_in_chunk(0, 0).is_empty());
        mgr.spawn_projectile(
            601,
            ProjectileKind::Arrow,
            1,
            [14.5, 65.0, 0.5],
            [1.0, 0.05, 0.0],
        );

        for _ in 0..10 {
            let _ = mgr.tick(&mut world, &[]);
        }
        assert_eq!(mgr.projectile_count(), 0);
        assert!(mgr.get(600).unwrap().hp < MobKind::Zombie.max_hp());
    }

    #[test]
    fn dropped_item_buckets_track_spawn_merge_across_chunks_and_removal() {
        use rad_core::packet::play::ItemComponentPatch;
        let mut world = test_world();
        // Floors under chunk (0, 0) and chunk (1, 0) at y=63.
        world.set_block_in(DimensionId::Overworld, 15, 63, 0, 1);
        world.set_block_in(DimensionId::Overworld, 16, 63, 0, 1);

        let mut mgr = EntityManager::new();
        let stack = |count: i32| ItemStack {
            item_id: 5,
            count,
            components: ItemComponentPatch::default(),
        };
        assert!(
            mgr.spawn_dropped_item_in(
                DimensionId::Overworld,
                700,
                [15.8, 65.0, 0.5],
                [0.0, 0.0, 0.0],
                stack(2),
                40,
            )
            .is_some()
        );
        assert!(
            mgr.spawn_dropped_item_in(
                DimensionId::Overworld,
                701,
                [16.2, 65.0, 0.5],
                [0.0, 0.0, 0.0],
                stack(3),
                40,
            )
            .is_some()
        );
        assert_eq!(
            mgr.dropped_chunk_buckets[&(DimensionId::Overworld, 0, 0)].as_slice(),
            &[700]
        );
        assert_eq!(
            mgr.dropped_chunk_buckets[&(DimensionId::Overworld, 1, 0)].as_slice(),
            &[701]
        );

        // Merge reaches across the chunk boundary via neighbor buckets.
        let area = SimulationArea::new(2, [(DimensionId::Overworld, 0.5, 0.5)]);
        let mut saw_merge = false;
        for _ in 0..20 {
            for ev in mgr.tick_in_area(&mut world, &[], &area) {
                if let MobTickEvent::ItemMerged {
                    kept_entity_id,
                    removed_entity_id,
                    stack,
                    ..
                } = ev
                {
                    assert_eq!(kept_entity_id, 700);
                    assert_eq!(removed_entity_id, 701);
                    assert_eq!(stack.count, 5);
                    saw_merge = true;
                }
            }
        }
        assert!(saw_merge);
        assert_eq!(mgr.dropped_item_count(), 1);
        assert!(
            !mgr.dropped_chunk_buckets
                .contains_key(&(DimensionId::Overworld, 1, 0)),
            "absorbed item's bucket must be gone"
        );
        assert_eq!(
            mgr.dropped_chunk_buckets[&(DimensionId::Overworld, 0, 0)].as_slice(),
            &[700]
        );

        // Removal (pickup/despawn API) clears the bucket entry too.
        assert!(mgr.remove_dropped_item(700).is_some());
        assert!(mgr.dropped_chunk_buckets.is_empty());
        assert!(
            !mgr.live_entity_chunks()
                .contains(&(DimensionId::Overworld, 0, 0))
        );
    }

    #[test]
    fn dropped_item_physics_merging_and_component_isolation() {
        use rad_core::packet::play::ItemComponentPatch;
        let mut world = test_world();
        // Solid floor at y=63 so items spawned at y=65 rest at y=64
        world.set_block_in(DimensionId::Overworld, 0, 63, 0, 1);

        let mut mgr = EntityManager::new();
        let plain_a = ItemStack {
            item_id: 5,
            count: 2,
            components: ItemComponentPatch::default(),
        };
        let plain_b = ItemStack {
            item_id: 5,
            count: 3,
            components: ItemComponentPatch::default(),
        };
        let named = ItemStack {
            item_id: 5,
            count: 1,
            components: ItemComponentPatch {
                custom_name: Some("Special Plank".to_owned()),
                ..Default::default()
            },
        };

        assert!(
            mgr.spawn_dropped_item_in(
                DimensionId::Overworld,
                100,
                [0.5, 65.0, 0.5],
                [0.0, 0.0, 0.0],
                plain_a,
                40,
            )
            .is_some()
        );
        assert!(
            mgr.spawn_dropped_item_in(
                DimensionId::Overworld,
                101,
                [0.6, 65.0, 0.5],
                [0.0, 0.0, 0.0],
                plain_b,
                40,
            )
            .is_some()
        );
        assert!(
            mgr.spawn_dropped_item_in(
                DimensionId::Overworld,
                102,
                [0.6, 65.0, 0.5],
                [0.0, 0.0, 0.0],
                named,
                40,
            )
            .is_some()
        );

        let area = SimulationArea::new(2, [(DimensionId::Overworld, 0.5, 0.5)]);
        let mut saw_merge = false;
        for _ in 0..20 {
            let events = mgr.tick_in_area(&mut world, &[], &area);
            for ev in events {
                if let MobTickEvent::ItemMerged {
                    kept_entity_id,
                    removed_entity_id,
                    stack,
                    ..
                } = ev
                {
                    assert_eq!(kept_entity_id, 100);
                    assert_eq!(removed_entity_id, 101);
                    assert_eq!(stack.count, 5);
                    saw_merge = true;
                }
            }
        }
        assert!(saw_merge);
        // Compatible plain stacks merged into 100 (count=5), named stack 102 stayed separate
        assert_eq!(mgr.dropped_item_count(), 2);
        let kept = mgr.get_dropped_item_mut(100).unwrap();
        assert_eq!(kept.stack.count, 5);
        assert!(kept.on_ground);
        assert_eq!(kept.pickup_delay_ticks, 20);
        let separate = mgr.get_dropped_item_mut(102).unwrap();
        assert_eq!(separate.stack.count, 1);
        assert_eq!(
            separate.stack.components.custom_name.as_deref(),
            Some("Special Plank")
        );
    }

    #[test]
    fn dropped_items_vanilla_entities_mca_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "rad-entities-mca-{}-{}",
            std::process::id(),
            crate::net::unique_tmp_suffix()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let provider: std::sync::Arc<dyn rad_core::registry_provider::RegistryProvider> =
            std::sync::Arc::new(crate::registries::synthetic_26_3_test_provider());
        let regs = crate::registries::Version26_3Registries::from_provider(provider, true)
            .expect("synthetic registries");
        let item_id = regs.item_by_name("minecraft:cobblestone").unwrap_or(1);

        let items = vec![DroppedItemEntity {
            entity_id: 1,
            uuid: Uuid::from_u128(1),
            dimension: DimensionId::Overworld,
            x: 8.5,
            y: 64.25,
            z: -3.75,
            vx: 0.05,
            vy: 0.2,
            vz: -0.05,
            stack: ItemStack {
                count: 12,
                item_id,
                components: Default::default(),
            },
            pickup_delay_ticks: 10,
            age_ticks: 5,
            on_ground: false,
        }];

        write_dropped_items_to_world_mca(&dir, &items, &regs).unwrap();
        assert!(dir.join("entities").join("r.0.-1.mca").exists());
        assert!(!dir.join("dropped_items.json").exists());

        let loaded = load_dropped_items_from_world_mca(&dir, &regs);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].stack.item_id, item_id);
        assert_eq!(loaded[0].stack.count, 12);
        assert_eq!(loaded[0].pickup_delay_ticks, 10);
        assert_eq!(loaded[0].age_ticks, 5);
        assert!((loaded[0].x - 8.5).abs() < f64::EPSILON);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn removed_entities_do_not_resurrect_after_resave() {
        let dir = std::env::temp_dir().join(format!(
            "rad-entities-stale-{}-{}",
            std::process::id(),
            crate::net::unique_tmp_suffix()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let provider: std::sync::Arc<dyn rad_core::registry_provider::RegistryProvider> =
            std::sync::Arc::new(crate::registries::synthetic_26_3_test_provider());
        let regs = crate::registries::Version26_3Registries::from_provider(provider, true)
            .expect("synthetic registries");
        let item_id = regs.item_by_name("minecraft:cobblestone").unwrap_or(1);

        let item = DroppedItemEntity {
            entity_id: 7,
            uuid: Uuid::from_u128(7),
            dimension: DimensionId::Overworld,
            x: 8.5,
            y: 64.0,
            z: 8.5,
            vx: 0.0,
            vy: 0.0,
            vz: 0.0,
            stack: ItemStack {
                count: 1,
                item_id,
                components: Default::default(),
            },
            pickup_delay_ticks: 0,
            age_ticks: 0,
            on_ground: false,
        };

        write_entities_to_world_mca(&dir, &[item], &[], &[(DimensionId::Overworld, 0, 0)], &regs)
            .unwrap();
        assert_eq!(load_dropped_items_from_world_mca(&dir, &regs).len(), 1);

        // Entity was picked up/despawned: saving again must clear its old record.
        write_entities_to_world_mca(&dir, &[], &[], &[(DimensionId::Overworld, 0, 0)], &regs)
            .unwrap();
        let reloaded = load_dropped_items_from_world_mca(&dir, &regs);
        assert!(
            reloaded.is_empty(),
            "removed item resurrected from stale entities record"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn one_shot_loot_taken_set_marks_on_removal_and_survives_manifest_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "rad-loot-taken-{}-{}",
            std::process::id(),
            crate::net::unique_tmp_suffix()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let provider: std::sync::Arc<dyn rad_core::registry_provider::RegistryProvider> =
            std::sync::Arc::new(crate::registries::synthetic_26_3_test_provider());
        let regs = crate::registries::Version26_3Registries::from_provider(provider, true)
            .expect("synthetic registries");
        let item_id = regs.item_by_name("minecraft:elytra").unwrap_or(1);

        let site = LootSiteKey::new(DimensionId::End, 3, -2, "end_ship_elytra");
        let mut mgr = EntityManager::new();
        assert!(
            mgr.spawn_dropped_item_in(
                DimensionId::End,
                55,
                [49.5, 70.5, -31.5],
                [0.0, 0.0, 0.0],
                ItemStack {
                    count: 1,
                    item_id,
                    components: Default::default(),
                },
                0,
            )
            .is_some()
        );
        assert!(!mgr.is_loot_site_taken(&site));
        // Tagging requires a live item.
        assert!(!mgr.tag_one_shot_loot_item(999, site.clone()));
        assert!(mgr.tag_one_shot_loot_item(55, site.clone()));
        // Re-spawning the same ID detaches (not consumes) the old tag.
        assert!(
            mgr.spawn_dropped_item_in(
                DimensionId::End,
                55,
                [49.5, 70.5, -31.5],
                [0.0, 0.0, 0.0],
                ItemStack {
                    count: 1,
                    item_id,
                    components: Default::default(),
                },
                0,
            )
            .is_some()
        );
        assert!(!mgr.is_loot_site_taken(&site));
        // Removal of an untagged item never marks a site.
        assert!(mgr.remove_dropped_item(55).is_some());
        assert!(!mgr.is_loot_site_taken(&site));

        // Tagged removal marks the site taken.
        assert!(
            mgr.spawn_dropped_item_in(
                DimensionId::End,
                56,
                [49.5, 70.5, -31.5],
                [0.0, 0.0, 0.0],
                ItemStack {
                    count: 1,
                    item_id,
                    components: Default::default(),
                },
                0,
            )
            .is_some()
        );
        assert!(mgr.tag_one_shot_loot_item(56, site.clone()));
        assert!(mgr.remove_dropped_item(56).is_some());
        assert!(mgr.is_loot_site_taken(&site));

        // Persist, then adopt in a fresh manager.
        write_entities_to_world_mca_with_loot(
            &dir,
            &[],
            &[],
            &[],
            Some(&mgr.loot_taken_sites()),
            &regs,
        )
        .unwrap();
        let mut reloaded = EntityManager::new();
        reloaded.adopt_loot_taken_from_world(&dir);
        assert!(reloaded.is_loot_site_taken(&site));

        // The manifest-preserving overload keeps the taken set.
        write_entities_to_world_mca(&dir, &[], &[], &[], &regs).unwrap();
        let mut again = EntityManager::new();
        again.adopt_loot_taken_from_world(&dir);
        assert!(
            again.is_loot_site_taken(&site),
            "plain save must not erase consumed one-shot loot"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn save_keeps_entities_in_unrelated_chunks() {
        let dir = std::env::temp_dir().join(format!(
            "rad-entities-unrelated-{}-{}",
            std::process::id(),
            crate::net::unique_tmp_suffix()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let provider: std::sync::Arc<dyn rad_core::registry_provider::RegistryProvider> =
            std::sync::Arc::new(crate::registries::synthetic_26_3_test_provider());
        let regs = crate::registries::Version26_3Registries::from_provider(provider, true)
            .expect("synthetic registries");
        let item_id = regs.item_by_name("minecraft:cobblestone").unwrap_or(1);
        let item_at = |entity_id: i32, x: f64, z: f64, count: i32| DroppedItemEntity {
            entity_id,
            uuid: Uuid::from_u128(entity_id as u128),
            dimension: DimensionId::Overworld,
            x,
            y: 64.0,
            z,
            vx: 0.0,
            vy: 0.0,
            vz: 0.0,
            stack: ItemStack {
                count,
                item_id,
                components: Default::default(),
            },
            pickup_delay_ticks: 0,
            age_ticks: 0,
            on_ground: false,
        };
        let removed = item_at(8, 0.5, 0.5, 1); // chunk (0, 0)
        let kept = item_at(9, 40.5, 40.5, 2); // chunk (2, 2)
        let loaded = [
            (DimensionId::Overworld, 0, 0),
            (DimensionId::Overworld, 2, 2),
        ];

        write_entities_to_world_mca(&dir, &[removed, kept.clone()], &[], &loaded, &regs).unwrap();
        assert_eq!(load_dropped_items_from_world_mca(&dir, &regs).len(), 2);

        write_entities_to_world_mca(&dir, &[kept], &[], &loaded, &regs).unwrap();
        let reloaded = load_dropped_items_from_world_mca(&dir, &regs);
        assert_eq!(
            reloaded.len(),
            1,
            "unrelated chunk's entity must still save"
        );
        assert_eq!(reloaded[0].stack.count, 2);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn save_leaves_records_of_unloaded_chunks_untouched() {
        let dir = std::env::temp_dir().join(format!(
            "rad-entities-unloaded-{}-{}",
            std::process::id(),
            crate::net::unique_tmp_suffix()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let provider: std::sync::Arc<dyn rad_core::registry_provider::RegistryProvider> =
            std::sync::Arc::new(crate::registries::synthetic_26_3_test_provider());
        let regs = crate::registries::Version26_3Registries::from_provider(provider, true)
            .expect("synthetic registries");
        let item_id = regs.item_by_name("minecraft:cobblestone").unwrap_or(1);
        let item = DroppedItemEntity {
            entity_id: 11,
            uuid: Uuid::from_u128(11),
            dimension: DimensionId::Overworld,
            x: 8.5,
            y: 64.0,
            z: 8.5,
            vx: 0.0,
            vy: 0.0,
            vz: 0.0,
            stack: ItemStack {
                count: 1,
                item_id,
                components: Default::default(),
            },
            pickup_delay_ticks: 0,
            age_ticks: 0,
            on_ground: false,
        };

        write_entities_to_world_mca(&dir, &[item], &[], &[(DimensionId::Overworld, 0, 0)], &regs)
            .unwrap();

        // Chunk (0, 0) was never loaded in this session, so its record must survive.
        write_entities_to_world_mca(&dir, &[], &[], &[(DimensionId::Overworld, 2, 2)], &regs)
            .unwrap();
        assert_eq!(load_dropped_items_from_world_mca(&dir, &regs).len(), 1);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn mobs_and_items_vanilla_entities_mca_roundtrip() {
        let dir = std::env::temp_dir().join(format!("rad_mobs_mca_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let provider: std::sync::Arc<dyn rad_core::registry_provider::RegistryProvider> =
            std::sync::Arc::new(crate::registries::synthetic_26_3_test_provider());
        let regs = crate::registries::Version26_3Registries::from_provider(provider, true).unwrap();

        let mob_uuid = Uuid::new_v3(&Uuid::NAMESPACE_OID, b"pig-1");
        let mobs = vec![MobEntity {
            entity_id: 42,
            uuid: mob_uuid,
            kind: MobKind::Pig,
            goals: GoalSelector::for_archetype(MobKind::Pig.archetype()),
            dimension: DimensionId::Overworld,
            body: SmoothMobBody {
                yaw: 45.0,
                pitch: -10.0,
                ..SmoothMobBody::new(12.25, 64.0, 7.5)
            },
            hp: 8.5,
            wander_ticks: 0,
            wander_angle: 0.0,
            flee_ticks: 0,
            love_ticks: 0,
            breed_cooldown: 0,
            baby: false,
            age_ticks: 0,
            creeper_fuse: 0,
            anger_ticks: 0,
            stuck_ticks: 0,
            idle_pause_ticks: 0,
            teleport_pending: false,
            fire_ticks: 0,
            hurt_immunity_ticks: 0,
            last_damage: 0.0,
            persistent: false,
            named: false,
            tamed: false,
        }];

        write_entities_to_world_mca(&dir, &[], &mobs, &[(DimensionId::Overworld, 0, 0)], &regs)
            .unwrap();
        assert!(dir.join("entities").join("r.0.0.mca").exists());

        let (loaded_items, loaded_mobs) = load_entities_from_world_mca(&dir, &regs);
        assert!(loaded_items.is_empty());
        assert_eq!(loaded_mobs.len(), 1);
        assert_eq!(loaded_mobs[0].kind, MobKind::Pig);
        assert_eq!(loaded_mobs[0].uuid, mob_uuid);
        assert!((loaded_mobs[0].hp - 8.5).abs() < f32::EPSILON);
        assert!((loaded_mobs[0].x - 12.25).abs() < f64::EPSILON);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn passive_mob_breeding_spawns_baby_and_sets_cooldown() {
        let mut mgr = EntityManager::default();
        mgr.spawn_mob(1, MobKind::Cow, 0.0, 64.0, 0.0);
        mgr.spawn_mob(2, MobKind::Cow, 2.0, 64.0, 0.0);

        // Wrong food does not trigger love mode; wheat does
        assert!(!mgr.try_feed_mob(1, "minecraft:carrot"));
        assert!(mgr.try_feed_mob(1, "minecraft:wheat"));
        assert!(!mgr.try_feed_mob(1, "minecraft:wheat")); // already in love
        assert!(mgr.try_feed_mob(2, "minecraft:wheat"));

        let mut next_id = 100;
        let babies = mgr.step_breeding(|| {
            next_id += 1;
            next_id
        });
        assert_eq!(babies.len(), 1);
        assert_eq!(babies[0].3, MobKind::Cow);
        let child = mgr.get(babies[0].1).unwrap();
        assert!(child.baby);
        assert_eq!(child.age_ticks, -24_000);
        assert_eq!(mgr.get(1).unwrap().love_ticks, 0);
        assert_eq!(mgr.get(1).unwrap().breed_cooldown, 6000);
        assert!(!mgr.try_feed_mob(1, "minecraft:wheat")); // on cooldown
    }

    #[test]
    fn natural_spawning_respects_day_night_and_mob_cap() {
        let mut world = test_world();
        let regs = std::sync::Arc::clone(world.registries());
        let mut mgr = EntityManager::default();
        let mut next_id = 500;

        // Daytime spawns passive mob
        let day_mob = mgr
            .try_natural_spawn(
                &mut world,
                regs.provider().as_ref(),
                DimensionId::Overworld,
                0.5,
                0.5,
                100,
                false,
                2,
                10,
                || {
                    next_id += 1;
                    next_id
                },
            )
            .expect("daytime should spawn passive mob");
        assert!(!day_mob.3.is_hostile());

        // Nighttime peaceful (difficulty 0) does not spawn hostile mob
        assert!(
            mgr.try_natural_spawn(
                &mut world,
                regs.provider().as_ref(),
                DimensionId::Overworld,
                0.5,
                0.5,
                200,
                true,
                0,
                10,
                || {
                    next_id += 1;
                    next_id
                },
            )
            .is_none()
        );

        // Nighttime normal (difficulty 2) spawns hostile mob
        let night_mob = mgr
            .try_natural_spawn(
                &mut world,
                regs.provider().as_ref(),
                DimensionId::Overworld,
                0.5,
                0.5,
                300,
                true,
                2,
                10,
                || {
                    next_id += 1;
                    next_id
                },
            )
            .expect("nighttime should spawn hostile mob");
        assert!(night_mob.3.is_hostile());

        // Cap respected
        assert!(
            mgr.try_natural_spawn(
                &mut world,
                regs.provider().as_ref(),
                DimensionId::Overworld,
                0.5,
                0.5,
                400,
                false,
                2,
                2,
                || {
                    next_id += 1;
                    next_id
                },
            )
            .is_none()
        );
    }

    #[test]
    fn despawn_far_mobs_respects_persistence_exemptions() {
        let mut mgr = EntityManager::new();
        mgr.spawn_mob(1, MobKind::Zombie, 500.0, 64.0, 0.5);
        mgr.spawn_mob(2, MobKind::Pig, 500.0, 64.0, 0.5);
        mgr.spawn_mob(3, MobKind::Wolf, 500.0, 64.0, 0.5);
        mgr.spawn_mob(4, MobKind::Cow, 500.0, 64.0, 0.5);
        mgr.spawn_mob(5, MobKind::Villager, 500.0, 64.0, 0.5);
        mgr.mobs.get_mut(&2).unwrap().named = true;
        mgr.mobs.get_mut(&3).unwrap().tamed = true;
        assert!(mgr.set_mob_persistent(4, true));

        let doomed = mgr.despawn_far_mobs(
            &[(DimensionId::Overworld, 0.0, 64.0, 0.0)],
            MOB_DESPAWN_RADIUS,
        );
        assert_eq!(doomed, vec![(DimensionId::Overworld, 1)]);
        assert!(mgr.get(2).is_some(), "named mobs never despawn");
        assert!(mgr.get(3).is_some(), "tamed mobs never despawn");
        assert!(mgr.get(4).is_some(), "persistent mobs never despawn");
        assert!(mgr.get(5).is_some(), "villagers never despawn");
    }

    #[test]
    fn combat_audit_attack_damage_knockback_resistance_and_guards() {
        assert_eq!(MobKind::Zombie.attack_damage(), 3.0);
        assert_eq!(MobKind::Enderman.attack_damage(), 7.0);
        assert_eq!(MobKind::Creeper.attack_damage(), 0.0);
        assert_eq!(MobKind::Enderman.knockback_resistance(), 1.0);
        assert_eq!(MobKind::IronGolem.knockback_resistance(), 1.0);
        assert_eq!(MobKind::Zombie.knockback_resistance(), 0.0);

        let mut mgr = EntityManager::new();
        mgr.spawn_mob(10, MobKind::Enderman, 0.5, 64.0, 0.5);
        mgr.spawn_mob(11, MobKind::Zombie, 0.5, 64.0, 0.5);

        // Invalid amounts are rejected outright.
        assert!(mgr.damage_mob(11, 0.0, 1.0, 0.0).is_none());
        assert!(mgr.damage_mob(11, f32::NAN, 1.0, 0.0).is_none());

        // Knockback-resistant mobs take damage but no knockback pop.
        let outcome = mgr.damage_mob(10, 4.0, 1.0, 0.0).unwrap();
        assert_eq!(outcome.knockback_vx, 0);
        assert_eq!(outcome.knockback_vy, 0);
        assert_eq!(mgr.get(10).unwrap().vy, 0.0);

        // Regular mobs keep full knockback.
        let outcome = mgr.damage_mob(11, 4.0, 1.0, 0.0).unwrap();
        assert!(outcome.knockback_vx > 0);
        assert!(outcome.knockback_vy > 0);
    }

    #[test]
    fn hurt_immunity_absorbs_equal_hits_stronger_hit_replaces() {
        let mut world = test_world();
        let mut mgr = EntityManager::new();
        mgr.spawn_mob(77, MobKind::Zombie, 0.5, 64.0, 0.5);

        // First hit lands: 20 -> 15, immunity window opens.
        let hit = mgr.damage_mob(77, 5.0, 1.0, 0.0).unwrap();
        assert_eq!(hit.remaining_hp, 15.0);
        assert_eq!(
            mgr.get(77).unwrap().hurt_immunity_ticks,
            HURT_IMMUNITY_TICKS
        );
        assert_eq!(mgr.get(77).unwrap().last_damage, 5.0);

        // Equal and weaker hits inside the window are absorbed.
        assert!(mgr.damage_mob(77, 5.0, 1.0, 0.0).is_none());
        assert!(mgr.damage_mob(77, 4.0, 1.0, 0.0).is_none());
        assert_eq!(mgr.get(77).unwrap().hp, 15.0);

        // A stronger hit replaces: full amount lands, window restarts.
        let hit = mgr.damage_mob(77, 8.0, 1.0, 0.0).unwrap();
        assert_eq!(hit.remaining_hp, 7.0);
        assert_eq!(mgr.get(77).unwrap().last_damage, 8.0);
        assert!(mgr.damage_mob(77, 8.0, 1.0, 0.0).is_none());

        // Tick-advanced past the window, an equal hit lands again.
        for _ in 0..HURT_IMMUNITY_TICKS {
            let _ = mgr.tick(&mut world, &[]);
        }
        assert_eq!(mgr.get(77).unwrap().hurt_immunity_ticks, 0);
        let hit = mgr.damage_mob(77, 8.0, 1.0, 0.0).unwrap();
        assert!(hit.killed, "7 hp - 8 dmg must kill");
    }

    #[test]
    fn fast_projectile_does_not_tunnel_past_mob() {
        let mut world = test_world();
        let mut mgr = EntityManager::new();
        mgr.spawn_mob(201, MobKind::Zombie, 5.5, 64.0, 0.5);
        mgr.spawn_projectile(
            300,
            ProjectileKind::Arrow,
            999,
            [2.5, 65.0, 0.5],
            [3.0, 0.05, 0.0],
        );
        for _ in 0..3 {
            let _ = mgr.tick(&mut world, &[]);
        }
        assert_eq!(
            mgr.projectile_count(),
            0,
            "arrow must have hit, not tunneled"
        );
        let zombie = mgr.get(201).expect("zombie survives one arrow");
        assert!(zombie.hp < MobKind::Zombie.max_hp(), "arrow damage applied");
    }

    #[test]
    fn natural_spawn_uses_stored_light_torch_pad_blocks_monsters() {
        let mut world = test_world();
        let regs = std::sync::Arc::clone(world.registries());

        // Replicate the deterministic candidate pick for tick 300.
        let hash = 300u64.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(17);
        let angle = ((hash & 0xFFFF) as f64 / 65535.0) * std::f64::consts::TAU;
        let dist = 24.0 + (((hash >> 16) & 0xFF) as f64 / 255.0) * 10.0;
        let bx = (0.5 + angle.cos() * dist).floor() as i32;
        let bz = (0.5 + angle.sin() * dist).floor() as i32;
        let ground_y = (1..=160)
            .rev()
            .find(|&y| world.get_block_in(DimensionId::Overworld, bx, y, bz) != 0)
            .expect("candidate column has ground");

        // Control: dark night pad spawns a hostile mob.
        let mut next_id = 700;
        let mut control = EntityManager::new();
        let spawned = control
            .try_natural_spawn(
                &mut world,
                regs.provider().as_ref(),
                DimensionId::Overworld,
                0.5,
                0.5,
                300,
                true,
                2,
                10,
                || {
                    next_id += 1;
                    next_id
                },
            )
            .expect("dark pad should spawn a night monster");
        assert!(spawned.3.is_hostile());

        // Torch the pad: stored block light at the feet cell rises, which
        // the canonical stored-light rule must reject for monsters.
        let torch = world.registries().blocks.redstone_torch.default_state;
        world.set_block(bx, ground_y, bz, torch);
        let stored = world
            .combined_light_at(DimensionId::Overworld, bx, ground_y + 1, bz)
            .expect("set_block populates stored light");
        assert!(
            stored > 0,
            "torch pad must have stored block light, got {stored}"
        );

        let mut lit = EntityManager::new();
        assert!(
            lit.try_natural_spawn(
                &mut world,
                regs.provider().as_ref(),
                DimensionId::Overworld,
                0.5,
                0.5,
                300,
                true,
                2,
                10,
                || {
                    next_id += 1;
                    next_id
                },
            )
            .is_none(),
            "stored-light rule must deny monsters on a torch-lit pad"
        );
    }

    #[test]
    fn persistent_mob_survives_entities_mca_roundtrip() {
        let dir = std::env::temp_dir().join(format!("rad_persist_mca_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let provider: std::sync::Arc<dyn rad_core::registry_provider::RegistryProvider> =
            std::sync::Arc::new(crate::registries::synthetic_26_3_test_provider());
        let regs = crate::registries::Version26_3Registries::from_provider(provider, true).unwrap();

        let mut mgr = EntityManager::new();
        mgr.spawn_mob(42, MobKind::Villager, 12.25, 64.0, 7.5);
        mgr.mobs.get_mut(&42).unwrap().named = true;
        let mobs: Vec<MobEntity> = mgr.all_mobs().cloned().collect();

        write_entities_to_world_mca(&dir, &[], &mobs, &[(DimensionId::Overworld, 0, 0)], &regs)
            .unwrap();
        let (_, loaded) = load_entities_from_world_mca(&dir, &regs);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].kind, MobKind::Villager);
        assert!(loaded[0].persistent, "PersistenceRequired round-trips");
        assert!(loaded[0].despawn_exempt());

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
