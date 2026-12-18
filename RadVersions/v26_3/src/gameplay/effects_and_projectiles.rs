//! Vanilla projectile physics and hit resolution (arrows, tridents, pearls, potions, fireballs),
//! plus the status-effect registry, stacking rules and per-effect mechanics.

/// Supported projectile archetypes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectileKind {
    /// Arrow (bow/crossbow).
    Arrow,
    /// Thrown trident.
    Trident,
    /// Thrown snowball.
    Snowball,
    /// Thrown egg.
    Egg,
    /// Ender pearl.
    EnderPearl,
    /// Splash or lingering potion.
    SplashPotion,
    /// Fireball (ghast/blaze/dragon).
    Fireball,
}

impl ProjectileKind {
    /// Per-tick gravity applied to this projectile.
    #[must_use]
    pub const fn gravity(self) -> f64 {
        match self {
            Self::Arrow | Self::Trident | Self::SplashPotion => 0.05,
            Self::Snowball | Self::Egg | Self::EnderPearl => 0.03,
            Self::Fireball => 0.0,
        }
    }

    /// Per-tick air drag applied to this projectile.
    #[must_use]
    pub const fn drag(self) -> f64 {
        match self {
            Self::Fireball => 0.95,
            _ => 0.99,
        }
    }

    /// Whether the projectile sticks into the block it hits.
    #[must_use]
    pub const fn sticks_in_blocks(self) -> bool {
        matches!(self, Self::Arrow | Self::Trident)
    }
}

/// Flying state of one projectile.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProjectileState {
    /// Projectile archetype.
    pub kind: ProjectileKind,
    /// World X.
    pub x: f64,
    /// World Y.
    pub y: f64,
    /// World Z.
    pub z: f64,
    /// Velocity X (blocks/tick).
    pub vx: f64,
    /// Velocity Y (blocks/tick).
    pub vy: f64,
    /// Velocity Z (blocks/tick).
    pub vz: f64,
    /// Stuck in a block (no further motion).
    pub in_ground: bool,
}

impl ProjectileState {
    /// Advances position by velocity, then applies drag and gravity
    /// (vanilla order: move, then `v *= drag`, `vy = vy * drag - gravity`).
    pub fn step_tick(&mut self) {
        if self.in_ground {
            return;
        }
        self.x += self.vx;
        self.y += self.vy;
        self.z += self.vz;
        let drag = self.kind.drag();
        self.vx *= drag;
        self.vy = self.vy * drag - self.kind.gravity();
        self.vz *= drag;
    }

    /// Current position.
    #[must_use]
    pub const fn position(&self) -> [f64; 3] {
        [self.x, self.y, self.z]
    }

    /// Sweeps this tick's motion segment against blocks and entity
    /// candidates, returning the first hit.
    ///
    /// `is_solid(x, y, z)` reports blocking blocks; `entity_hit(x, y, z)`
    /// returns an entity id overlapping that point. The projectile is
    /// moved to the contact point (never through it): arrow-like kinds
    /// stick (`in_ground = true`, velocity zeroed), others keep their
    /// velocity for the caller's impact effects.
    pub fn sweep_tick<S, E>(&mut self, mut is_solid: S, mut entity_hit: E) -> ProjectileImpact
    where
        S: FnMut(i32, i32, i32) -> bool,
        E: FnMut(f64, f64, f64) -> Option<i32>,
    {
        if self.in_ground {
            return ProjectileImpact::None;
        }
        let start = self.position();
        let end = [start[0] + self.vx, start[1] + self.vy, start[2] + self.vz];
        let dir = [self.vx, self.vy, self.vz];
        let mut cell = [
            start[0].floor() as i32,
            start[1].floor() as i32,
            start[2].floor() as i32,
        ];
        if is_solid(cell[0], cell[1], cell[2]) {
            let impact = ProjectileImpact::Block {
                x: cell[0],
                y: cell[1],
                z: cell[2],
                face: BlockFace::PosY,
            };
            self.stop_at(start);
            return impact;
        }
        let step = [
            if dir[0] > 0.0 {
                1
            } else if dir[0] < 0.0 {
                -1
            } else {
                0
            },
            if dir[1] > 0.0 {
                1
            } else if dir[1] < 0.0 {
                -1
            } else {
                0
            },
            if dir[2] > 0.0 {
                1
            } else if dir[2] < 0.0 {
                -1
            } else {
                0
            },
        ];
        let t_delta = [
            if dir[0] == 0.0 {
                f64::INFINITY
            } else {
                1.0 / dir[0].abs()
            },
            if dir[1] == 0.0 {
                f64::INFINITY
            } else {
                1.0 / dir[1].abs()
            },
            if dir[2] == 0.0 {
                f64::INFINITY
            } else {
                1.0 / dir[2].abs()
            },
        ];
        let boundary = |c: i32, s: i32| {
            if s > 0 {
                f64::from(c + 1)
            } else {
                f64::from(c)
            }
        };
        let mut t_max = [
            if dir[0] == 0.0 {
                f64::INFINITY
            } else {
                (boundary(cell[0], step[0]) - start[0]) / dir[0]
            },
            if dir[1] == 0.0 {
                f64::INFINITY
            } else {
                (boundary(cell[1], step[1]) - start[1]) / dir[1]
            },
            if dir[2] == 0.0 {
                f64::INFINITY
            } else {
                (boundary(cell[2], step[2]) - start[2]) / dir[2]
            },
        ];
        let mut t_prev = 0.0_f64;
        while t_prev < 1.0 {
            let t_next = t_max[0].min(t_max[1]).min(t_max[2]).min(1.0);
            // Entity candidates inside the segment walked in this cell,
            // sampled at <= 0.25 block spacing for determinism.
            let span = (t_next - t_prev) * length(dir);
            let samples = ((span / 0.25).ceil() as usize).clamp(1, 16);
            for s in 1..=samples {
                let t = t_prev + (t_next - t_prev) * (s as f64 / samples as f64);
                let p = [
                    start[0] + dir[0] * t,
                    start[1] + dir[1] * t,
                    start[2] + dir[2] * t,
                ];
                if let Some(entity_id) = entity_hit(p[0], p[1], p[2]) {
                    self.x = p[0];
                    self.y = p[1];
                    self.z = p[2];
                    return ProjectileImpact::Entity { entity_id };
                }
            }
            if t_next >= 1.0 {
                break;
            }
            // Enter the next voxel along the axis that flips first.
            let axis = if t_max[0] <= t_max[1] && t_max[0] <= t_max[2] {
                0
            } else if t_max[1] <= t_max[2] {
                1
            } else {
                2
            };
            cell[axis] += step[axis];
            t_max[axis] += t_delta[axis];
            t_prev = t_next;
            if is_solid(cell[0], cell[1], cell[2]) {
                let face = match (axis, step[axis]) {
                    (0, 1) => BlockFace::NegX,
                    (0, _) => BlockFace::PosX,
                    (1, 1) => BlockFace::NegY,
                    (1, _) => BlockFace::PosY,
                    (2, 1) => BlockFace::NegZ,
                    _ => BlockFace::PosZ,
                };
                let mut p = [
                    start[0] + dir[0] * t_prev,
                    start[1] + dir[1] * t_prev,
                    start[2] + dir[2] * t_prev,
                ];
                // Pull back off the wall on the entry axis.
                p[axis] -= f64::from(step[axis]) * 1.0e-7;
                let impact = ProjectileImpact::Block {
                    x: cell[0],
                    y: cell[1],
                    z: cell[2],
                    face,
                };
                self.stop_at(p);
                return impact;
            }
        }
        self.x = end[0];
        self.y = end[1];
        self.z = end[2];
        ProjectileImpact::None
    }

