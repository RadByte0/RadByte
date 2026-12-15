//! Vanilla JSON recipe types, enchanting table costs, anvil XP limits, and brewing rules.

use serde::Deserialize;

use crate::world::vanilla::random::Xoroshiro128PlusPlus;

pub const ANVIL_TOO_EXPENSIVE_LIMIT: u32 = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum VanillaRecipeKind {
    #[serde(rename = "minecraft:crafting_shaped")]
    CraftingShaped,
    #[serde(rename = "minecraft:crafting_shapeless")]
    CraftingShapeless,
    #[serde(rename = "minecraft:smelting")]
    Smelting,
    #[serde(rename = "minecraft:blasting")]
    Blasting,
    #[serde(rename = "minecraft:smoking")]
    Smoking,
    #[serde(rename = "minecraft:campfire_cooking")]
    CampfireCooking,
    #[serde(rename = "minecraft:stonecutting")]
    Stonecutting,
    #[serde(rename = "minecraft:smithing_transform")]
    SmithingTransform,
    #[serde(rename = "minecraft:smithing_trim")]
    SmithingTrim,
    #[serde(rename = "minecraft:brewing")]
    Brewing,
    #[serde(rename = "minecraft:crafting_transmute")]
    CraftingTransmute,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VanillaRecipeDef {
    #[serde(rename = "type")]
    pub kind: VanillaRecipeKind,
    #[serde(default)]
    pub result: Option<serde_json::Value>,
}

/// Computes vanilla enchanting table slot levels `[top, middle, bottom]` for `bookshelves` (0..=15).
#[must_use]
pub fn enchanting_slot_costs(bookshelves: u8, seed: i64) -> [u8; 3] {
    let shelves = u32::from(bookshelves.min(15));
    let mut rng = Xoroshiro128PlusPlus::from_seed(seed);
    let base = rng.next_int_bounded(8) + 1 + (shelves >> 1) + rng.next_int_bounded(shelves + 1);
    let top = (base / 3).clamp(1, 30) as u8;
    let mid = ((base * 2 / 3 + 1).min(30)) as u8;
    let bot = (base.max(shelves * 2).min(30)) as u8;
    [top, mid, bot]
}

/// Computes anvil XP level cost; returns `None` when `>= 40` ("Too Expensive!").
#[must_use]
pub fn anvil_xp_cost(prior_work: u32, renamed: bool, ench_cost: u32) -> Option<u32> {
    let penalty = (1_u32 << prior_work.min(30)).saturating_sub(1);
    let total = penalty
        .saturating_add(ench_cost)
        .saturating_add(if renamed { 1 } else { 0 });
    if total >= ANVIL_TOO_EXPENSIVE_LIMIT {
        None
    } else {
        Some(total.max(1))
    }
}

/// Resolves vanilla brewing stand potion transitions.
#[must_use]
pub fn brew_potion(base: &str, reagent: &str) -> Option<&'static str> {
    match (base, reagent) {
        ("minecraft:water", "minecraft:nether_wart") => Some("minecraft:awkward"),
        ("minecraft:awkward", "minecraft:sugar") => Some("minecraft:swiftness"),
        ("minecraft:awkward", "minecraft:blaze_powder") => Some("minecraft:strength"),
        ("minecraft:awkward", "minecraft:glistering_melon_slice") => Some("minecraft:healing"),
        ("minecraft:awkward", "minecraft:golden_carrot") => Some("minecraft:night_vision"),
        ("minecraft:awkward", "minecraft:magma_cream") => Some("minecraft:fire_resistance"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_vanilla_json_recipe_types() {
        let shaped: VanillaRecipeDef =
            serde_json::from_str(r#"{"type":"minecraft:crafting_shaped"}"#).unwrap();
        assert_eq!(shaped.kind, VanillaRecipeKind::CraftingShaped);

        let smithing: VanillaRecipeDef =
            serde_json::from_str(r#"{"type":"minecraft:smithing_trim"}"#).unwrap();
        assert_eq!(smithing.kind, VanillaRecipeKind::SmithingTrim);
    }

    #[test]
    fn enchanting_anvil_too_expensive_and_brewing_rules() {
        let costs = enchanting_slot_costs(15, 12345);
        assert_eq!(costs[2], 30);
        assert_eq!(anvil_xp_cost(0, true, 5), Some(6));
        assert_eq!(anvil_xp_cost(6, false, 1), None);
        assert_eq!(
            brew_potion("minecraft:water", "minecraft:nether_wart"),
            Some("minecraft:awkward")
        );
        assert_eq!(
            brew_potion("minecraft:awkward", "minecraft:blaze_powder"),
            Some("minecraft:strength")
        );
    }
}
