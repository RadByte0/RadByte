//! Vanilla fluid flow/interactions, fire spread/burnout, and gravity-affected `FallingBlockEntity`.

use crate::world::worldgen::DimensionId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FluidKind {
    Water,
    Lava,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FluidInteraction {
    None,
    Obsidian,
    Cobblestone,
    Stone,
    Basalt,
}

/// Returns how many levels a fluid drops per horizontal block spread.
#[must_use]
pub const fn flow_drop_per_block(kind: FluidKind, dim: DimensionId) -> u8 {
    match (kind, dim) {
        (FluidKind::Water, _) => 1,
        (FluidKind::Lava, DimensionId::Nether) => 1,
        (FluidKind::Lava, _) => 2,
    }
}

/// Returns `true` when flowing water converts into a water source block.
#[must_use]
pub const fn forms_infinite_water_source(
    adjacent_water_sources: u8,
    supported_below: bool,
) -> bool {
    adjacent_water_sources >= 2 && supported_below
}

/// Resolves vanilla lava/water/blue-ice interactions.
#[must_use]
pub const fn resolve_fluid_interaction(
    lava_is_source: bool,
    lava_falling_on_water: bool,
    touching_water: bool,
    over_soul_soil_next_to_blue_ice: bool,
) -> FluidInteraction {
    if over_soul_soil_next_to_blue_ice {
        return FluidInteraction::Basalt;
    }
    if lava_falling_on_water {
        return FluidInteraction::Stone;
    }
    if touching_water {
        if lava_is_source {
            return FluidInteraction::Obsidian;
        }
        return FluidInteraction::Cobblestone;
    }
    FluidInteraction::None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FireOutcome {
    Keep(u8),
    BurnOut,
    Spread(u8),
}

/// Steps a fire block tick respecting `doFireTick`.
#[must_use]
pub const fn step_fire(
    age: u8,
    do_fire_tick: bool,
    has_flammable_neighbor: bool,
    rain_exposed: bool,
) -> FireOutcome {
    if !do_fire_tick {
        return FireOutcome::Keep(age);
    }
    if rain_exposed || age >= 15 {
        return FireOutcome::BurnOut;
    }
    if has_flammable_neighbor && age >= 3 {
        return FireOutcome::Spread(age + 1);
    }
    FireOutcome::Keep(age + 1)
}

/// Returns `true` if `name` is a vanilla gravity-affected block.
#[must_use]
pub fn is_gravity_block_name(name: &str) -> bool {
    let bare = name.strip_prefix("minecraft:").unwrap_or(name);
    matches!(
        bare,
        "sand"
            | "red_sand"
            | "gravel"
            | "anvil"
            | "chipped_anvil"
            | "damaged_anvil"
            | "pointed_dripstone"
    ) || bare.ends_with("_concrete_powder")
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FallingBlockEntity {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub vy: f64,
    pub block_id: u16,
    pub fall_distance: f32,
}

impl FallingBlockEntity {
    /// Advances 1 tick (20 TPS) of gravity; returns `true` when landing on a solid block.
    pub fn step_tick(&mut self, is_solid_below: bool) -> bool {
        if is_solid_below && self.vy <= 0.0 {
            self.vy = 0.0;
            return true;
        }
        self.vy = (self.vy - 0.04) * 0.98;
        self.y += self.vy;
        if self.vy < 0.0 {
            self.fall_distance += (-self.vy) as f32;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn water_infinite_source_and_lava_dimension_spread() {
        assert_eq!(
            flow_drop_per_block(FluidKind::Water, DimensionId::Overworld),
            1
        );
        assert_eq!(
            flow_drop_per_block(FluidKind::Lava, DimensionId::Overworld),
            2
        );
        assert_eq!(flow_drop_per_block(FluidKind::Lava, DimensionId::Nether), 1);
        assert!(forms_infinite_water_source(2, true));
        assert!(!forms_infinite_water_source(1, true));
    }

    #[test]
    fn fluid_interactions_produce_obsidian_cobblestone_stone_and_basalt() {
        assert_eq!(
            resolve_fluid_interaction(true, false, true, false),
            FluidInteraction::Obsidian
        );
        assert_eq!(
            resolve_fluid_interaction(false, false, true, false),
            FluidInteraction::Cobblestone
        );
        assert_eq!(
            resolve_fluid_interaction(false, true, false, false),
            FluidInteraction::Stone
        );
        assert_eq!(
            resolve_fluid_interaction(false, false, false, true),
            FluidInteraction::Basalt
        );
    }

    #[test]
    fn fire_spread_and_burnout_respect_do_fire_tick() {
        assert_eq!(step_fire(5, false, true, true), FireOutcome::Keep(5));
        assert_eq!(step_fire(15, true, true, false), FireOutcome::BurnOut);
        assert_eq!(step_fire(4, true, true, false), FireOutcome::Spread(5));
    }

    #[test]
    fn falling_block_entity_gravity_and_landing() {
        assert!(is_gravity_block_name("minecraft:sand"));
        assert!(is_gravity_block_name("minecraft:red_concrete_powder"));
        assert!(!is_gravity_block_name("minecraft:stone"));

        let mut sand = FallingBlockEntity {
            x: 0.5,
            y: 70.0,
            z: 0.5,
            vy: 0.0,
            block_id: 6,
            fall_distance: 0.0,
        };
        assert!(!sand.step_tick(false));
        assert!(sand.y < 70.0);
        assert!(sand.step_tick(true));
    }
}
