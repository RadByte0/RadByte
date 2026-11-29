//! Smithing Table (Netherite upgrades) and Stonecutter recipe matching.

use rad_core::packet::play::{ItemComponentPatch, SimpleSlot};

/// A Smithing Table upgrade recipe (`template + base + addition -> result`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmithingUpgradeRecipe {
    /// Required template item ID (e.g. `minecraft:netherite_upgrade_smithing_template`).
    pub template: &'static str,
    /// Required base item ID (e.g. `minecraft:diamond_pickaxe`).
    pub base: &'static str,
    /// Required addition item ID (e.g. `minecraft:netherite_ingot`).
    pub addition: &'static str,
    /// Output item ID (e.g. `minecraft:netherite_pickaxe`).
    pub result: &'static str,
}

/// Vanilla Netherite upgrade recipes.
pub const NETHERITE_UPGRADES: &[SmithingUpgradeRecipe] = &[
    SmithingUpgradeRecipe {
        template: "minecraft:netherite_upgrade_smithing_template",
        base: "minecraft:diamond_sword",
        addition: "minecraft:netherite_ingot",
        result: "minecraft:netherite_sword",
    },
    SmithingUpgradeRecipe {
        template: "minecraft:netherite_upgrade_smithing_template",
        base: "minecraft:diamond_pickaxe",
        addition: "minecraft:netherite_ingot",
        result: "minecraft:netherite_pickaxe",
    },
    SmithingUpgradeRecipe {
        template: "minecraft:netherite_upgrade_smithing_template",
        base: "minecraft:diamond_axe",
        addition: "minecraft:netherite_ingot",
        result: "minecraft:netherite_axe",
    },
    SmithingUpgradeRecipe {
        template: "minecraft:netherite_upgrade_smithing_template",
        base: "minecraft:diamond_shovel",
        addition: "minecraft:netherite_ingot",
        result: "minecraft:netherite_shovel",
    },
    SmithingUpgradeRecipe {
        template: "minecraft:netherite_upgrade_smithing_template",
        base: "minecraft:diamond_hoe",
        addition: "minecraft:netherite_ingot",
        result: "minecraft:netherite_hoe",
    },
    SmithingUpgradeRecipe {
        template: "minecraft:netherite_upgrade_smithing_template",
        base: "minecraft:diamond_helmet",
        addition: "minecraft:netherite_ingot",
        result: "minecraft:netherite_helmet",
    },
    SmithingUpgradeRecipe {
        template: "minecraft:netherite_upgrade_smithing_template",
        base: "minecraft:diamond_chestplate",
        addition: "minecraft:netherite_ingot",
        result: "minecraft:netherite_chestplate",
    },
    SmithingUpgradeRecipe {
        template: "minecraft:netherite_upgrade_smithing_template",
        base: "minecraft:diamond_leggings",
        addition: "minecraft:netherite_ingot",
        result: "minecraft:netherite_leggings",
    },
    SmithingUpgradeRecipe {
        template: "minecraft:netherite_upgrade_smithing_template",
        base: "minecraft:diamond_boots",
        addition: "minecraft:netherite_ingot",
        result: "minecraft:netherite_boots",
    },
];

/// Matches a Smithing Table upgrade and preserves `base_components` (custom name, repair cost, etc.).
#[must_use]
pub fn match_smithing_upgrade(
    template_name: &str,
    base_name: &str,
    addition_name: &str,
    base_components: &ItemComponentPatch,
) -> Option<(&'static str, ItemComponentPatch)> {
    let recipe = NETHERITE_UPGRADES.iter().find(|r| {
        r.template == template_name && r.base == base_name && r.addition == addition_name
    })?;
    let mut out_comp = base_components.clone();
    out_comp.max_damage = None;
    Some((recipe.result, out_comp))
}

/// A Stonecutter 1-to-N recipe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StonecutterRecipe {
    /// Input block item ID.
    pub input: &'static str,
    /// Output item ID.
    pub output: &'static str,
    /// Output item count per 1 input block (`1` or `2`).
    pub count: i32,
}

