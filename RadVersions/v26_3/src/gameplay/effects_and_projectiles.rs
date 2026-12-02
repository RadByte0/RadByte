//! Vanilla projectile physics (arrows, tridents, pearls, potions, fireballs) and status effects.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectileKind {
    Arrow,
    Trident,
    Snowball,
    Egg,
    EnderPearl,
    SplashPotion,
    Fireball,
}

impl ProjectileKind {
    #[must_use]
    pub const fn gravity(self) -> f64 {
        match self {
            Self::Arrow | Self::Trident | Self::SplashPotion => 0.05,
            Self::Snowball | Self::Egg | Self::EnderPearl => 0.03,
            Self::Fireball => 0.0,
        }
    }

    #[must_use]
    pub const fn drag(self) -> f64 {
        match self {
            Self::Fireball => 0.95,
            _ => 0.99,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProjectileState {
    pub kind: ProjectileKind,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub vx: f64,
    pub vy: f64,
    pub vz: f64,
    pub in_ground: bool,
}

impl ProjectileState {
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatusEffectKind {
    Speed,
    Slowness,
    Haste,
    MiningFatigue,
    Strength,
    InstantHealth,
    InstantDamage,
    JumpBoost,
    Regeneration,
    Resistance,
    FireResistance,
    WaterBreathing,
    Invisibility,
    Blindness,
    NightVision,
    Hunger,
    Weakness,
    Poison,
    Wither,
    Absorption,
    SlowFalling,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActiveEffect {
    pub kind: StatusEffectKind,
    pub amplifier: u8,
    pub duration_ticks: u32,
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct EffectTickDelta {
    pub hp_delta: f32,
    pub speed_multiplier: f32,
    pub fire_immune: bool,
    pub water_breathing: bool,
    pub slow_falling: bool,
}

#[derive(Debug, Default, Clone)]
pub struct StatusEffectManager {
    active: Vec<ActiveEffect>,
}

impl StatusEffectManager {
    pub fn add(&mut self, effect: ActiveEffect) {
        if let Some(existing) = self.active.iter_mut().find(|e| e.kind == effect.kind) {
            if effect.amplifier > existing.amplifier
                || (effect.amplifier == existing.amplifier
                    && effect.duration_ticks > existing.duration_ticks)
            {
                *existing = effect;
            }
        } else {
            self.active.push(effect);
        }
    }

    pub fn clear(&mut self) {
        self.active.clear();
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.active.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.active.is_empty()
    }

    pub fn tick_all(&mut self) -> EffectTickDelta {
        let mut delta = EffectTickDelta {
            speed_multiplier: 1.0,
            ..Default::default()
        };
        for eff in &mut self.active {
            match eff.kind {
                StatusEffectKind::Speed => {
                    delta.speed_multiplier *= 1.0 + 0.2 * f32::from(eff.amplifier + 1);
                }
                StatusEffectKind::Slowness => {
                    delta.speed_multiplier *= (1.0 - 0.15 * f32::from(eff.amplifier + 1)).max(0.0);
                }
                StatusEffectKind::Regeneration => delta.hp_delta += 0.05,
                StatusEffectKind::Poison | StatusEffectKind::Wither => delta.hp_delta -= 0.05,
                StatusEffectKind::FireResistance => delta.fire_immune = true,
                StatusEffectKind::WaterBreathing => delta.water_breathing = true,
                StatusEffectKind::SlowFalling => delta.slow_falling = true,
                _ => {}
            }
            eff.duration_ticks = eff.duration_ticks.saturating_sub(1);
        }
        self.active.retain(|e| e.duration_ticks > 0);
        delta
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
