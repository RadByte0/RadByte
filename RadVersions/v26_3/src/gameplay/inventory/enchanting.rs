//! Enchanting Table offer generation, bookshelf power scaling, and XP/Lapis cost application.

use crate::gameplay::xp::PlayerXpState;

/// Maximum number of bookshelves that contribute to Enchanting Table power.
pub const MAX_BOOKSHELVES: u8 = 15;

/// Core survival enchantments supported by the Enchanting Table engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnchantmentKind {
    /// `minecraft:protection`
    Protection,
    /// `minecraft:sharpness`
    Sharpness,
    /// `minecraft:efficiency`
    Efficiency,
    /// `minecraft:unbreaking`
    Unbreaking,
    /// `minecraft:fortune`
    Fortune,
    /// `minecraft:feather_falling`
    FeatherFalling,
    /// `minecraft:power`
    Power,
}

/// A single Enchanting Table slot offer (`0..=2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnchantOffer {
    /// Enchantment granted.
    pub enchantment: EnchantmentKind,
    /// Enchantment tier (`1..=4`).
    pub level: u8,
    /// Minimum player XP level required to unlock this slot.
    pub required_player_level: i32,
    /// XP levels deducted when enchanting (`1..=3`).
    pub xp_level_cost: i32,
    /// Lapis Lazuli items consumed (`1..=3`).
    pub lapis_cost: i32,
}

/// Errors returned when applying an Enchanting Table offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnchantError {
    /// Player level is below `required_player_level`.
    LevelTooLow {
        /// Required player level.
        required: i32,
        /// Current player level.
        current: i32,
    },
    /// Player does not have enough Lapis Lazuli.
    InsufficientLapis {
        /// Required lapis count.
        required: i32,
        /// Provided lapis count.
        available: i32,
    },
}

/// Generates 3 deterministic Enchanting Table offers scaled by `bookshelf_count` (`0..=15`).
#[must_use]
pub fn compute_enchant_offers(bookshelf_count: u8, seed: u64) -> [EnchantOffer; 3] {
    let shelves = i32::from(bookshelf_count.min(MAX_BOOKSHELVES));
    let base = ((seed % 8) as i32) + 1 + (shelves / 2);
    let slot1_req = (base / 3).max(1);
    let slot2_req = ((base * 2) / 3).max(2);
    let slot3_req = (shelves * 2).max(base).clamp(3, 30);

    let pool = [
        EnchantmentKind::Efficiency,
        EnchantmentKind::Unbreaking,
        EnchantmentKind::Sharpness,
        EnchantmentKind::Protection,
        EnchantmentKind::Fortune,
        EnchantmentKind::FeatherFalling,
        EnchantmentKind::Power,
    ];
    let pick = |offset: usize| pool[((seed as usize).wrapping_add(offset)) % pool.len()];

    [
        EnchantOffer {
            enchantment: pick(0),
            level: 1,
            required_player_level: slot1_req,
            xp_level_cost: 1,
            lapis_cost: 1,
        },
        EnchantOffer {
            enchantment: pick(1),
            level: if shelves >= 8 { 2 } else { 1 },
            required_player_level: slot2_req,
            xp_level_cost: 2,
            lapis_cost: 2,
        },
        EnchantOffer {
            enchantment: pick(2),
            level: if shelves >= 15 {
                4
            } else if shelves >= 10 {
                3
            } else {
                2
            },
            required_player_level: slot3_req,
            xp_level_cost: 3,
            lapis_cost: 3,
        },
    ]
}

impl EnchantmentKind {
    /// Vanilla registry name of this enchantment.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Protection => "minecraft:protection",
            Self::Sharpness => "minecraft:sharpness",
            Self::Efficiency => "minecraft:efficiency",
            Self::Unbreaking => "minecraft:unbreaking",
            Self::Fortune => "minecraft:fortune",
            Self::FeatherFalling => "minecraft:feather_falling",
            Self::Power => "minecraft:power",
        }
    }
}

/// Result of applying an offer to an item. The enchantment itself cannot be
/// persisted yet (`ItemComponentPatch` has no enchantments component —
/// RadCore-owned), so callers receive this record and the item is unchanged
/// beyond costs; wiring the component is coordinator work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnchantApplication {
    /// Enchantment granted.
    pub enchantment: EnchantmentKind,
    /// Enchantment registry name.
    pub enchantment_name: &'static str,
    /// Enchantment tier.
    pub level: u8,
}

/// Builds the [`EnchantApplication`] record for an accepted offer.
#[must_use]
pub const fn enchant_application(offer: EnchantOffer) -> EnchantApplication {
    EnchantApplication {
        enchantment: offer.enchantment,
        enchantment_name: offer.enchantment.name(),
        level: offer.level,
    }
}

/// Applies `offer`, consuming Lapis Lazuli and XP levels (bypassed in creative mode).
pub fn apply_enchant_offer(
    offer: EnchantOffer,
    xp: &mut PlayerXpState,
    lapis_count: &mut i32,
    is_creative: bool,
) -> Result<(), EnchantError> {
    if !is_creative {
        if xp.level < offer.required_player_level {
            return Err(EnchantError::LevelTooLow {
                required: offer.required_player_level,
                current: xp.level,
            });
        }
        if *lapis_count < offer.lapis_cost {
            return Err(EnchantError::InsufficientLapis {
                required: offer.lapis_cost,
                available: *lapis_count,
            });
        }
        xp.consume_levels(offer.xp_level_cost);
        *lapis_count -= offer.lapis_cost;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enchanting_offers_scale_with_bookshelves_and_deduct_costs() {
        let low = compute_enchant_offers(0, 42);
        let max = compute_enchant_offers(15, 42);
        assert!(max[2].required_player_level == 30);
        assert!(max[2].level > low[2].level);

        let mut xp = PlayerXpState::default();
        xp.add_levels(30);
        let mut lapis = 3;
        apply_enchant_offer(max[2], &mut xp, &mut lapis, false).unwrap();
        assert_eq!(xp.level, 27);
        assert_eq!(lapis, 0);

        // Now lacks lapis.
        assert!(matches!(
            apply_enchant_offer(max[0], &mut xp, &mut lapis, false),
            Err(EnchantError::InsufficientLapis {
                required: 1,
                available: 0
            })
        ));
    }
}