/// Core Stonecutter recipes for stone, cobblestone, deepslate, and bricks.
pub const STONECUTTER_RECIPES: &[StonecutterRecipe] = &[
    StonecutterRecipe {
        input: "minecraft:stone",
        output: "minecraft:stone_bricks",
        count: 1,
    },
    StonecutterRecipe {
        input: "minecraft:stone",
        output: "minecraft:stone_slab",
        count: 2,
    },
    StonecutterRecipe {
        input: "minecraft:stone",
        output: "minecraft:stone_stairs",
        count: 1,
    },
    StonecutterRecipe {
        input: "minecraft:cobblestone",
        output: "minecraft:cobblestone_slab",
        count: 2,
    },
    StonecutterRecipe {
        input: "minecraft:cobblestone",
        output: "minecraft:cobblestone_stairs",
        count: 1,
    },
    StonecutterRecipe {
        input: "minecraft:cobblestone",
        output: "minecraft:cobblestone_wall",
        count: 1,
    },
    StonecutterRecipe {
        input: "minecraft:stone_bricks",
        output: "minecraft:chiseled_stone_bricks",
        count: 1,
    },
    StonecutterRecipe {
        input: "minecraft:stone_bricks",
        output: "minecraft:stone_brick_slab",
        count: 2,
    },
    StonecutterRecipe {
        input: "minecraft:stone_bricks",
        output: "minecraft:stone_brick_stairs",
        count: 1,
    },
    StonecutterRecipe {
        input: "minecraft:stone_bricks",
        output: "minecraft:stone_brick_wall",
        count: 1,
    },
];

/// Lists all valid Stonecutter outputs for `input_name`.
#[must_use]
pub fn stonecutter_outputs(input_name: &str) -> Vec<&'static StonecutterRecipe> {
    STONECUTTER_RECIPES
        .iter()
        .filter(|r| r.input == input_name)
        .collect()
}

/// Executes a Stonecutter craft, consuming 1 input item and returning the output stack.
#[must_use]
pub fn craft_stonecutter(
    input: &mut SimpleSlot,
    input_name: &str,
    selected_output: &str,
    output_item_id: i32,
) -> Option<SimpleSlot> {
    if input.count <= 0 || output_item_id <= 0 {
        return None;
    }
    let recipe = STONECUTTER_RECIPES
        .iter()
        .find(|r| r.input == input_name && r.output == selected_output)?;
    input.count -= 1;
    if input.count == 0 {
        *input = SimpleSlot::default();
    }
    Some(SimpleSlot {
        count: recipe.count,
        item_id: output_item_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smithing_upgrade_preserves_custom_name_and_repair_cost() {
        let comp = ItemComponentPatch {
            custom_name: Some("Worldbreaker".into()),
            damage: Some(12),
            max_damage: Some(1561),
            repair_cost: Some(3),
            ..Default::default()
        };
        let (result, out_comp) = match_smithing_upgrade(
            "minecraft:netherite_upgrade_smithing_template",
            "minecraft:diamond_pickaxe",
            "minecraft:netherite_ingot",
            &comp,
        )
        .unwrap();
        assert_eq!(result, "minecraft:netherite_pickaxe");
        assert_eq!(out_comp.custom_name.as_deref(), Some("Worldbreaker"));
        assert_eq!(out_comp.repair_cost, Some(3));
        assert_eq!(out_comp.max_damage, None);
    }

    #[test]
    fn stonecutter_lists_and_crafts_slabs_with_count_two() {
        let outputs = stonecutter_outputs("minecraft:stone");
        assert!(outputs.iter().any(|r| r.output == "minecraft:stone_slab"));

        let mut input = SimpleSlot {
            count: 3,
            item_id: 1,
        };
        let out =
            craft_stonecutter(&mut input, "minecraft:stone", "minecraft:stone_slab", 99).unwrap();
        assert_eq!(out.count, 2);
        assert_eq!(out.item_id, 99);
        assert_eq!(input.count, 2);
    }
}
