//! Brewing Stand fuel, potion recipes, modifiers, and 400-tick brew cycle.

/// Ticks required to complete one brewing operation (`20s` at 20 TPS).
pub const BREW_TICKS: u16 = 400;

/// Fuel charges granted by one Blaze Powder.
pub const FUEL_PER_BLAZE_POWDER: u8 = 20;

/// Base potion effect type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PotionKind {
    /// Plain water bottle.
    Water,
    /// Awkward potion (base for most effect potions).
    Awkward,
    /// Mundane potion.
    Mundane,
    /// Thick potion.
    Thick,
    /// Potion of Swiftness.
    Swiftness,
    /// Potion of Fire Resistance.
    FireResistance,
    /// Potion of Healing.
    Healing,
    /// Potion of Regeneration.
    Regeneration,
    /// Potion of Strength.
    Strength,
    /// Potion of Night Vision.
    NightVision,
    /// Potion of Invisibility.
    Invisibility,
    /// Potion of Poison.
    Poison,
    /// Potion of Weakness.
    Weakness,
}

/// Bottle delivery form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PotionForm {
    /// Drinkable glass bottle.
    Normal,
    /// Throwable splash potion.
    Splash,
    /// Area-effect lingering potion.
    Lingering,
}

/// Duration/potency modifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PotionModifier {
    /// Base duration and level I.
    None,
    /// Extended duration (Redstone).
    Extended,
    /// Enhanced potency II (Glowstone).
    Strong,
}

/// Represents a single potion bottle in a Brewing Stand slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PotionStack {
    /// Potion type.
    pub kind: PotionKind,
    /// Bottle form.
    pub form: PotionForm,
    /// Duration/potency modifier.
    pub modifier: PotionModifier,
}

impl PotionStack {
    /// Creates a plain water bottle.
    #[must_use]
    pub const fn water() -> Self {
        Self {
            kind: PotionKind::Water,
            form: PotionForm::Normal,
            modifier: PotionModifier::None,
        }
    }
}

/// Ingredient items accepted by the Brewing Stand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrewIngredient {
    /// `minecraft:nether_wart`
    NetherWart,
    /// `minecraft:sugar`
    Sugar,
    /// `minecraft:magma_cream`
    MagmaCream,
    /// `minecraft:glistering_melon_slice`
    GlisteringMelon,
    /// `minecraft:ghast_tear`
    GhastTear,
    /// `minecraft:blaze_powder`
    BlazePowder,
    /// `minecraft:golden_carrot`
    GoldenCarrot,
    /// `minecraft:spider_eye`
    SpiderEye,
    /// `minecraft:fermented_spider_eye`
    FermentedSpiderEye,
    /// `minecraft:redstone`
    Redstone,
    /// `minecraft:glowstone_dust`
    GlowstoneDust,
    /// `minecraft:gunpowder`
    Gunpowder,
    /// `minecraft:dragon_breath`
    DragonBreath,
}

impl BrewIngredient {
    /// Vanilla item name of this ingredient.
    #[must_use]
    pub const fn item_name(self) -> &'static str {
        match self {
            Self::NetherWart => "minecraft:nether_wart",
            Self::Sugar => "minecraft:sugar",
            Self::MagmaCream => "minecraft:magma_cream",
            Self::GlisteringMelon => "minecraft:glistering_melon_slice",
            Self::GhastTear => "minecraft:ghast_tear",
            Self::BlazePowder => "minecraft:blaze_powder",
            Self::GoldenCarrot => "minecraft:golden_carrot",
            Self::SpiderEye => "minecraft:spider_eye",
            Self::FermentedSpiderEye => "minecraft:fermented_spider_eye",
            Self::Redstone => "minecraft:redstone",
            Self::GlowstoneDust => "minecraft:glowstone_dust",
            Self::Gunpowder => "minecraft:gunpowder",
            Self::DragonBreath => "minecraft:dragon_breath",
        }
    }

    /// Resolves a vanilla item name to a brewing ingredient.
    #[must_use]
    pub fn from_item_name(name: &str) -> Option<Self> {
        [
            Self::NetherWart,
            Self::Sugar,
            Self::MagmaCream,
            Self::GlisteringMelon,
            Self::GhastTear,
            Self::BlazePowder,
            Self::GoldenCarrot,
            Self::SpiderEye,
            Self::FermentedSpiderEye,
            Self::Redstone,
            Self::GlowstoneDust,
            Self::Gunpowder,
            Self::DragonBreath,
        ]
        .into_iter()
        .find(|i| i.item_name() == name)
    }
}