    fn stop_at(&mut self, p: [f64; 3]) {
        self.x = p[0];
        self.y = p[1];
        self.z = p[2];
        if self.kind.sticks_in_blocks() {
            self.vx = 0.0;
            self.vy = 0.0;
            self.vz = 0.0;
            self.in_ground = true;
        }
    }

    /// Clears the stuck state left by a block impact whose resolved effect
    /// keeps the projectile alive (loyalty return, riptide dash).
    ///
    /// [`Self::sweep_tick`] sticks arrow-like projectiles - tridents
    /// included - into the block they hit, so a caller that resolves
    /// [`ProjectileEffect::ReturnToOwner`] or [`ProjectileEffect::RiptideDash`]
    /// must reset the state through this method (or [`Self::return_to_owner`]);
    /// otherwise the trident can never fly back. Velocity is left untouched.
    pub fn unstick(&mut self) {
        self.in_ground = false;
    }

    /// Launches a loyalty trident back toward `owner` at `speed`
    /// blocks/tick, clearing the stuck state of the block impact.
    pub fn return_to_owner(&mut self, owner: [f64; 3], speed: f64) {
        self.unstick();
        let direction = [owner[0] - self.x, owner[1] - self.y, owner[2] - self.z];
        let len = length(direction);
        if len > 1.0e-9 {
            self.vx = direction[0] / len * speed;
            self.vy = direction[1] / len * speed;
            self.vz = direction[2] / len * speed;
        }
    }

    /// Speed of the projectile in blocks/tick.
    #[must_use]
    pub fn speed(&self) -> f64 {
        length([self.vx, self.vy, self.vz])
    }
    /// Resolves a swept impact into the effects the caller applies.
    ///
    /// Deterministic: the only random outcome (egg chicken) is derived
    /// from `rng_seed`, never from a clock. Teleports and area effects
    /// anchor on this projectile's (already clamped) position.
    ///
    /// [`ProjectileEffect::ReturnToOwner`] and
    /// [`ProjectileEffect::RiptideDash`] are resolved after a block impact
    /// already stuck the projectile; the caller must reset it with
    /// [`ProjectileState::return_to_owner`] or
    /// [`ProjectileState::unstick`] or it can never move again.
    #[must_use]
    pub fn resolve_impact(
        &self,
        impact: ProjectileImpact,
        shot: &ProjectileShot,
        rng_seed: u64,
    ) -> Vec<ProjectileEffect> {
        let mut out = Vec::new();
        let contact = self.position();
        match self.kind {
            ProjectileKind::Arrow => match impact {
                ProjectileImpact::Block { .. } => out.push(ProjectileEffect::Stick {
                    pickup_allowed: true,
                }),
                ProjectileImpact::Entity { .. } => {
                    let amount = if shot.critical { 6.0 } else { 4.0 };
                    out.push(ProjectileEffect::Damage { amount });
                    if shot.flame {
                        out.push(ProjectileEffect::Ignite { ticks: 100 });
                    }
                    if !shot.tipped_effects.is_empty() {
                        out.push(ProjectileEffect::ApplyEffects(shot.tipped_effects.clone()));
                    }
                }
                ProjectileImpact::None => {}
            },
            ProjectileKind::Trident => match impact {
                ProjectileImpact::Block { .. } => {
                    if shot.trident_loyalty > 0 {
                        out.push(ProjectileEffect::ReturnToOwner);
                    } else if shot.trident_riptide > 0 {
                        out.push(ProjectileEffect::RiptideDash(shot.trident_riptide));
                    } else {
                        out.push(ProjectileEffect::Stick {
                            pickup_allowed: true,
                        });
                    }
                }
                ProjectileImpact::Entity { .. } => {
                    out.push(ProjectileEffect::Damage { amount: 8.0 });
                    if shot.trident_impaling > 0 {
                        out.push(ProjectileEffect::ImpalingBonus(shot.trident_impaling));
                    }
                }
                ProjectileImpact::None => {}
            },
            ProjectileKind::Snowball => {
                if matches!(impact, ProjectileImpact::Entity { .. }) {
                    out.push(ProjectileEffect::Damage { amount: 1.0 });
                }
            }
            ProjectileKind::Egg => {
                if matches!(impact, ProjectileImpact::Entity { .. }) {
                    out.push(ProjectileEffect::Damage { amount: 1.0 });
                }
                if rng_seed.is_multiple_of(8) {
                    out.push(ProjectileEffect::SpawnMob("minecraft:chicken"));
                }
            }
            ProjectileKind::EnderPearl => match impact {
                ProjectileImpact::Block { .. } | ProjectileImpact::Entity { .. } => {
                    // Teleport to the clamped impact point: the sweep never
                    // places the pearl inside or beyond the wall.
                    out.push(ProjectileEffect::TeleportThrower {
                        x: contact[0],
                        y: contact[1],
                        z: contact[2],
                    });
                    out.push(ProjectileEffect::Damage { amount: 5.0 });
                }
                ProjectileImpact::None => {}
            },
            ProjectileKind::SplashPotion => {
                if !matches!(impact, ProjectileImpact::None) {
                    let effects = shot.tipped_effects.clone();
                    if shot.lingering {
                        out.push(ProjectileEffect::LingeringCloud {
                            radius: 3.0,
                            duration_ticks: 600,
                            effects,
                        });
                    } else if !effects.is_empty() {
                        out.push(ProjectileEffect::AreaEffects {
                            radius: shot.splash_radius.max(1.0),
                            effects,
                        });
                    }
                }
            }
            ProjectileKind::Fireball => {
                if !matches!(impact, ProjectileImpact::None) {
                    out.push(ProjectileEffect::Explode {
                        power: 1.0,
                        ignite: true,
                    });
                }
            }
        }
        if shot.elytra && matches!(self.kind, ProjectileKind::Fireball) {
            out.push(ProjectileEffect::BoostElytra);
        }
        out
    }
}

fn length(v: [f64; 3]) -> f64 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

