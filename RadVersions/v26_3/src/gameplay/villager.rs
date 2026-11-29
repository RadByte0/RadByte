//! Villager professions, merchant trade offers, XP leveling, and restocking.

/// Villager professions supported for trading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VillagerProfession {
    /// Buys crops, sells bread/golden carrots.
    Farmer,
    /// Buys paper/books, sells bookshelves/enchanted books.
    Librarian,
    /// Buys coal/iron, sells iron/diamond tools.
    Toolsmith,
    /// Buys rotten flesh/gold, sells redstone/ender pearls.
    Cleric,
    /// Buys clay/stone, sells bricks/quartz.
    Mason,
}

/// A single trade item stack `(item_name, count)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TradeItem {
    /// Namespaced Minecraft item ID.
    pub item_name: &'static str,
    /// Stack count (`1..=64`).
    pub count: i32,
}

/// A single Villager merchant offer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MerchantOffer {
    /// Primary input item required from the player.
    pub buy_a: TradeItem,
    /// Optional secondary input item.
    pub buy_b: Option<TradeItem>,
    /// Output item given to the player.
    pub sell: TradeItem,
    /// Number of times this offer has been used since the last restock.
    pub uses: i32,
    /// Maximum uses allowed before restocking is required.
    pub max_uses: i32,
    /// Villager XP awarded per trade.
    pub villager_xp: i32,
}

impl MerchantOffer {
    /// Returns `true` when the offer has remaining uses.
    #[must_use]
    pub const fn is_available(&self) -> bool {
        self.uses < self.max_uses
    }
}

/// Villager merchant state (`profession`, `level 1..=5`, `xp`, `offers`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VillagerMerchant {
    /// Villager's active profession.
    pub profession: VillagerProfession,
    /// Current merchant tier (`1` = Novice .. `5` = Master).
    pub level: u8,
    /// Total accumulated villager XP.
    pub xp: i32,
    /// Unlocked trade offers.
    pub offers: Vec<MerchantOffer>,
}

impl VillagerMerchant {
    /// Creates a Novice (level 1) villager with starter offers for `profession`.
    #[must_use]
    pub fn new(profession: VillagerProfession) -> Self {
        let mut merchant = Self {
            profession,
            level: 1,
            xp: 0,
            offers: Vec::new(),
        };
        merchant.unlock_tier_offers(1);
        merchant
    }

    /// Executes trade at `offer_index` if available and advances villager XP/level.
    pub fn execute_trade(&mut self, offer_index: usize) -> Option<TradeItem> {
        let offer = self.offers.get_mut(offer_index)?;
        if !offer.is_available() {
            return None;
        }
        offer.uses += 1;
        let gained_xp = offer.villager_xp;
        let reward = offer.sell.clone();

        self.xp = self.xp.saturating_add(gained_xp);
        let new_level = level_for_villager_xp(self.xp);
        while self.level < new_level {
            self.level += 1;
            self.unlock_tier_offers(self.level);
        }
        Some(reward)
    }

    /// Restocks all offers (`uses = 0`).
    pub fn restock(&mut self) {
        for offer in &mut self.offers {
            offer.uses = 0;
        }
    }

