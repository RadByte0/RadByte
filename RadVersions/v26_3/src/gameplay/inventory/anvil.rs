//! Anvil repair, renaming, prior-work penalty, and XP level cost logic.

use rad_core::packet::play::{ItemComponentPatch, SimpleSlot};

use crate::gameplay::xp::PlayerXpState;

/// Maximum Anvil rename string length in vanilla Minecraft.
pub const MAX_ANVIL_NAME_LEN: usize = 50;

/// Maximum survival XP level cost before the Anvil refuses with "Too Expensive!".
pub const MAX_ANVIL_SURVIVAL_COST: i32 = 39;

/// Result of computing an Anvil operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnvilOutcome {
    /// A valid output item is ready to be crafted for `level_cost` XP levels.
    Ready {
        /// Resulting item stack.
        result: SimpleSlot,
        /// Resulting item components (updated durability, custom name, repair cost).
        components: ItemComponentPatch,
        /// XP levels required to perform the operation.
        level_cost: i32,
        /// Number of items consumed from the right input slot (`0` if rename-only).
        right_consumed: i32,
    },
    /// Operation exceeds `MAX_ANVIL_SURVIVAL_COST` (`>= 40` levels) in non-creative mode.
    TooExpensive {
        /// Computed level cost (`>= 40`).
        level_cost: i32,
    },
}

/// Errors returned when executing an Anvil craft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnvilError {
    /// Inputs do not produce a valid Anvil result.
    InvalidInputs,
    /// Cost is `>= 40` levels in non-creative mode.
    TooExpensive {
        /// Computed level cost (`>= 40`).
        level_cost: i32,
    },
    /// Player does not have enough XP levels.
    InsufficientXp {
        /// Required XP levels.
        required: i32,
        /// Player's current XP levels.
        current: i32,
    },
}

/// Returns `true` when `material_name` repairs `item_name` on an anvil
/// (vanilla per-tier repair materials; wooden tier accepts any planks).
#[must_use]
pub fn is_repair_material(item_name: &str, material_name: &str) -> bool {
    let required: &[&str] = if item_name.starts_with("minecraft:wooden_") {
        &[
            "minecraft:oak_planks",
            "minecraft:spruce_planks",
            "minecraft:birch_planks",
            "minecraft:jungle_planks",
            "minecraft:acacia_planks",
            "minecraft:dark_oak_planks",
            "minecraft:mangrove_planks",
            "minecraft:cherry_planks",
            "minecraft:pale_oak_planks",
            "minecraft:bamboo_planks",
        ]
    } else if item_name.starts_with("minecraft:stone_") {
        &["minecraft:cobblestone", "minecraft:blackstone"]
    } else if item_name.starts_with("minecraft:iron_")
        || item_name.starts_with("minecraft:chainmail_")
    {
        &["minecraft:iron_ingot"]
    } else if item_name.starts_with("minecraft:golden_") {
        &["minecraft:gold_ingot"]
    } else if item_name.starts_with("minecraft:diamond_") {
        &["minecraft:diamond"]
    } else if item_name.starts_with("minecraft:netherite_") {
        &["minecraft:netherite_ingot"]
    } else if item_name.starts_with("minecraft:leather_") {
        &["minecraft:leather"]
    } else if item_name.starts_with("minecraft:turtle_") {
        &["minecraft:scute"]
    } else {
        &[]
    };
    required.contains(&material_name)
}

/// Computes the Anvil preview result for `(left, right)` inputs and optional `rename_text`.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn compute_anvil_result(
    left: SimpleSlot,
    left_comp: &ItemComponentPatch,
    right: SimpleSlot,
    right_comp: &ItemComponentPatch,
    rename_text: Option<&str>,
    max_durability: Option<i32>,
    is_repair_material: bool,
    is_creative: bool,
) -> Option<AnvilOutcome> {
    if left.count <= 0 || left.item_id <= 0 {
        return None;
    }

    let mut out_comp = left_comp.clone();
    let mut cost =
        left_comp.repair_cost.unwrap_or(0).max(0) + right_comp.repair_cost.unwrap_or(0).max(0);
    let mut repaired = false;
    let mut right_consumed = 0_i32;

    if right.count > 0 && right.item_id > 0 {
        let max_dmg = max_durability.or(left_comp.max_damage).unwrap_or(0);
        let left_dmg = left_comp.damage.unwrap_or(0).max(0);

        if right.item_id == left.item_id && max_dmg > 0 && left_dmg > 0 {
            let right_dmg = right_comp.damage.unwrap_or(0).max(0);
            let left_rem = (max_dmg - left_dmg).max(0);
            let right_rem = (max_dmg - right_dmg).max(0);
            let bonus = (max_dmg * 12) / 100;
            let combined_rem = (left_rem + right_rem + bonus).min(max_dmg);
            let new_dmg = (max_dmg - combined_rem).max(0);
            out_comp.damage = if new_dmg == 0 { None } else { Some(new_dmg) };
            cost += 2;
            repaired = true;
            right_consumed = 1;
        } else if is_repair_material && max_dmg > 0 && left_dmg > 0 {
            let per_unit = (max_dmg / 4).max(1);
            let mut dmg = left_dmg;
            let mut used = 0_i32;
            while dmg > 0 && used < right.count {
                dmg = (dmg - per_unit).max(0);
                used += 1;
                cost += 1;
            }
            if used > 0 {
                out_comp.damage = if dmg == 0 { None } else { Some(dmg) };
                repaired = true;
                right_consumed = used;
            }
        } else {
            return None;
        }
    }

    let mut renamed = false;
    if let Some(raw_name) = rename_text {
        let trimmed: String = raw_name.trim().chars().take(MAX_ANVIL_NAME_LEN).collect();
        if trimmed.is_empty() {
            if out_comp.custom_name.is_some() {
                out_comp.custom_name = None;
                cost += 1;
                renamed = true;
            }
        } else if out_comp.custom_name.as_deref() != Some(trimmed.as_str()) {
            out_comp.custom_name = Some(trimmed);
            cost += 1;
            renamed = true;
        }
    }

    if !repaired && !renamed {
        return None;
    }

    if cost < 1 {
        cost = 1;
    }

    if !is_creative && cost > MAX_ANVIL_SURVIVAL_COST {
        return Some(AnvilOutcome::TooExpensive { level_cost: cost });
    }

    if repaired {
        let prior = left_comp
            .repair_cost
            .unwrap_or(0)
            .max(right_comp.repair_cost.unwrap_or(0))
            .max(0);
        out_comp.repair_cost = Some(prior.saturating_mul(2).saturating_add(1));
    }

    Some(AnvilOutcome::Ready {
        result: left,
        components: out_comp,
        level_cost: cost,
        right_consumed,
    })
}