/// Block face a swept projectile entered through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockFace {
    /// Entered the block moving +X (hit its -X side).
    NegX,
    /// Entered moving -X.
    PosX,
    /// Entered moving +Y.
    NegY,
    /// Entered moving -Y.
    PosY,
    /// Entered moving +Z.
    NegZ,
    /// Entered moving -Z.
    PosZ,
}

/// First thing a swept projectile hit this tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectileImpact {
    /// Nothing hit; the projectile flew freely.
    None,
    /// A block was hit.
    Block {
        /// Block X.
        x: i32,
        /// Block Y.
        y: i32,
        /// Block Z.
        z: i32,
        /// Face the projectile entered through.
        face: BlockFace,
    },
    /// An entity was hit.
    Entity {
        /// Entity id reported by the caller's hit test.
        entity_id: i32,
    },
}

/// Per-shot data that is not part of the flying state: enchantment/tipped
/// variants and potion form.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProjectileShot {
    /// Critical arrow (`1.5x` damage).
    pub critical: bool,
    /// Flame arrow (sets the target on fire).
    pub flame: bool,
    /// Tipped-arrow effects applied to the hit entity.
    pub tipped_effects: Vec<ActiveEffect>,
    /// Lingering potion (leaves a cloud) instead of a splash.
    pub lingering: bool,
    /// Splash radius in blocks (`4.0` for vanilla splash potions).
    pub splash_radius: f32,
    /// Trident Loyalty level (`0` = none).
    pub trident_loyalty: u8,
    /// Trident Riptide level (`0` = none).
    pub trident_riptide: u8,
    /// Trident Impaling level (`0` = none).
    pub trident_impaling: u8,
    /// Elytra flight (firework boost).
    pub elytra: bool,
}

/// One effect of a projectile impact the caller applies to the world.
#[derive(Debug, Clone, PartialEq)]
pub enum ProjectileEffect {
    /// Projectile stuck in a block; `pickup_allowed` for survival arrows.
    Stick {
        /// Whether the arrow can be picked back up.
        pickup_allowed: bool,
    },
    /// Direct damage to the hit entity.
    Damage {
        /// Damage amount before armour.
        amount: f32,
    },
    /// Extra Impaling damage for aquatic targets.
    ImpalingBonus(u8),
    /// Knockback impulse for the hit entity.
    Knockback {
        /// Impulse X.
        x: f64,
        /// Impulse Z.
        z: f64,
    },
    /// Set the hit entity on fire for `ticks`.
    Ignite {
        /// Fire ticks.
        ticks: u32,
    },
    /// Apply status effects to the hit entity.
    ApplyEffects(Vec<ActiveEffect>),
    /// Splash-potion area effects around the impact.
    AreaEffects {
        /// Radius in blocks.
        radius: f32,
        /// Effects for each entity in range.
        effects: Vec<ActiveEffect>,
    },
    /// Lingering potion cloud left at the impact.
    LingeringCloud {
        /// Cloud radius in blocks.
        radius: f32,
        /// Cloud lifetime in ticks.
        duration_ticks: u32,
        /// Effects for each entity in the cloud.
        effects: Vec<ActiveEffect>,
    },
    /// Explosion at the impact.
    Explode {
        /// Explosion power.
        power: f32,
        /// Whether the explosion ignites blocks.
        ignite: bool,
    },
    /// Teleport the thrower to the impact point (ender pearl).
    TeleportThrower {
        /// Destination X.
        x: f64,
        /// Destination Y.
        y: f64,
        /// Destination Z.
        z: f64,
    },
    /// Spawn a mob at the impact (egg).
    SpawnMob(&'static str),
    /// Boost elytra flight (firework).
    BoostElytra,
    /// Trident flies back to its owner (Loyalty).
    ReturnToOwner,
    /// Riptide dash (trident thrown while wet).
    RiptideDash(u8),
}

// ---------------------------------------------------------------------------
// Status effects
// ---------------------------------------------------------------------------

/// Status effect kinds the registry knows about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatusEffectKind {
    /// `minecraft:speed`
    Speed,
    /// `minecraft:slowness`
    Slowness,
    /// `minecraft:haste`
    Haste,
    /// `minecraft:mining_fatigue`
    MiningFatigue,
    /// `minecraft:strength`
    Strength,
    /// `minecraft:instant_health`
    InstantHealth,
    /// `minecraft:instant_damage`
    InstantDamage,
    /// `minecraft:jump_boost`
    JumpBoost,
    /// `minecraft:regeneration`
    Regeneration,
    /// `minecraft:resistance`
    Resistance,
    /// `minecraft:fire_resistance`
    FireResistance,
    /// `minecraft:water_breathing`
    WaterBreathing,
    /// `minecraft:invisibility`
    Invisibility,
    /// `minecraft:blindness`
    Blindness,
    /// `minecraft:night_vision`
    NightVision,
    /// `minecraft:hunger`
    Hunger,
    /// `minecraft:weakness`
    Weakness,
    /// `minecraft:poison`
    Poison,
    /// `minecraft:wither`
    Wither,
    /// `minecraft:absorption`
    Absorption,
    /// `minecraft:slow_falling`
    SlowFalling,
    /// `minecraft:levitation`
    Levitation,
    /// `minecraft:glowing`
    Glowing,
    /// `minecraft:bad_omen`
    BadOmen,
    /// `minecraft:hero_of_the_village`
    HeroOfTheVillage,
    /// `minecraft:conduit_power`
    ConduitPower,
    /// `minecraft:darkness`
    Darkness,
}

/// One active effect instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActiveEffect {
    /// Effect kind.
    pub kind: StatusEffectKind,
    /// Amplifier (`0` = level I).
    pub amplifier: u8,
    /// Remaining duration in ticks.
    pub duration_ticks: u32,
}

/// Client-facing flags of one active effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectFlags {
    /// Ambient (beacon/conduit) effect: dimmer particles.
    pub ambient: bool,
    /// Visible particles.
    pub visible: bool,
    /// HUD icon shown.
    pub show_icon: bool,
}

impl Default for EffectFlags {
    fn default() -> Self {
        Self {
            ambient: false,
            visible: true,
            show_icon: true,
        }
    }
}

/// Per-tick aggregate of the legacy [`StatusEffectManager::tick_all`] path.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct EffectTickDelta {
    /// Legacy per-tick HP average (regeneration positive, poison/wither negative).
    pub hp_delta: f32,
    /// Movement-speed multiplier.
    pub speed_multiplier: f32,
    /// Fire immunity.
    pub fire_immune: bool,
    /// Underwater breathing.
    pub water_breathing: bool,
    /// Reduced falling.
    pub slow_falling: bool,
    /// Mining-speed multiplier.
    pub mining_speed_multiplier: f32,
    /// Flat attack-damage bonus.
    pub attack_damage_bonus: f32,
    /// Jump-velocity bonus.
    pub jump_boost: f32,
    /// Upward velocity per tick from levitation.
    pub levitation_per_tick: f64,
    /// Damage-taken multiplier from resistance.
    pub damage_taken_multiplier: f32,
    /// One-shot absorption hearts granted.
    pub absorption_hp: f32,
    /// Hunger exhaustion added this tick.
    pub hunger_exhaustion: f32,
    /// Glowing outline.
    pub glowing: bool,
    /// Night vision.
    pub night_vision: bool,
    /// Invisibility.
    pub invisibility: bool,
    /// Blindness.
    pub blindness: bool,
    /// Darkness pulse.
    pub darkness: bool,
    /// Bad omen (raid trigger).
    pub bad_omen: bool,
    /// Hero of the village.
    pub hero_of_village: bool,
    /// Conduit power.
    pub conduit_power: bool,
}