    fn unlock_tier_offers(&mut self, tier: u8) {
        let offer = match (self.profession, tier) {
            (VillagerProfession::Farmer, 1) => MerchantOffer {
                buy_a: TradeItem {
                    item_name: "minecraft:wheat",
                    count: 20,
                },
                buy_b: None,
                sell: TradeItem {
                    item_name: "minecraft:emerald",
                    count: 1,
                },
                uses: 0,
                max_uses: 16,
                villager_xp: 2,
            },
            (VillagerProfession::Farmer, 2) => MerchantOffer {
                buy_a: TradeItem {
                    item_name: "minecraft:emerald",
                    count: 1,
                },
                buy_b: None,
                sell: TradeItem {
                    item_name: "minecraft:bread",
                    count: 6,
                },
                uses: 0,
                max_uses: 16,
                villager_xp: 5,
            },
            (VillagerProfession::Librarian, 1) => MerchantOffer {
                buy_a: TradeItem {
                    item_name: "minecraft:paper",
                    count: 24,
                },
                buy_b: None,
                sell: TradeItem {
                    item_name: "minecraft:emerald",
                    count: 1,
                },
                uses: 0,
                max_uses: 16,
                villager_xp: 2,
            },
            (VillagerProfession::Librarian, 2) => MerchantOffer {
                buy_a: TradeItem {
                    item_name: "minecraft:emerald",
                    count: 9,
                },
                buy_b: None,
                sell: TradeItem {
                    item_name: "minecraft:bookshelf",
                    count: 1,
                },
                uses: 0,
                max_uses: 12,
                villager_xp: 5,
            },
            (VillagerProfession::Toolsmith, 1) => MerchantOffer {
                buy_a: TradeItem {
                    item_name: "minecraft:coal",
                    count: 15,
                },
                buy_b: None,
                sell: TradeItem {
                    item_name: "minecraft:emerald",
                    count: 1,
                },
                uses: 0,
                max_uses: 16,
                villager_xp: 2,
            },
            (VillagerProfession::Toolsmith, 2) => MerchantOffer {
                buy_a: TradeItem {
                    item_name: "minecraft:emerald",
                    count: 4,
                },
                buy_b: None,
                sell: TradeItem {
                    item_name: "minecraft:iron_pickaxe",
                    count: 1,
                },
                uses: 0,
                max_uses: 12,
                villager_xp: 10,
            },
            (VillagerProfession::Cleric, 1) => MerchantOffer {
                buy_a: TradeItem {
                    item_name: "minecraft:rotten_flesh",
                    count: 32,
                },
                buy_b: None,
                sell: TradeItem {
                    item_name: "minecraft:emerald",
                    count: 1,
                },
                uses: 0,
                max_uses: 16,
                villager_xp: 2,
            },
            (VillagerProfession::Mason, 1) => MerchantOffer {
                buy_a: TradeItem {
                    item_name: "minecraft:clay_ball",
                    count: 10,
                },
                buy_b: None,
                sell: TradeItem {
                    item_name: "minecraft:emerald",
                    count: 1,
                },
                uses: 0,
                max_uses: 16,
                villager_xp: 2,
            },
            (_, _) => MerchantOffer {
                buy_a: TradeItem {
                    item_name: "minecraft:emerald",
                    count: 3,
                },
                buy_b: None,
                sell: TradeItem {
                    item_name: "minecraft:golden_carrot",
                    count: 3,
                },
                uses: 0,
                max_uses: 12,
                villager_xp: 15,
            },
        };
        self.offers.push(offer);
    }
}

/// Returns the vanilla villager tier (`1..=5`) for accumulated villager `xp`.
#[must_use]
pub const fn level_for_villager_xp(xp: i32) -> u8 {
    if xp >= 250 {
        5
    } else if xp >= 150 {
        4
    } else if xp >= 70 {
        3
    } else if xp >= 10 {
        2
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn villager_trade_levels_up_and_restocks() {
        let mut farmer = VillagerMerchant::new(VillagerProfession::Farmer);
        assert_eq!(farmer.level, 1);
        assert_eq!(farmer.offers.len(), 1);

        // 5 trades * 2 XP = 10 XP -> levels up to tier 2 and unlocks bread offer.
        for _ in 0..5 {
            assert_eq!(
                farmer.execute_trade(0).unwrap().item_name,
                "minecraft:emerald"
            );
        }
        assert_eq!(farmer.level, 2);
        assert_eq!(farmer.offers.len(), 2);
        assert_eq!(farmer.offers[1].sell.item_name, "minecraft:bread");

        // Exhaust offer 0 (16 max uses), then restock.
        for _ in 5..16 {
            assert!(farmer.execute_trade(0).is_some());
        }
        assert!(farmer.execute_trade(0).is_none());
        farmer.restock();
        assert!(farmer.execute_trade(0).is_some());
    }
}