/// Computes the brewed output of applying `ingredient` to `potion`.
#[must_use]
pub const fn brew_potion(potion: PotionStack, ingredient: BrewIngredient) -> Option<PotionStack> {
    match ingredient {
        BrewIngredient::Gunpowder if matches!(potion.form, PotionForm::Normal) => {
            Some(PotionStack {
                form: PotionForm::Splash,
                ..potion
            })
        }
        BrewIngredient::DragonBreath if matches!(potion.form, PotionForm::Splash) => {
            Some(PotionStack {
                form: PotionForm::Lingering,
                ..potion
            })
        }
        BrewIngredient::Redstone
            if matches!(potion.modifier, PotionModifier::None)
                && !matches!(
                    potion.kind,
                    PotionKind::Water
                        | PotionKind::Awkward
                        | PotionKind::Mundane
                        | PotionKind::Thick
                        | PotionKind::Healing
                ) =>
        {
            Some(PotionStack {
                modifier: PotionModifier::Extended,
                ..potion
            })
        }
        BrewIngredient::GlowstoneDust
            if matches!(potion.modifier, PotionModifier::None)
                && matches!(
                    potion.kind,
                    PotionKind::Swiftness
                        | PotionKind::Healing
                        | PotionKind::Regeneration
                        | PotionKind::Strength
                        | PotionKind::Poison
                ) =>
        {
            Some(PotionStack {
                modifier: PotionModifier::Strong,
                ..potion
            })
        }
        BrewIngredient::NetherWart if matches!(potion.kind, PotionKind::Water) => {
            Some(PotionStack {
                kind: PotionKind::Awkward,
                ..potion
            })
        }
        BrewIngredient::Sugar if matches!(potion.kind, PotionKind::Awkward) => Some(PotionStack {
            kind: PotionKind::Swiftness,
            ..potion
        }),
        BrewIngredient::MagmaCream if matches!(potion.kind, PotionKind::Awkward) => {
            Some(PotionStack {
                kind: PotionKind::FireResistance,
                ..potion
            })
        }
        BrewIngredient::GlisteringMelon if matches!(potion.kind, PotionKind::Awkward) => {
            Some(PotionStack {
                kind: PotionKind::Healing,
                ..potion
            })
        }
        BrewIngredient::GhastTear if matches!(potion.kind, PotionKind::Awkward) => {
            Some(PotionStack {
                kind: PotionKind::Regeneration,
                ..potion
            })
        }
        BrewIngredient::BlazePowder if matches!(potion.kind, PotionKind::Awkward) => {
            Some(PotionStack {
                kind: PotionKind::Strength,
                ..potion
            })
        }
        BrewIngredient::GoldenCarrot if matches!(potion.kind, PotionKind::Awkward) => {
            Some(PotionStack {
                kind: PotionKind::NightVision,
                ..potion
            })
        }
        BrewIngredient::SpiderEye if matches!(potion.kind, PotionKind::Awkward) => {
            Some(PotionStack {
                kind: PotionKind::Poison,
                ..potion
            })
        }
        BrewIngredient::FermentedSpiderEye if matches!(potion.kind, PotionKind::NightVision) => {
            Some(PotionStack {
                kind: PotionKind::Invisibility,
                ..potion
            })
        }
        BrewIngredient::FermentedSpiderEye if matches!(potion.kind, PotionKind::Water) => {
            Some(PotionStack {
                kind: PotionKind::Weakness,
                ..potion
            })
        }
        _ => None,
    }
}

/// State of a Brewing Stand block entity.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BrewingStandState {
    /// Remaining brew fuel (`0..=20`).
    pub fuel: u8,
    /// Available Blaze Powder count in the fuel slot.
    pub blaze_powder_count: u8,
    /// Remaining ticks in the active brew (`0` when idle, counts down from `400`).
    pub brew_time: u16,
    /// Active ingredient in the top slot.
    pub ingredient: Option<(BrewIngredient, u8)>,
    /// Three bottom bottle slots.
    pub bottles: [Option<PotionStack>; 3],
}

impl BrewingStandState {
    /// Advances the Brewing Stand by one game tick, returning `true` when a brew completes.
    pub fn tick(&mut self) -> bool {
        if self.fuel == 0 && self.blaze_powder_count > 0 && self.can_brew() {
            self.blaze_powder_count -= 1;
            self.fuel = FUEL_PER_BLAZE_POWDER;
        }

        if !self.can_brew() || self.fuel == 0 {
            self.brew_time = 0;
            return false;
        }

        if self.brew_time == 0 {
            self.brew_time = BREW_TICKS;
            return false;
        }

        self.brew_time -= 1;
        if self.brew_time > 0 {
            return false;
        }

        if let Some((ing, count)) = self.ingredient {
            for slot in &mut self.bottles {
                if let Some(p) = *slot
                    && let Some(next) = brew_potion(p, ing)
                {
                    *slot = Some(next);
                }
            }
            if count <= 1 {
                self.ingredient = None;
            } else {
                self.ingredient = Some((ing, count - 1));
            }
            self.fuel = self.fuel.saturating_sub(1);
            return true;
        }
        false
    }