/// Per-tick aggregate of the exact [`StatusEffectManager::tick_vanilla`] path.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct VanillaEffectDelta {
    /// Exact HP change this tick (periodic regeneration/poison/wither,
    /// one-shot instant effects).
    pub hp_delta: f32,
    /// Absorption hearts granted this tick (first tick of the effect).
    pub absorption_gain: f32,
    /// Movement-speed multiplier.
    pub speed_multiplier: f32,
    /// Mining-speed multiplier.
    pub mining_speed_multiplier: f32,
    /// Flat attack-damage bonus.
    pub attack_damage_bonus: f32,
    /// Jump-velocity bonus.
    pub jump_boost: f32,
    /// Upward velocity per tick from levitation.
    pub levitation_per_tick: f64,
    /// Damage-taken multiplier from resistance.
    pub damage_taken_multiplier: f32,
    /// Hunger exhaustion added this tick.
    pub hunger_exhaustion: f32,
    /// Fire immunity.
    pub fire_immune: bool,
    /// Underwater breathing.
    pub water_breathing: bool,
    /// Reduced falling.
    pub slow_falling: bool,
    /// Night vision.
    pub night_vision: bool,
    /// Invisibility.
    pub invisibility: bool,
    /// Blindness.
    pub blindness: bool,
    /// Darkness pulse.
    pub darkness: bool,
    /// Glowing outline.
    pub glowing: bool,
    /// Bad omen (raid trigger).
    pub bad_omen: bool,
    /// Hero of the village.
    pub hero_of_village: bool,
    /// Conduit power.
    pub conduit_power: bool,
}

/// Active effects of one entity with vanilla stacking rules.
#[derive(Debug, Default, Clone)]
pub struct StatusEffectManager {
    active: Vec<ActiveEffect>,
    /// Ticks each active effect has been alive (parallel to `active`).
    elapsed: Vec<u32>,
    /// Client flags (parallel to `active`).
    flags: Vec<EffectFlags>,
    /// Which mutating tick path this manager has used, if any.
    tick_path: Option<TickPath>,
}

/// Mutating tick path used on a [`StatusEffectManager`].
///
/// Both [`StatusEffectManager::tick_all`] and
/// [`StatusEffectManager::tick_vanilla`] decrement durations and advance
/// elapsed time, so ticking one manager through both paths would
/// double-tick every effect. One path per manager lifetime is enforced
/// with a debug assertion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TickPath {
    /// Legacy fractional-average path.
    Legacy,
    /// Exact vanilla path.
    Vanilla,
}

impl StatusEffectManager {
    /// Adds an effect with default flags.
    ///
    /// Vanilla stacking: a higher amplifier replaces the instance, an
    /// equal amplifier extends to the longer duration, a lower amplifier
    /// never replaces.
    pub fn add(&mut self, effect: ActiveEffect) {
        self.add_with_flags(effect, EffectFlags::default());
    }

    /// Adds an effect carrying explicit client flags.
    pub fn add_with_flags(&mut self, effect: ActiveEffect, flags: EffectFlags) {
        if let Some(idx) = self.active.iter().position(|e| e.kind == effect.kind) {
            let existing = self.active[idx];
            if effect.amplifier > existing.amplifier {
                self.active[idx] = effect;
                self.elapsed[idx] = 0;
                self.flags[idx] = flags;
            } else if effect.amplifier == existing.amplifier
                && effect.duration_ticks > existing.duration_ticks
            {
                self.active[idx].duration_ticks = effect.duration_ticks;
            }
        } else {
            self.active.push(effect);
            self.elapsed.push(0);
            self.flags.push(flags);
        }
    }

    /// Removes one effect kind (milk bucket). Returns `true` if present.
    pub fn remove(&mut self, kind: StatusEffectKind) -> bool {
        let Some(idx) = self.active.iter().position(|e| e.kind == kind) else {
            return false;
        };
        self.active.remove(idx);
        self.elapsed.remove(idx);
        self.flags.remove(idx);
        true
    }

    /// Clears every effect (milk bucket / death).
    pub fn clear(&mut self) {
        self.active.clear();
        self.elapsed.clear();
        self.flags.clear();
    }

    /// Clears effects on death (vanilla drops all effects).
    pub fn on_death(&mut self) {
        self.clear();
    }

    /// Number of active effects.
    #[must_use]
    pub fn len(&self) -> usize {
        self.active.len()
    }