/// Executes an Anvil craft, consuming inputs and player XP levels.
#[allow(clippy::too_many_arguments)]
pub fn apply_anvil_craft(
    left: &mut SimpleSlot,
    left_comp: &mut ItemComponentPatch,
    right: &mut SimpleSlot,
    right_comp: &mut ItemComponentPatch,
    rename_text: Option<&str>,
    max_durability: Option<i32>,
    is_repair_material: bool,
    xp: &mut PlayerXpState,
    is_creative: bool,
) -> Result<(SimpleSlot, ItemComponentPatch, i32), AnvilError> {
    let outcome = compute_anvil_result(
        *left,
        left_comp,
        *right,
        right_comp,
        rename_text,
        max_durability,
        is_repair_material,
        is_creative,
    )
    .ok_or(AnvilError::InvalidInputs)?;

    match outcome {
        AnvilOutcome::TooExpensive { level_cost } => Err(AnvilError::TooExpensive { level_cost }),
        AnvilOutcome::Ready {
            result,
            components,
            level_cost,
            right_consumed,
        } => {
            if !is_creative && !xp.consume_levels(level_cost) {
                return Err(AnvilError::InsufficientXp {
                    required: level_cost,
                    current: xp.level,
                });
            }

            *left = SimpleSlot::default();
            *left_comp = ItemComponentPatch::default();
            if right_consumed > 0 {
                right.count = (right.count - right_consumed).max(0);
                if right.count == 0 {
                    *right = SimpleSlot::default();
                    *right_comp = ItemComponentPatch::default();
                }
            }

            Ok((result, components, level_cost))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anvil_same_item_repair_and_rename_updates_durability_and_xp() {
        let mut left = SimpleSlot {
            count: 1,
            item_id: 10,
        };
        let mut left_comp = ItemComponentPatch {
            damage: Some(200),
            max_damage: Some(250),
            ..Default::default()
        };
        let mut right = SimpleSlot {
            count: 1,
            item_id: 10,
        };
        let mut right_comp = ItemComponentPatch {
            damage: Some(150),
            max_damage: Some(250),
            ..Default::default()
        };
        let mut xp = PlayerXpState::default();
        xp.add_levels(5);

        let (out, out_comp, cost) = apply_anvil_craft(
            &mut left,
            &mut left_comp,
            &mut right,
            &mut right_comp,
            Some("Excalibur"),
            Some(250),
            false,
            &mut xp,
            false,
        )
        .unwrap();

        assert_eq!(out.item_id, 10);
        assert_eq!(cost, 3); // 2 repair + 1 rename
        assert_eq!(xp.level, 2);
        assert_eq!(out_comp.custom_name.as_deref(), Some("Excalibur"));
        assert_eq!(out_comp.repair_cost, Some(1));
        // left_rem=50, right_rem=100, bonus=30 -> 180 rem -> 70 damage
        assert_eq!(out_comp.damage, Some(70));
        assert_eq!(left.count, 0);
        assert_eq!(right.count, 0);
    }

    #[test]
    fn anvil_material_repair_and_too_expensive_cap_work() {
        let mut left = SimpleSlot {
            count: 1,
            item_id: 10,
        };
        let mut left_comp = ItemComponentPatch {
            damage: Some(180),
            max_damage: Some(200),
            repair_cost: Some(38),
            ..Default::default()
        };
        let mut right = SimpleSlot {
            count: 5,
            item_id: 20,
        };
        let mut right_comp = ItemComponentPatch::default();
        let mut xp = PlayerXpState::default();
        xp.add_levels(50);

        let err = apply_anvil_craft(
            &mut left,
            &mut left_comp,
            &mut right,
            &mut right_comp,
            None,
            Some(200),
            true,
            &mut xp,
            false,
        )
        .unwrap_err();
        assert!(matches!(err, AnvilError::TooExpensive { level_cost: 42 }));

        // Creative bypasses MAX_ANVIL_SURVIVAL_COST and consumes 4 material units (50/unit).
        let (_, out_comp, cost) = apply_anvil_craft(
            &mut left,
            &mut left_comp,
            &mut right,
            &mut right_comp,
            None,
            Some(200),
            true,
            &mut xp,
            true,
        )
        .unwrap();
        assert_eq!(cost, 42);
        assert_eq!(out_comp.damage, None);
        assert_eq!(right.count, 1);
    }
}