    fn can_brew(&self) -> bool {
        let Some((ing, count)) = self.ingredient else {
            return false;
        };
        if count == 0 {
            return false;
        }
        self.bottles
            .iter()
            .flatten()
            .any(|p| brew_potion(*p, ing).is_some())
    }
}

/// Dimension-keyed store of active Brewing Stands.
#[derive(Debug, Default)]
pub struct BrewingStandStore {
    stands: std::collections::HashMap<
        (crate::world::worldgen::DimensionId, i32, i32, i32),
        BrewingStandState,
    >,
}

impl BrewingStandStore {
    /// Returns a mutable reference to the Brewing Stand at `(dim, x, y, z)`, creating one if absent.
    pub fn ensure_stand(
        &mut self,
        dim: crate::world::worldgen::DimensionId,
        x: i32,
        y: i32,
        z: i32,
    ) -> &mut BrewingStandState {
        self.stands.entry((dim, x, y, z)).or_default()
    }

    /// Removes the Brewing Stand at `(dim, x, y, z)` when broken.
    pub fn remove_stand(
        &mut self,
        dim: crate::world::worldgen::DimensionId,
        x: i32,
        y: i32,
        z: i32,
    ) -> Option<BrewingStandState> {
        self.stands.remove(&(dim, x, y, z))
    }

    /// Advances all active Brewing Stands by one tick, returning how many completed a brew.
    pub fn tick_all(&mut self) -> usize {
        let mut completed = 0;
        for stand in self.stands.values_mut() {
            if stand.tick() {
                completed += 1;
            }
        }
        completed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brewing_stand_consumes_fuel_and_brews_awkward_then_swiftness_splash() {
        let mut stand = BrewingStandState {
            blaze_powder_count: 1,
            ingredient: Some((BrewIngredient::NetherWart, 1)),
            bottles: [Some(PotionStack::water()), Some(PotionStack::water()), None],
            ..Default::default()
        };

        let mut completed = false;
        for _ in 0..=BREW_TICKS {
            if stand.tick() {
                completed = true;
                break;
            }
        }
        assert!(completed);
        assert_eq!(stand.fuel, FUEL_PER_BLAZE_POWDER - 1);
        assert_eq!(stand.bottles[0].unwrap().kind, PotionKind::Awkward);
        assert!(stand.ingredient.is_none());

        stand.ingredient = Some((BrewIngredient::Sugar, 1));
        for _ in 0..=BREW_TICKS {
            if stand.tick() {
                break;
            }
        }
        assert_eq!(stand.bottles[0].unwrap().kind, PotionKind::Swiftness);

        stand.ingredient = Some((BrewIngredient::Gunpowder, 1));
        for _ in 0..=BREW_TICKS {
            if stand.tick() {
                break;
            }
        }
        assert_eq!(stand.bottles[0].unwrap().form, PotionForm::Splash);
    }

    #[test]
    fn brewing_chain_by_item_names_water_to_swiftness() {
        // One full name-driven chain: water -nether_wart-> awkward -sugar-> swiftness.
        let mut stand = BrewingStandState {
            blaze_powder_count: 1,
            ingredient: Some((
                BrewIngredient::from_item_name("minecraft:nether_wart").unwrap(),
                1,
            )),
            bottles: [Some(PotionStack::water()), None, None],
            ..Default::default()
        };
        assert_eq!(
            BrewIngredient::BlazePowder.item_name(),
            "minecraft:blaze_powder"
        );
        for _ in 0..=BREW_TICKS {
            if stand.tick() {
                break;
            }
        }
        assert_eq!(stand.bottles[0].unwrap().kind, PotionKind::Awkward);
        stand.ingredient = Some((
            BrewIngredient::from_item_name("minecraft:sugar").unwrap(),
            1,
        ));
        stand.blaze_powder_count = 1;
        for _ in 0..=BREW_TICKS {
            if stand.tick() {
                break;
            }
        }
        assert_eq!(stand.bottles[0].unwrap().kind, PotionKind::Swiftness);
        assert!(stand.ingredient.is_none());
        assert!(BrewIngredient::from_item_name("minecraft:dirt").is_none());
    }
}