    /// Whether no effect is active.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.active.is_empty()
    }

    /// Active effect of `kind`, if any.
    #[must_use]
    pub fn get(&self, kind: StatusEffectKind) -> Option<ActiveEffect> {
        self.active.iter().copied().find(|e| e.kind == kind)
    }

    /// Active effects with their client flags.
    pub fn effects_with_flags(&self) -> impl Iterator<Item = (&ActiveEffect, EffectFlags)> {
        self.active.iter().zip(self.flags.iter().copied())
    }

    /// Legacy per-tick aggregate, kept value-compatible with the existing
    /// live tick: fractional HP averages plus attribute multipliers.
    ///
    /// Exact vanilla periodic damage/healing is available through
    /// [`Self::tick_vanilla`]; callers must use one path or the other.
    #[must_use]
    pub fn tick_all(&mut self) -> EffectTickDelta {
        debug_assert!(
            self.tick_path != Some(TickPath::Vanilla),
            "StatusEffectManager ticked through both tick_all and tick_vanilla: \
             durations would be decremented twice"
        );
        self.tick_path = Some(TickPath::Legacy);
        let mut delta = EffectTickDelta {
            speed_multiplier: 1.0,
            mining_speed_multiplier: 1.0,
            damage_taken_multiplier: 1.0,
            ..Default::default()
        };
        for i in 0..self.active.len() {
            let eff = self.active[i];
            let lvl = f32::from(eff.amplifier) + 1.0;
            match eff.kind {
                StatusEffectKind::Speed => delta.speed_multiplier *= 1.0 + 0.2 * lvl,
                StatusEffectKind::Slowness => {
                    delta.speed_multiplier *= (1.0 - 0.15 * lvl).max(0.0);
                }
                StatusEffectKind::Haste => delta.mining_speed_multiplier *= 1.0 + 0.2 * lvl,
                StatusEffectKind::MiningFatigue => {
                    delta.mining_speed_multiplier *= 0.8_f32.powf(lvl);
                }
                StatusEffectKind::Strength => delta.attack_damage_bonus += 3.0 * lvl,
                StatusEffectKind::Weakness => delta.attack_damage_bonus -= 4.0 * lvl,
                StatusEffectKind::JumpBoost => delta.jump_boost += 0.1 * lvl,
                StatusEffectKind::Regeneration => delta.hp_delta += 0.05,
                StatusEffectKind::Poison | StatusEffectKind::Wither => delta.hp_delta -= 0.05,
                StatusEffectKind::Resistance => {
                    delta.damage_taken_multiplier *= (1.0 - 0.2 * lvl).max(0.0);
                }
                StatusEffectKind::FireResistance => delta.fire_immune = true,
                StatusEffectKind::WaterBreathing | StatusEffectKind::ConduitPower => {
                    delta.water_breathing = true;
                    if eff.kind == StatusEffectKind::ConduitPower {
                        delta.conduit_power = true;
                    }
                }
                StatusEffectKind::SlowFalling => delta.slow_falling = true,
                StatusEffectKind::Levitation => delta.levitation_per_tick += 0.05 * f64::from(lvl),
                StatusEffectKind::NightVision => delta.night_vision = true,
                StatusEffectKind::Invisibility => delta.invisibility = true,
                StatusEffectKind::Blindness => delta.blindness = true,
                StatusEffectKind::Darkness => delta.darkness = true,
                StatusEffectKind::Glowing => delta.glowing = true,
                StatusEffectKind::BadOmen => delta.bad_omen = true,
                StatusEffectKind::HeroOfTheVillage => delta.hero_of_village = true,
                StatusEffectKind::Hunger => delta.hunger_exhaustion += 0.005 * lvl,
                StatusEffectKind::InstantHealth
                | StatusEffectKind::InstantDamage
                | StatusEffectKind::Absorption => {}
            }
            self.active[i].duration_ticks = eff.duration_ticks.saturating_sub(1);
            self.elapsed[i] = self.elapsed[i].saturating_add(1);
        }
        self.prune();
        delta
    }

    /// Exact vanilla per-tick mechanics: periodic regeneration/poison/
    /// wither, one-shot instant effects and absorption, attribute
    /// modifiers, and effect expiry.
    ///
    /// `current_hp` gates poison (which cannot kill).
    #[must_use]
    pub fn tick_vanilla(&mut self, current_hp: f32) -> VanillaEffectDelta {
        debug_assert!(
            self.tick_path != Some(TickPath::Legacy),
            "StatusEffectManager ticked through both tick_all and tick_vanilla: \
             durations would be decremented twice"
        );
        self.tick_path = Some(TickPath::Vanilla);
        let mut delta = VanillaEffectDelta {
            speed_multiplier: 1.0,
            mining_speed_multiplier: 1.0,
            damage_taken_multiplier: 1.0,
            ..Default::default()
        };
        for i in 0..self.active.len() {
            let eff = self.active[i];
            let level = u32::from(eff.amplifier) + 1;
            let elapsed = self.elapsed[i];
            let lvl = level as f32;
            match eff.kind {
                StatusEffectKind::Speed => delta.speed_multiplier *= 1.0 + 0.2 * lvl,
                StatusEffectKind::Slowness => {
                    delta.speed_multiplier *= (1.0 - 0.15 * lvl).max(0.0);
                }
                StatusEffectKind::Haste => delta.mining_speed_multiplier *= 1.0 + 0.2 * lvl,
                StatusEffectKind::MiningFatigue => {
                    delta.mining_speed_multiplier *= 0.8_f32.powf(lvl);
                }
                StatusEffectKind::Strength => delta.attack_damage_bonus += 3.0 * lvl,
                StatusEffectKind::Weakness => delta.attack_damage_bonus -= 4.0 * lvl,
                StatusEffectKind::JumpBoost => delta.jump_boost += 0.1 * lvl,
                StatusEffectKind::Resistance => {
                    delta.damage_taken_multiplier *= (1.0 - 0.2 * lvl).max(0.0);
                }
                StatusEffectKind::FireResistance => delta.fire_immune = true,
                StatusEffectKind::WaterBreathing | StatusEffectKind::ConduitPower => {
                    delta.water_breathing = true;
                    if eff.kind == StatusEffectKind::ConduitPower {
                        delta.conduit_power = true;
                    }
                }
                StatusEffectKind::SlowFalling => delta.slow_falling = true,
                StatusEffectKind::Levitation => delta.levitation_per_tick += 0.05 * f64::from(lvl),
                StatusEffectKind::NightVision => delta.night_vision = true,
                StatusEffectKind::Invisibility => delta.invisibility = true,
                StatusEffectKind::Blindness => delta.blindness = true,
                StatusEffectKind::Darkness => delta.darkness = true,
                StatusEffectKind::Glowing => delta.glowing = true,
                StatusEffectKind::BadOmen => delta.bad_omen = true,
                StatusEffectKind::HeroOfTheVillage => delta.hero_of_village = true,
                StatusEffectKind::Hunger => delta.hunger_exhaustion += 0.005 * lvl,
                StatusEffectKind::Regeneration => {
                    let period = (50_u32 >> eff.amplifier.min(5)).max(1);
                    if elapsed.is_multiple_of(period) {
                        delta.hp_delta += 1.0;
                    }
                }
                StatusEffectKind::Poison => {
                    let period = (25_u32 >> eff.amplifier.min(5)).max(1);
                    if elapsed.is_multiple_of(period) && current_hp + delta.hp_delta > 1.0 {
                        delta.hp_delta -= 1.0;
                    }
                }
                StatusEffectKind::Wither => {
                    let period = (40_u32 >> eff.amplifier.min(5)).max(1);
                    if elapsed.is_multiple_of(period) {
                        delta.hp_delta -= 1.0;
                    }
                }
                StatusEffectKind::InstantHealth => {
                    if elapsed == 0 {
                        delta.hp_delta += f32::from(4_i16 << eff.amplifier.min(10));
                    }
                }
                StatusEffectKind::InstantDamage => {
                    if elapsed == 0 {
                        delta.hp_delta -= f32::from(6_i16 << eff.amplifier.min(10));
                    }
                }
                StatusEffectKind::Absorption => {
                    if elapsed == 0 {
                        delta.absorption_gain += 4.0 * lvl;
                    }
                }
            }
            self.active[i].duration_ticks = eff.duration_ticks.saturating_sub(1);
            self.elapsed[i] = self.elapsed[i].saturating_add(1);
        }
        self.prune();
        delta
    }

    fn prune(&mut self) {
        let mut i = 0;
        while i < self.active.len() {
            if self.active[i].duration_ticks == 0 {
                self.active.remove(i);
                self.elapsed.remove(i);
                self.flags.remove(i);
            } else {
                i += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn effect(kind: StatusEffectKind, amplifier: u8, duration_ticks: u32) -> ActiveEffect {
        ActiveEffect {
            kind,
            amplifier,
            duration_ticks,
        }
    }

    fn projectile(kind: ProjectileKind) -> ProjectileState {
        ProjectileState {
            kind,
            x: 0.5,
            y: 1.5,
            z: 0.5,
            vx: 1.0,
            vy: 0.0,
            vz: 0.0,
            in_ground: false,
        }
    }

    #[test]
    fn projectile_physics_gravity_drag_and_ender_pearl() {
        let mut arrow = ProjectileState {
            kind: ProjectileKind::Arrow,
            x: 0.0,
            y: 64.0,
            z: 0.0,
            vx: 1.0,
            vy: 0.0,
            vz: 0.0,
            in_ground: false,
        };
        arrow.step_tick();
        assert!(arrow.x > 0.9);
        assert!(arrow.vy < 0.0);
        assert!((ProjectileKind::EnderPearl.gravity() - 0.03).abs() < 1e-9);
    }

    #[test]
    fn status_effect_manager_modifiers_and_expiry() {
        let mut mgr = StatusEffectManager::default();
        mgr.add(ActiveEffect {
            kind: StatusEffectKind::Speed,
            amplifier: 1,
            duration_ticks: 2,
        });
        mgr.add(ActiveEffect {
            kind: StatusEffectKind::FireResistance,
            amplifier: 0,
            duration_ticks: 1,
        });
        let d1 = mgr.tick_all();
        assert!(d1.speed_multiplier > 1.3);
        assert!(d1.fire_immune);
        assert_eq!(mgr.len(), 1);
        let _ = mgr.tick_all();
        assert!(mgr.is_empty());
    }

    #[test]
    fn stacking_replaces_on_higher_extends_on_equal_and_ignores_lower() {
        let mut mgr = StatusEffectManager::default();
        mgr.add(effect(StatusEffectKind::Speed, 1, 100));
        mgr.add(effect(StatusEffectKind::Speed, 0, 500));
        assert_eq!(mgr.get(StatusEffectKind::Speed).unwrap().amplifier, 1);
        assert_eq!(
            mgr.get(StatusEffectKind::Speed).unwrap().duration_ticks,
            100
        );
        mgr.add(effect(StatusEffectKind::Speed, 1, 300));
        assert_eq!(
            mgr.get(StatusEffectKind::Speed).unwrap().duration_ticks,
            300
        );
        mgr.add(effect(StatusEffectKind::Speed, 2, 5));
        assert_eq!(mgr.get(StatusEffectKind::Speed).unwrap().amplifier, 2);
        assert_eq!(mgr.get(StatusEffectKind::Speed).unwrap().duration_ticks, 5);
        assert!(mgr.remove(StatusEffectKind::Speed));
        assert!(!mgr.remove(StatusEffectKind::Speed));
    }

    #[test]
    fn vanilla_ticks_are_periodic_and_instant_effects_apply_once() {
        // Regeneration I heals every 50 ticks: 0 at tick 1, 1 at tick 50 (elapsed 49).
        let mut mgr = StatusEffectManager::default();
        mgr.add(effect(StatusEffectKind::Regeneration, 0, 100));
        let mut healed = 0.0;
        for _ in 0..50 {
            healed += mgr.tick_vanilla(10.0).hp_delta;
        }
        assert!((healed - 1.0).abs() < 1e-6);

        // Poison cannot kill: at 1 HP it deals nothing.
        let mut mgr = StatusEffectManager::default();
        mgr.add(effect(StatusEffectKind::Poison, 0, 30));
        let d = mgr.tick_vanilla(1.0);
        assert_eq!(d.hp_delta, 0.0);

        // Instant damage applies once and expires.
        let mut mgr = StatusEffectManager::default();
        mgr.add(effect(StatusEffectKind::InstantDamage, 1, 1));
        let d = mgr.tick_vanilla(10.0);
        assert!((d.hp_delta + 12.0).abs() < 1e-6);
        assert!(mgr.is_empty());
        let d = mgr.tick_vanilla(10.0);
        assert_eq!(d.hp_delta, 0.0);
    }

    #[test]
    fn vanilla_attribute_modifiers_and_absorption() {
        let mut mgr = StatusEffectManager::default();
        mgr.add(effect(StatusEffectKind::Speed, 1, 5));
        mgr.add(effect(StatusEffectKind::Resistance, 1, 5));
        mgr.add(effect(StatusEffectKind::Strength, 0, 5));
        mgr.add(effect(StatusEffectKind::Absorption, 1, 5));
        let d = mgr.tick_vanilla(10.0);
        assert!((d.speed_multiplier - 1.4).abs() < 1e-6);
        assert!((d.damage_taken_multiplier - 0.6).abs() < 1e-6);
        assert!((d.attack_damage_bonus - 3.0).abs() < 1e-6);
        assert!((d.absorption_gain - 8.0).abs() < 1e-6);
        // Absorption is granted only on the first tick.
        assert_eq!(mgr.tick_vanilla(10.0).absorption_gain, 0.0);
    }

    #[test]
    fn flags_roundtrip_and_milk_clears_everything() {
        let mut mgr = StatusEffectManager::default();
        mgr.add_with_flags(
            effect(StatusEffectKind::Glowing, 0, 10),
            EffectFlags {
                ambient: true,
                visible: false,
                show_icon: false,
            },
        );
        let (_, flags) = mgr.effects_with_flags().next().unwrap();
        assert!(flags.ambient);
        assert!(!flags.visible);
        mgr.clear();
        assert!(mgr.is_empty());
        assert_eq!(mgr.effects_with_flags().count(), 0);
    }

    #[test]
    fn arrow_sweeps_into_wall_and_sticks_at_near_side() {
        let mut arrow = ProjectileState {
            kind: ProjectileKind::Arrow,
            x: 0.5,
            y: 1.5,
            z: 0.5,
            vx: 4.0,
            vy: 0.0,
            vz: 0.0,
            in_ground: false,
        };
        let wall = |x: i32, _y: i32, _z: i32| x == 3;
        let impact = arrow.sweep_tick(wall, |_, _, _| None);
        assert_eq!(
            impact,
            ProjectileImpact::Block {
                x: 3,
                y: 1,
                z: 0,
                face: BlockFace::NegX
            }
        );
        assert!(arrow.in_ground);
        assert!(arrow.x < 3.0, "arrow clamps before the wall: {}", arrow.x);
        assert_eq!(arrow.vx, 0.0);
    }

    #[test]
    fn projectile_hits_entity_before_wall_and_reports_first_collision() {
        let mut snowball = ProjectileState {
            kind: ProjectileKind::Snowball,
            x: 0.5,
            y: 1.5,
            z: 0.5,
            vx: 1.0,
            vy: 0.0,
            vz: 0.0,
            in_ground: false,
        };
        let impact = snowball.sweep_tick(
            |x, _, _| x == 5,
            |x, _, _| {
                if (1.0..1.2).contains(&x) {
                    Some(77)
                } else {
                    None
                }
            },
        );
        assert_eq!(impact, ProjectileImpact::Entity { entity_id: 77 });
        // Non-sticking projectile keeps flying state.
        assert!(!snowball.in_ground);
    }

    #[test]
    fn pearl_impact_never_resolves_past_the_wall() {
        let mut pearl = ProjectileState {
            kind: ProjectileKind::EnderPearl,
            x: 0.5,
            y: 1.5,
            z: 0.5,
            vx: 4.0,
            vy: 0.0,
            vz: 0.0,
            in_ground: false,
        };
        let impact = pearl.sweep_tick(|x, _, _| x == 2, |_, _, _| None);
        assert!(matches!(impact, ProjectileImpact::Block { x: 2, .. }));
        assert!(pearl.x < 2.0, "pearl stays on the near side: {}", pearl.x);
        let effects = pearl.resolve_impact(impact, &ProjectileShot::default(), 0);
        assert!(effects.iter().any(|e| matches!(
            e,
            ProjectileEffect::TeleportThrower { x, .. } if *x < 2.0
        )));
    }

    #[test]
    fn fireball_explodes_arrow_crits_and_tipped_arrows_apply_effects() {
        let impact = ProjectileImpact::Block {
            x: 0,
            y: 0,
            z: 0,
            face: BlockFace::PosY,
        };
        let effects = projectile(ProjectileKind::Fireball).resolve_impact(
            impact,
            &ProjectileShot::default(),
            1,
        );
        assert!(effects.contains(&ProjectileEffect::Explode {
            power: 1.0,
            ignite: true
        }));

        let shot = ProjectileShot {
            critical: true,
            flame: true,
            tipped_effects: vec![effect(StatusEffectKind::Poison, 0, 100)],
            ..Default::default()
        };
        let effects = projectile(ProjectileKind::Arrow).resolve_impact(
            ProjectileImpact::Entity { entity_id: 3 },
            &shot,
            2,
        );
        assert!(effects.contains(&ProjectileEffect::Damage { amount: 6.0 }));
        assert!(effects.contains(&ProjectileEffect::Ignite { ticks: 100 }));
        assert!(effects.iter().any(|e| matches!(
            e,
            ProjectileEffect::ApplyEffects(list) if list.len() == 1
        )));

        // Egg chicken spawn is deterministic from the seed.
        let egg = |seed| {
            projectile(ProjectileKind::Egg)
                .resolve_impact(
                    ProjectileImpact::Entity { entity_id: 1 },
                    &ProjectileShot::default(),
                    seed,
                )
                .into_iter()
                .any(|e| matches!(e, ProjectileEffect::SpawnMob("minecraft:chicken")))
        };
        assert_eq!(egg(8), egg(8));
        assert!(!egg(1));
        assert!(egg(16));
    }

    #[test]
    fn splash_and_lingering_potions_resolve_area_or_cloud() {
        let shot = ProjectileShot {
            tipped_effects: vec![effect(StatusEffectKind::Speed, 0, 200)],
            splash_radius: 4.0,
            ..Default::default()
        };
        let impact = ProjectileImpact::Block {
            x: 1,
            y: 2,
            z: 3,
            face: BlockFace::PosY,
        };
        let splash = projectile(ProjectileKind::SplashPotion).resolve_impact(impact, &shot, 0);
        assert!(matches!(
            splash.as_slice(),
            [ProjectileEffect::AreaEffects { radius: 4.0, .. }]
        ));
        let lingering = projectile(ProjectileKind::SplashPotion).resolve_impact(
            impact,
            &ProjectileShot {
                lingering: true,
                ..shot
            },
            0,
        );
        assert!(matches!(
            lingering.as_slice(),
            [ProjectileEffect::LingeringCloud {
                duration_ticks: 600,
                ..
            }]
        ));
    }

    #[test]
    fn trident_loyalty_riptide_and_impaling_variants() {
        let impact = ProjectileImpact::Block {
            x: 0,
            y: 0,
            z: 0,
            face: BlockFace::PosY,
        };
        let loyalty = projectile(ProjectileKind::Trident).resolve_impact(
            impact,
            &ProjectileShot {
                trident_loyalty: 3,
                ..Default::default()
            },
            0,
        );
        assert_eq!(loyalty, vec![ProjectileEffect::ReturnToOwner]);
        let riptide = projectile(ProjectileKind::Trident).resolve_impact(
            impact,
            &ProjectileShot {
                trident_riptide: 2,
                ..Default::default()
            },
            0,
        );
        assert_eq!(riptide, vec![ProjectileEffect::RiptideDash(2)]);
        let hit = projectile(ProjectileKind::Trident).resolve_impact(
            ProjectileImpact::Entity { entity_id: 9 },
            &ProjectileShot {
                trident_impaling: 5,
                ..Default::default()
            },
            0,
        );
        assert!(hit.contains(&ProjectileEffect::Damage { amount: 8.0 }));
        assert!(hit.contains(&ProjectileEffect::ImpalingBonus(5)));
    }

    #[test]
    fn loyalty_trident_resets_stuck_state_and_flies_back() {
        let wall = |x: i32, _y: i32, _z: i32| x == 3;
        let mut trident = ProjectileState {
            kind: ProjectileKind::Trident,
            x: 0.5,
            y: 1.5,
            z: 0.5,
            vx: 4.0,
            vy: 0.0,
            vz: 0.0,
            in_ground: false,
        };
        let impact = trident.sweep_tick(wall, |_, _, _| None);
        assert!(matches!(impact, ProjectileImpact::Block { .. }));
        assert!(trident.in_ground, "a thrown trident sticks into the block");
        let effects = trident.resolve_impact(
            impact,
            &ProjectileShot {
                trident_loyalty: 3,
                ..Default::default()
            },
            0,
        );
        assert_eq!(effects, vec![ProjectileEffect::ReturnToOwner]);
        // ReturnToOwner alone cannot move the stuck trident: the caller
        // must reset its state or it can never fly back.
        trident.return_to_owner([0.5, 1.5, 0.5], 1.0);
        assert!(!trident.in_ground);
        let x = trident.x;
        trident.step_tick();
        assert!(
            trident.x < x,
            "loyalty trident must fly back toward its owner"
        );

        // Riptide also keeps the trident alive after the block impact.
        let mut riptide = ProjectileState {
            kind: ProjectileKind::Trident,
            x: 0.5,
            y: 1.5,
            z: 0.5,
            vx: 4.0,
            vy: 0.0,
            vz: 0.0,
            in_ground: false,
        };
        let impact = riptide.sweep_tick(wall, |_, _, _| None);
        let effects = riptide.resolve_impact(
            impact,
            &ProjectileShot {
                trident_riptide: 2,
                ..Default::default()
            },
            0,
        );
        assert_eq!(effects, vec![ProjectileEffect::RiptideDash(2)]);
        riptide.unstick();
        assert!(!riptide.in_ground);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "ticked through both")]
    fn mixing_legacy_and_vanilla_tick_paths_is_rejected() {
        let mut mgr = StatusEffectManager::default();
        mgr.add(effect(StatusEffectKind::Speed, 0, 10));
        let _ = mgr.tick_all();
        let _ = mgr.tick_vanilla(10.0);
    }

    /// Approximate equality for delta fields (f32 arithmetic is not exact).
    fn approx(a: f32, b: f32) -> bool {
        (a - b).abs() < 1.0e-5
    }

    fn delta_eq(a: &VanillaEffectDelta, b: &VanillaEffectDelta) -> bool {
        approx(a.hp_delta, b.hp_delta)
            && approx(a.absorption_gain, b.absorption_gain)
            && approx(a.speed_multiplier, b.speed_multiplier)
            && approx(a.mining_speed_multiplier, b.mining_speed_multiplier)
            && approx(a.attack_damage_bonus, b.attack_damage_bonus)
            && approx(a.jump_boost, b.jump_boost)
            && (a.levitation_per_tick - b.levitation_per_tick).abs() < 1.0e-9
            && approx(a.damage_taken_multiplier, b.damage_taken_multiplier)
            && approx(a.hunger_exhaustion, b.hunger_exhaustion)
            && a.fire_immune == b.fire_immune
            && a.water_breathing == b.water_breathing
            && a.slow_falling == b.slow_falling
            && a.night_vision == b.night_vision
            && a.invisibility == b.invisibility
            && a.blindness == b.blindness
            && a.darkness == b.darkness
            && a.glowing == b.glowing
            && a.bad_omen == b.bad_omen
            && a.hero_of_village == b.hero_of_village
            && a.conduit_power == b.conduit_power
    }

    #[test]
    fn per_effect_mechanics_table_matches_vanilla_first_tick() {
        let base = VanillaEffectDelta {
            speed_multiplier: 1.0,
            mining_speed_multiplier: 1.0,
            damage_taken_multiplier: 1.0,
            ..Default::default()
        };
        let cases: &[(StatusEffectKind, VanillaEffectDelta)] = &[
            (
                StatusEffectKind::Speed,
                VanillaEffectDelta {
                    speed_multiplier: 1.2,
                    ..base
                },
            ),
            (
                StatusEffectKind::Slowness,
                VanillaEffectDelta {
                    speed_multiplier: 0.85,
                    ..base
                },
            ),
            (
                StatusEffectKind::Haste,
                VanillaEffectDelta {
                    mining_speed_multiplier: 1.2,
                    ..base
                },
            ),
            (
                StatusEffectKind::MiningFatigue,
                VanillaEffectDelta {
                    mining_speed_multiplier: 0.8,
                    ..base
                },
            ),
            (
                StatusEffectKind::Strength,
                VanillaEffectDelta {
                    attack_damage_bonus: 3.0,
                    ..base
                },
            ),
            (
                StatusEffectKind::InstantHealth,
                VanillaEffectDelta {
                    hp_delta: 4.0,
                    ..base
                },
            ),
            (
                StatusEffectKind::InstantDamage,
                VanillaEffectDelta {
                    hp_delta: -6.0,
                    ..base
                },
            ),
            (
                StatusEffectKind::JumpBoost,
                VanillaEffectDelta {
                    jump_boost: 0.1,
                    ..base
                },
            ),
            (
                StatusEffectKind::Regeneration,
                VanillaEffectDelta {
                    hp_delta: 1.0,
                    ..base
                },
            ),
            (
                StatusEffectKind::Resistance,
                VanillaEffectDelta {
                    damage_taken_multiplier: 0.8,
                    ..base
                },
            ),
            (
                StatusEffectKind::FireResistance,
                VanillaEffectDelta {
                    fire_immune: true,
                    ..base
                },
            ),
            (
                StatusEffectKind::WaterBreathing,
                VanillaEffectDelta {
                    water_breathing: true,
                    ..base
                },
            ),
            (
                StatusEffectKind::Invisibility,
                VanillaEffectDelta {
                    invisibility: true,
                    ..base
                },
            ),
            (
                StatusEffectKind::Blindness,
                VanillaEffectDelta {
                    blindness: true,
                    ..base
                },
            ),
            (
                StatusEffectKind::NightVision,
                VanillaEffectDelta {
                    night_vision: true,
                    ..base
                },
            ),
            (
                StatusEffectKind::Hunger,
                VanillaEffectDelta {
                    hunger_exhaustion: 0.005,
                    ..base
                },
            ),
            (
                StatusEffectKind::Weakness,
                VanillaEffectDelta {
                    attack_damage_bonus: -4.0,
                    ..base
                },
            ),
            (
                StatusEffectKind::Poison,
                VanillaEffectDelta {
                    hp_delta: -1.0,
                    ..base
                },
            ),
            (
                StatusEffectKind::Wither,
                VanillaEffectDelta {
                    hp_delta: -1.0,
                    ..base
                },
            ),
            (
                StatusEffectKind::Absorption,
                VanillaEffectDelta {
                    absorption_gain: 4.0,
                    ..base
                },
            ),
            (
                StatusEffectKind::SlowFalling,
                VanillaEffectDelta {
                    slow_falling: true,
                    ..base
                },
            ),
            (
                StatusEffectKind::Levitation,
                VanillaEffectDelta {
                    levitation_per_tick: 0.05,
                    ..base
                },
            ),
            (
                StatusEffectKind::Glowing,
                VanillaEffectDelta {
                    glowing: true,
                    ..base
                },
            ),
            (
                StatusEffectKind::BadOmen,
                VanillaEffectDelta {
                    bad_omen: true,
                    ..base
                },
            ),
            (
                StatusEffectKind::HeroOfTheVillage,
                VanillaEffectDelta {
                    hero_of_village: true,
                    ..base
                },
            ),
            (
                StatusEffectKind::ConduitPower,
                VanillaEffectDelta {
                    water_breathing: true,
                    conduit_power: true,
                    ..base
                },
            ),
            (
                StatusEffectKind::Darkness,
                VanillaEffectDelta {
                    darkness: true,
                    ..base
                },
            ),
        ];
        for (kind, expected) in cases {
            let mut mgr = StatusEffectManager::default();
            mgr.add(effect(*kind, 0, 2));
            let delta = mgr.tick_vanilla(10.0);
            assert!(
                delta_eq(&delta, expected),
                "{kind:?}: got {delta:?}, want {expected:?}"
            );
            assert_eq!(mgr.len(), 1, "{kind:?} must still be active after one tick");
            let _ = mgr.tick_vanilla(10.0);
            assert!(mgr.is_empty(), "{kind:?} must expire after its duration");
        }
        assert_eq!(
            cases.len(),
            27,
            "table must cover every registered kind once"
        );
    }
}
